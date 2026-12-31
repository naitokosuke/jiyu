use std::time::Instant;

use hyper::Response;
use hyper::header::{self, HeaderMap, HeaderValue};
use jiyu_core::login::{self, Delivery, Logins};
use jiyu_core::unified::{self, UnifiedOrigin};

use super::listen::Conn;
use super::{Authority, Proxy, header_text, reflect_origin};

impl Proxy {
    pub(super) fn page_of(&self, host: &str, authority: &Authority, conn: &Conn) -> Option<String> {
        if !self.unified.load().contains_key(host) {
            return None;
        }
        let default = if conn.scheme == "https" { 443 } else { 80 };
        if authority.port.unwrap_or(default) != conn.port {
            return None;
        }
        Some(format!("{}://{authority}", conn.scheme))
    }

    pub(super) fn note_navigation(&self, host: &str, page: &str) {
        self.logins().navigated(host, page, Instant::now());
    }

    pub(super) fn note_login<B>(&self, host: &str, page: &str, res: &Response<B>) {
        if !res.status().is_redirection() {
            return;
        }
        let by_host = self.unified.load();
        let Some(origin) = by_host.get(host).and_then(UnifiedOrigin::origin) else {
            return;
        };
        let Some(location) = header_text(res.headers(), header::LOCATION) else {
            return;
        };
        if let Some(state) = login::login_started(location, origin) {
            tracing::info!(%host, "a login started here, and its answer to the unified origin comes back here");
            self.logins().started(state, page, Instant::now());
        }
    }

    pub(super) fn deliver(&self, port: u16, path_and_query: &str, form: Option<&str>) -> Delivery {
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
            .deliver_posted(path_and_query, form, &callbacks, &candidates, Instant::now())
    }

    fn logins(&self) -> std::sync::MutexGuard<'_, Logins> {
        self.logins
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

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
        let text = |name: &str| header_text(&parts.headers, name);
        let (sent_origin, sent_referer) = (text(header::ORIGIN.as_str()), text(header::REFERER.as_str()));
        if !unified::from_a_page_jiyu_serves(sent_origin, sent_referer, text("sec-fetch-site"), |from| {
            self.serves_for(from, host)
        }) {
            return None;
        }
        let browser_origin = parts.headers.get(header::ORIGIN).cloned();
        if let Some(presented) = unified::present(origin, sent_origin, sent_referer) {
            let _ = self.present(host, &mut parts.headers, presented);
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
                let text: String = sent.as_bytes().iter().copied().map(char::from).collect();
                let kept = unified::cookie(&text)
                    .and_then(|cookie| {
                        cookie
                            .chars()
                            .map(|c| u8::try_from(c).ok())
                            .collect::<Option<Vec<u8>>>()
                    })
                    .and_then(|bytes| HeaderValue::from_bytes(&bytes).ok());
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

#[cfg(test)]
mod tests {
    use super::*;

    fn answered(sent: &[&[u8]]) -> Vec<Vec<u8>> {
        let mut headers = HeaderMap::new();
        for cookie in sent {
            headers.append(header::SET_COOKIE, HeaderValue::from_bytes(cookie).unwrap());
        }
        Converted { browser_origin: None }.answer(&mut headers);
        headers
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|value| value.as_bytes().to_vec())
            .collect()
    }

    #[test]
    fn a_cookie_whose_value_is_utf_8_loses_its_domain_like_any_other() {
        assert_eq!(
            answered(&[
                "name=山田; Domain=dev-api.example.com; Path=/".as_bytes(),
                b"sid=1; Domain=example.com"
            ]),
            ["name=山田; Path=/".as_bytes(), b"sid=1"]
        );
    }

    #[test]
    fn a_cookie_with_bytes_that_are_not_utf_8_keeps_them_and_loses_its_domain() {
        assert_eq!(
            answered(&[b"name=\xff\xa0; Domain=example.com; SameSite=None"]),
            [b"name=\xff\xa0; SameSite=None; Secure"]
        );
    }
}
