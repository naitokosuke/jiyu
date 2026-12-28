//! The CORS refusals the proxy suspects, kept for `jiyu cors` and handed to
//! the daemon once each time one begins (ADR 0037).
//!
//! The judgement is [`jiyu_core::cors`]; this is where the request and the
//! answer are read for it, and where what it said outlives the request.

use std::sync::{Mutex, PoisonError};

use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::{Method, StatusCode};
use jiyu_core::cors::{self, Exchange, Verdict};
pub use jiyu_core::cors::{Reason, Refusal};
use tokio::sync::mpsc;

use crate::forward::header_text;

/// What the request said, read before it is handed on.
pub struct Asked {
    origin: String,
    page_host: String,
    method: Method,
    path: String,
    mode: Option<String>,
    /// For a preflight, the method and the headers it asks to send.
    preflight: Option<(String, Option<String>)>,
    credentials: bool,
}

impl Asked {
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// The API this request is for, as `jiyu cors` names it.
    pub fn api(&self, host: &str) -> String {
        cors::api_of(&self.page_host, host, &self.path)
    }

    pub fn preflight(&self) -> Option<jiyu_core::proxy::Preflight<'_>> {
        let (method, headers) = self.preflight.as_ref()?;
        Some(jiyu_core::proxy::Preflight {
            method,
            headers: headers.as_deref(),
        })
    }

    /// `None` for a request no page jiyu serves sent with an `Origin`.
    pub fn of<B>(
        req: &hyper::Request<B>,
        origin: &HeaderValue,
        serves: impl Fn(&str) -> bool,
    ) -> Option<Self> {
        let origin = origin.to_str().ok()?;
        if !serves(origin) {
            return None;
        }
        let headers = req.headers();
        Some(Self {
            origin: origin.to_owned(),
            page_host: jiyu_core::proxy::origin_host(origin)?,
            method: req.method().clone(),
            path: req.uri().path().to_owned(),
            mode: header_text(headers, "sec-fetch-mode").map(str::to_owned),
            preflight: (req.method() == Method::OPTIONS)
                .then(|| header_text(headers, header::ACCESS_CONTROL_REQUEST_METHOD))
                .flatten()
                .map(|method| {
                    let asked =
                        header_text(headers, header::ACCESS_CONTROL_REQUEST_HEADERS).map(str::to_owned);
                    (method.to_owned(), asked)
                }),
            credentials: headers.contains_key(header::COOKIE),
        })
    }
}

/// How many project and API pairs are kept at once.
const KEPT: usize = 64;

#[derive(Default)]
pub struct Refusals {
    kept: Mutex<Vec<Refusal>>,
    began: Mutex<Option<mpsc::Sender<Refusal>>>,
}

impl Refusals {
    /// Where a refusal goes when one begins for a pair that had none.
    /// Bounded, and a full channel drops it: the daemon tells each pair
    /// once in all, so a refusal missed now is told the next time it
    /// begins.
    pub fn tell(&self, began: mpsc::Sender<Refusal>) {
        *self.began.lock().unwrap_or_else(PoisonError::into_inner) = Some(began);
    }

    pub fn now(&self) -> Vec<Refusal> {
        self.lock().clone()
    }

    pub fn judge(&self, host: &str, asked: &Asked, status: StatusCode, answer: &HeaderMap) {
        self.judged(host, asked, status, answer, false);
    }

    /// The same for a request carried to an API's own domain in the
    /// browser `jiyu browser` starts (ADR 0039).
    pub fn judge_intercepted(&self, host: &str, asked: &Asked, status: StatusCode, answer: &HeaderMap) {
        self.judged(host, asked, status, answer, true);
    }

    fn judged(&self, host: &str, asked: &Asked, status: StatusCode, answer: &HeaderMap, intercepted: bool) {
        let allow_origin = joined(answer, &header::ACCESS_CONTROL_ALLOW_ORIGIN);
        let allow_credentials = joined(answer, &header::ACCESS_CONTROL_ALLOW_CREDENTIALS);
        let exchange = Exchange {
            host,
            origin: &asked.origin,
            mode: asked.mode.as_deref(),
            preflight: asked.preflight.is_some(),
            credentials: asked.credentials,
            status: status.as_u16(),
            allow_origin: allow_origin.as_deref(),
            allow_credentials: allow_credentials.as_deref(),
        };
        let Some(project) = jiyu_core::rewrite::project_of(&asked.page_host) else {
            return;
        };
        let api = asked.api(host);
        match cors::diagnose(&exchange) {
            Verdict::Unknown => {}
            Verdict::Allowed => self.lock().retain(|kept| kept.key() != (project, api.as_str())),
            Verdict::Refused { reason, allowed } => {
                let refusal = Refusal {
                    project: project.to_owned(),
                    api,
                    host: host.to_owned(),
                    path: asked.path.clone(),
                    method: asked.method.to_string(),
                    origin: asked.origin.clone(),
                    status: status.as_u16(),
                    preflight: asked.preflight.is_some(),
                    reason,
                    allowed,
                    intercepted,
                };
                if self.keep(refusal.clone()) {
                    tracing::info!(
                        %host,
                        api = %refusal.api,
                        reason = %reason.explain(&refusal.origin, refusal.status),
                        "the browser probably refused this answer by CORS; `jiyu cors` says more"
                    );
                    if let Some(began) = &*self.began.lock().unwrap_or_else(PoisonError::into_inner) {
                        let _ = began.try_send(refusal);
                    }
                }
            }
        }
    }

