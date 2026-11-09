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

/// What the request said, read before it is handed on.
pub struct Asked {
    origin: String,
    page_host: String,
    method: Method,
    path: String,
    mode: Option<String>,
    preflight: bool,
    credentials: bool,
}

impl Asked {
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
            mode: text(headers, "sec-fetch-mode").map(str::to_owned),
            preflight: req.method() == Method::OPTIONS
                && headers.contains_key(header::ACCESS_CONTROL_REQUEST_METHOD),
            credentials: headers.contains_key(header::COOKIE),
        })
    }
}

fn text(headers: &HeaderMap, name: impl header::AsHeaderName) -> Option<&str> {
    headers.get(name).and_then(|v| v.to_str().ok())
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
        let exchange = Exchange {
            host,
            origin: &asked.origin,
            mode: asked.mode.as_deref(),
            preflight: asked.preflight,
            credentials: asked.credentials,
            status: status.as_u16(),
            allow_origin: text(answer, header::ACCESS_CONTROL_ALLOW_ORIGIN),
            allow_credentials: text(answer, header::ACCESS_CONTROL_ALLOW_CREDENTIALS),
        };
        let Some(project) = jiyu_core::rewrite::project_of(&asked.page_host) else {
            return;
        };
        let api = cors::api_of(&asked.page_host, host, &asked.path);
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
                    preflight: asked.preflight,
                    reason,
                    allowed,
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
