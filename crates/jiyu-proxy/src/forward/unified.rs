//! The unified origin's two-way conversion on the path route (ADR 0008,
//! ADR 0035), and the auth answers it receives (ADR 0020). What to do is
//! `jiyu_core::unified`'s and `jiyu_core::login`'s to decide; this applies
//! it to hyper's requests and answers.

use std::time::Instant;

use hyper::Response;
use hyper::header::{self, HeaderMap, HeaderValue};
use jiyu_core::login::{self, Delivery, Logins};
use jiyu_core::proxy as decide;
use jiyu_core::unified::{self, UnifiedOrigin};

use super::{Proxy, reflect_origin};

impl Proxy {
    /// The origin of the page a request to `host` is for, when the
    /// project behind it declares a unified origin: what an auth answer
    /// is sent back to.
    pub(super) fn page_of<B>(&self, host: &str, req: &hyper::Request<B>, scheme: &str) -> Option<String> {
        if !self.unified.load().contains_key(host) {
            return None;
        }
        let authority = match req.headers().get(header::HOST) {
            Some(value) => value.to_str().ok()?,
            None => req.uri().authority()?.as_str(),
        };
        Some(format!("{scheme}://{}", authority.to_ascii_lowercase()))
    }

    /// A page of the worktree was opened, which makes it a candidate for an
    /// auth answer that names no login it started.
    pub(super) fn note_navigation(&self, host: &str, page: &str) {
        self.logins().navigated(host, page, Instant::now());
    }

    /// The dev server sent the browser to an auth provider that is to send
    /// it back to the unified origin.
    pub(super) fn note_login<B>(&self, host: &str, page: &str, res: &Response<B>) {
        if !res.status().is_redirection() {
            return;
        }
        let by_host = self.unified.load();
        let Some(origin) = by_host.get(host).and_then(UnifiedOrigin::origin) else {
            return;
        };
        let Some(location) = res.headers().get(header::LOCATION).and_then(|v| v.to_str().ok()) else {
            return;
        };
        if let Some(state) = login::login_started(location, origin) {
            tracing::info!(%host, "a login started here, and its answer to the unified origin comes back here");
            self.logins().started(state, page, Instant::now());
        }
    }

    /// Where a request to the reserved `port` goes.
    pub(super) fn deliver(&self, port: u16, path_and_query: &str) -> Delivery {
        let by_host = self.unified.load();
        let routes = self.routes.load();
        let mut callbacks = Vec::new();
        let mut candidates = Vec::new();
        for (host, unified) in by_host.iter() {
            if unified.origin().and_then(jiyu_core::reserve::port_of) != Some(port) {
                continue;
            }
            callbacks.extend(unified.callbacks.iter().cloned());
            if routes.running(host).is_some() {
                candidates.push(host.clone());
            }
        }
        candidates.sort();
        self.logins()
            .deliver(path_and_query, &callbacks, &candidates, Instant::now())
    }

    fn logins(&self) -> std::sync::MutexGuard<'_, Logins> {
        self.logins
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// A request the conversion changed, and what its answer needs.
pub(super) struct Converted {
    browser_origin: Option<HeaderValue>,
}

impl Proxy {
    pub(super) fn convert_request(
        &self,
        host: &str,
        parts: &mut hyper::http::request::Parts,
    ) -> Option<Converted> {
        let by_host = self.unified.load();
        let config = by_host.get(host)?;
        let origin = config.origin()?;
        if !config.applies(parts.uri.path()) {
            return None;
        }
        let text = |name: &str| parts.headers.get(name).and_then(|v| v.to_str().ok());
        let (sent_origin, sent_referer) = (text(header::ORIGIN.as_str()), text(header::REFERER.as_str()));
        if !unified::from_a_page_jiyu_serves(sent_origin, sent_referer, text("sec-fetch-site"), |from| {
            self.serves(from)
        }) {
            return None;
        }
        let browser_origin = parts.headers.get(header::ORIGIN).cloned();
        if let Some(presented) = unified::present(origin, sent_origin, sent_referer) {
            let record = presented.apply(|which, value| {
                let name = match which {
                    decide::Header::Origin => header::ORIGIN,
                    decide::Header::Referer => header::REFERER,
                };
                if let Ok(value) = HeaderValue::from_str(value) {
                    parts.headers.insert(name, value);
                }
            });
            self.note_rewrite(host, &record);
        }
        Some(Converted { browser_origin })
    }
}

impl Converted {
    pub(super) fn answer(&self, headers: &mut HeaderMap) {
        if let Some(origin) = &self.browser_origin {
            reflect_origin(headers, origin);
        }
        let mut changed = false;
        let cookies: Vec<HeaderValue> = headers
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|sent| {
                let kept = sent
                    .to_str()
                    .ok()
                    .and_then(unified::cookie)
                    .and_then(|cookie| HeaderValue::from_str(&cookie).ok());
                changed |= kept.is_some();
                kept.unwrap_or_else(|| sent.clone())
            })
            .collect();
        if changed {
            headers.remove(header::SET_COOKIE);
            for cookie in cookies {
                headers.append(header::SET_COOKIE, cookie);
            }
        }
    }
}
