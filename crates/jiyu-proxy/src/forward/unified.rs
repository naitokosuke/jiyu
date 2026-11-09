//! The unified origin's two-way conversion on the path route (ADR 0008,
//! ADR 0035). What to change is `jiyu_core::unified`'s to decide; this
//! applies it to hyper's headers.

use hyper::header::{self, HeaderMap, HeaderValue};
use jiyu_core::proxy as decide;
use jiyu_core::unified;

use super::{Proxy, reflect_origin};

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
