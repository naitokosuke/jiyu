use hyper::body::Incoming;
use hyper::header::{self, HeaderValue};
use hyper::http::request::Parts;
use hyper::{Request, Response, StatusCode};
use jiyu_core::proxy as decide;
use jiyu_core::rewrite::Rewrite;

use super::Proxy;
use super::headers::header_text;
use super::rewrites::reflect_origin;
use super::unified::Converted;
use crate::cors;

pub(super) struct Origins {
    browser: Option<HeaderValue>,
    cors: Option<cors::Asked>,
    allowed: bool,
    rewrite: Option<Rewrite>,
    rewritten: bool,
    converted: Option<Converted>,
}

impl Origins {
    pub(super) fn of(proxy: &Proxy, host: &str, req: &Request<Incoming>, upgrade: bool) -> Self {
        let browser = req.headers().get(header::ORIGIN).filter(|_| !upgrade).cloned();
        let cors = browser
            .as_ref()
            .and_then(|origin| cors::Asked::of(req, origin, |origin| proxy.serves(origin)));
        let allowed = cors
            .as_ref()
            .is_some_and(|asked| proxy.approved.load().allows_cors(host, &asked.api(host)));
        let rewrite = (!upgrade)
            .then(|| proxy.rewrite_of(host, req, browser.as_ref()))
            .flatten();
        Self {
            browser,
            cors,
            allowed,
            rewrite,
            rewritten: false,
            converted: None,
        }
    }

    pub(super) fn present(&mut self, proxy: &Proxy, host: &str, parts: &mut Parts) {
        self.converted = proxy.convert_request(host, parts);
        if self.converted.is_some() {
            return;
        }
        let Some(rewrite) = &self.rewrite else {
            return;
        };
        let presented = decide::present(
            rewrite,
            header_text(&parts.headers, header::ORIGIN),
            header_text(&parts.headers, header::REFERER),
        );
        if let Some(presented) = presented {
            self.rewritten = proxy.present(host, &mut parts.headers, presented);
        }
    }

    pub(super) fn answer(&self, proxy: &Proxy, host: &str, res: &mut Response<Incoming>) {
        if let Some(converted) = &self.converted {
            converted.answer(res.headers_mut());
        } else {
            if self.allowed
                && let Some(asked) = &self.cors
            {
                allow(proxy, host, asked, res);
            }
            if (self.rewritten || self.allowed)
                && let Some(origin) = &self.browser
            {
                reflect_origin(res.headers_mut(), origin);
            }
        }
        if let Some(asked) = &self.cors {
            proxy.cors.judge(host, asked, res.status(), res.headers());
        }
    }
}

fn allow(proxy: &Proxy, host: &str, asked: &cors::Asked, res: &mut Response<Incoming>) {
    if asked.preflight().is_some() && !res.status().is_success() {
        *res.status_mut() = StatusCode::OK;
    }
    let granted = decide::allow(asked.origin(), asked.preflight()).apply(|name, value| {
        if let Ok(value) = HeaderValue::from_str(value) {
            res.headers_mut().insert(name, value);
        }
    });
    proxy.note_allowance(host, &granted);
}

impl Proxy {
    fn rewrite_of(
        &self,
        host: &str,
        req: &Request<Incoming>,
        browser_origin: Option<&HeaderValue>,
    ) -> Option<Rewrite> {
        let provenance = decide::provenance(
            browser_origin.and_then(|v| v.to_str().ok()),
            header_text(req.headers(), header::REFERER),
        )?;
        if !self.serves_for(provenance, host) {
            return None;
        }
        if let Some(rewrite) = self.rewrites.load().for_host(host) {
            return Some(rewrite.clone());
        }
        let api = jiyu_core::cors::api_of(&decide::origin_host(provenance)?, host, req.uri().path());
        self.approved.load().rewrite_for(host, &api).cloned()
    }
}
