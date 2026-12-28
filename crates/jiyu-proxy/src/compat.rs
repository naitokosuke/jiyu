use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use hyper::StatusCode;

pub use jiyu_core::compat::{MAX_BODY, Rejection, could_be_a_rejection, detect};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Turned {
    pub rejection: Rejection,
    pub pid: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RefusedUpgrade {
    pub status: u16,
    pub pid: u32,
}

#[must_use]
pub fn refuses_upgrade(status: StatusCode) -> bool {
    matches!(status, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND)
}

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
