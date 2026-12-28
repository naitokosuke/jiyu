use std::sync::Arc;
use std::time::Duration;

use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper::header::{self, HeaderValue};
use hyper::{Response, StatusCode};

use super::body::{Read, full, read_capped};
use super::{Body, Proxy, observed};
use crate::compat;
use crate::guide::{self, Situation};

const INSPECTION_PATIENCE: Duration = Duration::from_secs(2);

impl Proxy {
    #[must_use]
    pub fn rejections(&self) -> Arc<compat::Rejections> {
        Arc::clone(&self.rejections)
    }

    #[must_use]
    pub fn refusals(&self) -> Arc<compat::Refusals> {
        Arc::clone(&self.refusals)
    }

    pub(super) fn note_answer(&self, host: &str, res: &Response<Incoming>) {
        self.clear_suspect(host);
        if !might_be_rejection(res) {
            self.mark_accepted(host);
        }
    }

    pub(super) fn note_handshake(
        &self,
        host: &str,
        origin: Option<&HeaderValue>,
        status: StatusCode,
        pid: u32,
    ) {
        if status == StatusCode::SWITCHING_PROTOCOLS {
            self.mark_upgrade_accepted(host);
        } else if compat::refuses_upgrade(status)
            && origin
                .and_then(|origin| origin.to_str().ok())
                .is_some_and(|origin| self.serves(origin))
        {
            tracing::info!(
                %host,
                status = status.as_u16(),
                "the dev server refused a WebSocket handshake for this name"
            );
            self.mark_upgrade_refused(host, status, pid);
        }
    }

    pub(super) async fn inspect(
        &self,
        host: &str,
        res: Response<Incoming>,
        pid: u32,
        navigation: bool,
    ) -> Response<Body> {
        if !navigation {
            let plain = !res.headers().contains_key(header::CONTENT_ENCODING);
            let judge = self.judging(host, res.status(), plain, pid);
            return res.map(|body| observed::Observed::new(body, compat::MAX_BODY, judge).boxed());
        }
        let (parts, body) = res.into_parts();
        let bytes = match read_capped(body, compat::MAX_BODY, INSPECTION_PATIENCE).await {
            Ok(Read::Whole(bytes)) => bytes,
            Ok(Read::Streaming { prefix, body }) => {
                return self
                    .turned_away(host, parts.status, &prefix, pid)
                    .unwrap_or_else(|| Response::from_parts(parts, body));
            }
            Err(err) => {
                tracing::debug!(%host, %err, "reading the response failed");
                return self.unavailable(host, Situation::AnsweredBadly, navigation);
            }
        };
        if let Some(page) = self.turned_away(host, parts.status, &bytes, pid) {
            return page;
        }
        self.mark_accepted(host);
        Response::from_parts(parts, full(bytes))
    }

    fn mark_rejected(&self, host: &str, rejection: compat::Rejection, pid: u32) {
        let turned = compat::Turned { rejection, pid };
        self.rejections
            .note(host, turned, self.routes.load().running_hosts());
    }

    fn turned_away(&self, host: &str, status: StatusCode, body: &[u8], pid: u32) -> Option<Response<Body>> {
        let rejection = compat::detect(status.as_u16(), body)?;
        tracing::info!(%host, framework = rejection.framework, "the dev server's host check turned the name away");
        self.mark_rejected(host, rejection, pid);
        Some(guide::rejected(host, rejection))
    }

    fn mark_accepted(&self, host: &str) {
        self.rejections.forget(host);
    }

    fn judging(
        &self,
        host: &str,
        status: StatusCode,
        plain: bool,
        pid: u32,
    ) -> impl FnOnce(&[u8], bool) + use<> {
        let host = host.to_owned();
        let rejections = Arc::clone(&self.rejections);
        let routes = self.routes.clone();
        move |body, whole| {
            if let Some(rejection) = compat::detect(status.as_u16(), body) {
                tracing::info!(%host, framework = rejection.framework, "the dev server's host check turned the name away");
                let turned = compat::Turned { rejection, pid };
                rejections.note(&host, turned, routes.load().running_hosts());
            } else if whole && plain && !body.is_empty() {
                rejections.forget(&host);
            }
        }
    }

    fn mark_upgrade_refused(&self, host: &str, status: StatusCode, pid: u32) {
        let refused = compat::RefusedUpgrade {
            status: status.as_u16(),
            pid,
        };
        self.refusals
            .note(host, refused, self.routes.load().running_hosts());
    }

    fn mark_upgrade_accepted(&self, host: &str) {
        self.refusals.forget(host);
    }
}

pub(super) fn might_be_rejection<B>(res: &Response<B>) -> bool {
    compat::could_be_a_rejection(res.status().as_u16())
}
