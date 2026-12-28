use std::sync::Arc;

use hyper::{Response, StatusCode};

use super::{Body, Proxy};
use crate::{compat, guide};

impl Proxy {
    #[must_use]
    pub fn rejections(&self) -> Arc<compat::Rejections> {
        Arc::clone(&self.rejections)
    }

    #[must_use]
    pub fn refusals(&self) -> Arc<compat::Refusals> {
        Arc::clone(&self.refusals)
    }

    fn mark_rejected(&self, host: &str, rejection: compat::Rejection, pid: u32) {
        let turned = compat::Turned { rejection, pid };
        self.rejections
            .note(host, turned, self.routes.load().running_hosts());
    }

    pub(super) fn turned_away(
        &self,
        host: &str,
        status: StatusCode,
        body: &[u8],
        pid: u32,
    ) -> Option<Response<Body>> {
        let rejection = compat::detect(status.as_u16(), body)?;
        tracing::info!(%host, framework = rejection.framework, "the dev server's host check turned the name away");
        self.mark_rejected(host, rejection, pid);
        Some(guide::rejected(host, rejection))
    }

    pub(super) fn mark_accepted(&self, host: &str) {
        self.rejections.forget(host);
    }

    pub(super) fn judging(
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

    pub(super) fn mark_upgrade_refused(&self, host: &str, status: StatusCode, pid: u32) {
        let refused = compat::RefusedUpgrade {
            status: status.as_u16(),
            pid,
        };
        self.refusals
            .note(host, refused, self.routes.load().running_hosts());
    }

    pub(super) fn mark_upgrade_accepted(&self, host: &str) {
        self.refusals.forget(host);
    }
}

pub(super) fn might_be_rejection<B>(res: &Response<B>) -> bool {
    compat::could_be_a_rejection(res.status().as_u16())
}
