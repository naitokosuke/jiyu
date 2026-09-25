//! What the proxy does about a dev server that turned the request away
//! because of its host check: it answers with the fix instead of a bare 403,
//! and it remembers which names were turned away (ADR 0014).
//!
//! Recognizing the rejection is [`jiyu_core::compat`], one crate down,
//! because the page check asks the same question of the same answer (#189).
//! What is here is what only something serving requests has: the refusals
//! it saw, and how long they stay true.
//!
//! A WebSocket has a second check, on the `Origin`, and it answers by
//! refusing the handshake rather than with a page — see
//! [`refuses_upgrade`].

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use hyper::StatusCode;

pub use jiyu_core::compat::{MAX_BODY, Rejection, could_be_a_rejection, detect};

/// A rejection and the dev server that answered with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Turned {
    pub rejection: Rejection,
    /// The process that turned the name away. Another process listening
    /// under the same name is another dev server, and has not rejected
    /// anything.
    pub pid: u32,
}

/// A dev server that answered a WebSocket handshake for one of jiyu's
/// names with a refusal instead of a `101` (#129).
///
/// There is no framework here, and no file and no diff, because there is
/// nothing to read: a handshake that fails carries a status and no body
/// anyone sees. What jiyu holds is the shape of the failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RefusedUpgrade {
    /// The status the dev server answered the handshake with.
    pub status: u16,
    /// The process that answered, on the same terms as [`Turned::pid`].
    pub pid: u32,
}

/// Whether a status answering a WebSocket handshake means the dev server
/// turned the name away, rather than that something else went wrong.
///
/// Only `403` and `404`. An origin check that says no answers with one of
/// those and nothing more specific: Action Cable's
/// `respond_to_invalid_request` is a bare `404 Page not found` — measured
/// against Rails 7.2.3 in `playground/rails` — while Phoenix's
/// `check_origin` answers `403`, measured against Phoenix 1.8.14 in
/// `playground/phoenix`. Django Channels and Tornado answer `403` too.
///
/// What is deliberately left out is everything that says the dev server is
/// unwell rather than unwilling. One that is restarting does not answer at
/// all, and the proxy already has that case; one that is broken answers
/// `5xx`; one that wants the request again answers `502` or `503`. A `400`
/// is left out too, because a handshake missing `Sec-WebSocket-Key` earns
/// one, and that would be jiyu's fault rather than the project's.
///
/// One thing this cannot tell apart from outside: a `404` for a path that
/// simply does not exist looks exactly like Action Cable's. So what jiyu
/// reports is what it saw — a handshake for this name that did not become
/// a `101` — and it names the origin check as the thing to look at first
/// rather than claiming a cause it does not know.
#[must_use]
pub fn refuses_upgrade(status: StatusCode) -> bool {
    matches!(status, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND)
}

/// The names dev servers have turned away, as the proxy has seen them.
///
/// The browser that met the refusal is often not where the user is — an
/// agent holds the URL, or the tab is one nobody is looking at — so what
/// the dev server did has to outlive the request that met it for
/// `jiyu doctor` to name it (#104).
///
/// It must not outlive it by much. Being turned away is a property of a
/// request rather than a state of the machine: the user adds the line, the
/// dev server restarts, and the name gets through. So only the last word
/// about each name is kept, and the proxy drops it the moment that name
/// gets an answer which says it is welcome — an event it sees on the very
/// next request, without the daemon being restarted. Which answer that is
/// differs between the two checks, so it is the proxy that decides, not
/// this.
#[derive(Debug)]
pub struct Seen<T> {
    seen: Mutex<HashMap<String, T>>,
}

/// Host checks that turned a name away, by name.
pub type Rejections = Seen<Turned>;

/// WebSocket handshakes a dev server refused, by the name they were for.
pub type Refusals = Seen<RefusedUpgrade>;

impl<T> Default for Seen<T> {
    fn default() -> Self {
        Self {
            seen: Mutex::new(HashMap::new()),
        }
    }
}

impl<T: Copy> Seen<T> {
    /// Remembers what the dev server on `host` did.
    ///
    /// `running` is the hosts that currently have a dev server; names that
    /// left the list since are dropped, so nothing accumulates for the
    /// life of the daemon.
    pub fn note(&self, host: &str, what: T, running: &[String]) {
        let mut seen = self.lock();
        seen.retain(|held, _| running.iter().any(|host| host == held));
        seen.insert(host.to_owned(), what);
    }

    /// The name reaches the dev server on `host` now, whatever it did
    /// before.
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

    /// What is held has to go away by itself: once the name gets through,
    /// `jiyu doctor` must stop naming it, and nothing restarts the daemon
    /// to make that happen (#104).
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

        // A name whose dev server is gone leaves with the next rejection.
        seen.note(&host, turned, &running);
        seen.note(&other, turned, std::slice::from_ref(&other));
        assert!(seen.get(&host).is_none());
        assert_eq!(seen.get(&other), Some(turned));
    }

    /// The shape has to be narrow enough that an unwell dev server is not
    /// mistaken for an unwilling one (#129).
    #[test]
    fn only_a_refusal_counts_as_one_on_an_upgrade() {
        // Action Cable, measured; and what an origin check usually answers.
        assert!(refuses_upgrade(StatusCode::NOT_FOUND));
        assert!(refuses_upgrade(StatusCode::FORBIDDEN));

        assert!(!refuses_upgrade(StatusCode::SWITCHING_PROTOCOLS));
        // A handshake jiyu itself got wrong.
        assert!(!refuses_upgrade(StatusCode::BAD_REQUEST));
        // A dev server that is restarting, broken, or behind its own proxy.
        assert!(!refuses_upgrade(StatusCode::BAD_GATEWAY));
        assert!(!refuses_upgrade(StatusCode::SERVICE_UNAVAILABLE));
        assert!(!refuses_upgrade(StatusCode::INTERNAL_SERVER_ERROR));
    }
}
