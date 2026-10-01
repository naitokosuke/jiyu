//! What the proxy does about a dev server that turned the request away
//! because of its host check: it answers with the fix instead of a bare 403,
//! and it remembers which names were turned away (ADR 0014).
//!
//! Recognizing the rejection is [`jiyu_core::compat`], one crate down,
//! because the page check asks the same question of the same answer (#189).

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use hyper::StatusCode;

pub use jiyu_core::compat::{MAX_BODY, Rejection, could_be_a_rejection, detect};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Turned {
    pub rejection: Rejection,
    pub pid: u32,
}

/// A refused WebSocket handshake (#129). No framework, file or diff: a
/// handshake that fails carries a status and no body anyone sees.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RefusedUpgrade {
    pub status: u16,
    pub pid: u32,
}

/// Only `403` and `404`, the two an origin check answers with: Action
/// Cable's `respond_to_invalid_request` is a bare `404` (measured against
/// Rails 7.2.3 in `playground/rails`), Phoenix's `check_origin` a `403`
/// (Phoenix 1.8.14). Left out is everything that says the dev server is
/// unwell rather than unwilling — `5xx`, and `400`, which a handshake
/// missing `Sec-WebSocket-Key` earns and which would be jiyu's fault.
///
/// A `404` for a path that does not exist looks exactly like Action
/// Cable's, so what jiyu reports is what it saw rather than a cause.
#[must_use]
pub fn refuses_upgrade(status: StatusCode) -> bool {
    matches!(status, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND)
}

/// The browser that met the refusal is often not where the user is, so
/// what the dev server did has to outlive the request for `jiyu doctor` to
/// name it (#104) — but not by much, because being turned away is a
/// property of a request rather than a state of the machine. Only the last
/// word about each name is kept, and the proxy drops it as soon as that
/// name gets an answer saying it is welcome.
#[derive(Debug)]
pub struct Seen<T> {
    seen: Mutex<HashMap<String, T>>,
}

pub type Rejections = Seen<Turned>;

pub type Refusals = Seen<RefusedUpgrade>;

impl<T> Default for Seen<T> {
    fn default() -> Self {
        Self {
            seen: Mutex::new(HashMap::new()),
        }
    }
}

impl<T: Copy> Seen<T> {
    pub fn note(&self, host: &str, what: T, running: &[String]) {
        let mut seen = self.lock();
        seen.retain(|held, _| running.iter().any(|host| host == held));
        seen.insert(host.to_owned(), what);
    }

    pub fn forget(&self, host: &str) {
        self.lock().remove(host);
    }

    pub fn get(&self, host: &str) -> Option<T> {
        self.lock().get(host).copied()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, T>> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_rejection_ends_when_the_name_gets_through_or_stops_running() {
        let vite = detect(403, b"add it to `server.allowedHosts`").expect("a Vite rejection");
        let host = "main.shop.localhost".to_owned();
        let other = "api.main.shop.localhost".to_owned();
        let running = [host.clone(), other.clone()];
        let seen = Rejections::default();
        assert!(seen.get(&host).is_none());

        let turned = Turned {
            rejection: vite,
            pid: 42,
        };
        seen.note(&host, turned, &running);
        assert_eq!(seen.get(&host), Some(turned));

        seen.forget(&host);
        assert!(seen.get(&host).is_none());

        seen.note(&host, turned, &running);
        seen.note(&other, turned, std::slice::from_ref(&other));
        assert!(seen.get(&host).is_none());
        assert_eq!(seen.get(&other), Some(turned));
    }

    #[test]
    fn only_a_refusal_counts_as_one_on_an_upgrade() {
        assert!(refuses_upgrade(StatusCode::NOT_FOUND));
        assert!(refuses_upgrade(StatusCode::FORBIDDEN));

        assert!(!refuses_upgrade(StatusCode::SWITCHING_PROTOCOLS));
        assert!(!refuses_upgrade(StatusCode::BAD_REQUEST));
        assert!(!refuses_upgrade(StatusCode::BAD_GATEWAY));
        assert!(!refuses_upgrade(StatusCode::SERVICE_UNAVAILABLE));
        assert!(!refuses_upgrade(StatusCode::INTERNAL_SERVER_ERROR));
    }
}