    /// Whether the pair had no refusal kept before this one.
    fn keep(&self, refusal: Refusal) -> bool {
        let mut kept = self.lock();
        let before = kept.iter().position(|held| held.key() == refusal.key());
        if let Some(at) = before {
            kept.remove(at);
        } else if kept.len() >= KEPT {
            kept.remove(0);
        }
        kept.push(refusal);
        before.is_none()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Refusal>> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn joined(headers: &HeaderMap, name: &header::HeaderName) -> Option<String> {
    let values: Vec<&str> = headers
        .get_all(name)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .collect();
    (!values.is_empty()).then(|| values.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = "https://main.shop.localhost";
    const API: &str = "api.main.shop.localhost";

    fn asked(cookie: bool) -> Asked {
        let mut req = hyper::Request::get(format!("https://{API}/v1/cart"))
            .header(header::ORIGIN, PAGE)
            .header("sec-fetch-mode", "cors");
        if cookie {
            req = req.header(header::COOKIE, "sid=1");
        }
        let req = req.body(()).unwrap();
        Asked::of(&req, &HeaderValue::from_static(PAGE), |_| true).unwrap()
    }

    fn answer(pairs: &[(header::HeaderName, &'static str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.append(name.clone(), HeaderValue::from_static(value));
        }
        headers
    }

    #[test]
    fn a_header_sent_twice_is_read_as_the_browser_reads_it() {
        let refusals = Refusals::default();
        refusals.judge(
            API,
            &asked(false),
            StatusCode::OK,
            &answer(&[
                (header::ACCESS_CONTROL_ALLOW_ORIGIN, PAGE),
                (header::ACCESS_CONTROL_ALLOW_ORIGIN, PAGE),
            ]),
        );
        assert_eq!(
            refusals.now().len(),
            1,
            "two Allow-Origin lines name no single origin"
        );

        let refusals = Refusals::default();
        refusals.judge(
            API,
            &asked(true),
            StatusCode::OK,
            &answer(&[
                (header::ACCESS_CONTROL_ALLOW_ORIGIN, PAGE),
                (header::ACCESS_CONTROL_ALLOW_CREDENTIALS, "true"),
                (header::ACCESS_CONTROL_ALLOW_CREDENTIALS, "true"),
            ]),
        );
        assert_eq!(refusals.now().len(), 1, "\"true, true\" is not \"true\"");

        let refusals = Refusals::default();
        refusals.judge(
            API,
            &asked(true),
            StatusCode::OK,
            &answer(&[
                (header::ACCESS_CONTROL_ALLOW_ORIGIN, PAGE),
                (header::ACCESS_CONTROL_ALLOW_CREDENTIALS, "true"),
            ]),
        );
        assert!(refusals.now().is_empty(), "one of each is allowed");
    }

    fn refusal(project: &str) -> Refusal {
        Refusal {
            project: project.to_owned(),
            api: "https://dev-api.example.com".to_owned(),
            host: "dev-api.example.com".to_owned(),
            path: "/cart".to_owned(),
            method: "GET".to_owned(),
            origin: format!("https://main.{project}.localhost"),
            status: 200,
            preflight: false,
            reason: Reason::NoAllowedOrigin,
            allowed: Vec::new(),
            intercepted: false,
        }
    }

    #[test]
    fn past_the_kept_pairs_the_oldest_goes_and_only_a_pair_not_kept_begins() {
        let refusals = Refusals::default();
        for n in 0..KEPT {
            assert!(refusals.keep(refusal(&format!("p{n}"))));
        }
        assert!(
            !refusals.keep(refusal("p0")),
            "a pair kept already does not begin again"
        );
        assert!(refusals.keep(refusal("over")));

        let kept = refusals.now();
        assert_eq!(kept.len(), KEPT);
        assert!(
            kept.iter().any(|r| r.project == "p0"),
            "a pair seen again moves to the newest"
        );
        assert!(!kept.iter().any(|r| r.project == "p1"), "the oldest went");
        assert_eq!(kept.last().map(|r| r.project.as_str()), Some("over"));
        assert!(refusals.keep(refusal("p1")), "a pair that went begins again");
    }
}
