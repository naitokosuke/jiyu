//! Recognizing a dev server that turned the request away because of its
//! host check, so the browser gets the fix instead of a bare 403 (ADR 0014).
//!
//! Frameworks check the Host header against a list of allowed names to
//! guard against DNS rebinding. `.localhost` names pass the defaults of
//! Vite, Rails, and Django, but a project that set its own list rejects
//! them. jiyu never edits the project; it shows the change to make.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use hyper::StatusCode;

/// The largest response jiyu reads to recognize a rejection. The messages
/// it looks for are short; anything longer is passed through untouched.
pub const MAX_BODY: usize = 64 * 1024;

/// A dev server's host check turned the request away.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rejection {
    pub framework: &'static str,
    /// Where the setting lives.
    pub file: &'static str,
    /// The change, as a diff to apply.
    pub diff: &'static str,
}

const VITE: Rejection = Rejection {
    framework: "Vite",
    file: "vite.config.ts (or .js, .mjs)",
    diff: " export default defineConfig({
   server: {
-    allowedHosts: [...],
+    allowedHosts: [..., '.localhost'],
   },
 })",
};

const WEBPACK: Rejection = Rejection {
    framework: "webpack-dev-server",
    file: "webpack.config.js",
    diff: " devServer: {
-  allowedHosts: [...],
+  allowedHosts: [..., '.localhost'],
 },",
};

/// Rails already holds `".localhost"` in its development default, so
/// adding it again — which is what jiyu suggested until this was tried
/// against a real Rails — changes nothing. A leading dot becomes
/// `/\A(?:[a-z0-9-]+\.)?localhost\z/` (`HostAuthorization::Permissions`),
/// which is one label and no more, while every jiyu name has at least two.
/// A regexp is wrapped in `\A...\z` by the same code, so it must carry no
/// anchors of its own. Checked against Rails 7.2.3.
const RAILS: Rejection = Rejection {
    framework: "Rails",
    file: "config/environments/development.rb",
    diff: " Rails.application.configure do
+  config.hosts << /.*\\.localhost/
 end",
};

const DJANGO: Rejection = Rejection {
    framework: "Django",
    file: "settings.py",
    diff: "-ALLOWED_HOSTS = [...]
+ALLOWED_HOSTS = [..., \".localhost\"]",
};

/// A rejection and the dev server that answered with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Turned {
    pub rejection: Rejection,
    /// The process that turned the name away. Another process listening
    /// under the same name is another dev server, and has not rejected
    /// anything.
    pub pid: u32,
}

/// The names dev servers have turned away, as the proxy has seen them.
///
/// The guide page answers the browser that met the rejection, but the
/// browser is often not where the user is, so the rejection has to outlive
/// the request that met it for `jiyu doctor` to name it (#104).
///
/// It must not outlive it by much. A rejection is a property of a request
/// rather than a state of the machine: the user adds the line the guide
/// page shows, the dev server restarts, and the name gets through. So only
/// the last word about each name is kept, and the proxy drops it the
/// moment that name gets an answer which is not a host check — an event it
/// sees on the very next request, without the daemon being restarted.
#[derive(Debug, Default)]
pub struct Rejections {
    seen: Mutex<HashMap<String, Turned>>,
}

impl Rejections {
    /// Remembers that the dev server on `host` turned the name away.
    ///
    /// `running` is the hosts that currently have a dev server; names that
    /// left the list since are dropped, so nothing accumulates for the
    /// life of the daemon.
    pub fn note(&self, host: &str, turned: Turned, running: &[String]) {
        let mut seen = self.lock();
        seen.retain(|held, _| running.iter().any(|host| host == held));
        seen.insert(host.to_owned(), turned);
    }

    /// The dev server on `host` answered as itself, so whatever it turned
    /// away before, the name reaches it now.
    pub fn accepted(&self, host: &str) {
        self.lock().remove(host);
    }

    pub fn get(&self, host: &str) -> Option<Turned> {
        self.lock().get(host).copied()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Turned>> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Recognizes a host check rejection from its status and body.
pub fn detect(status: StatusCode, body: &[u8]) -> Option<Rejection> {
    if status != StatusCode::FORBIDDEN && status != StatusCode::BAD_REQUEST {
        return None;
    }
    let body = String::from_utf8_lossy(body);
    let signatures: [(StatusCode, &str, Rejection); 4] = [
        // Vite 6.0.9 and later.
        (StatusCode::FORBIDDEN, "server.allowedHosts", VITE),
        (StatusCode::FORBIDDEN, "Invalid Host header", WEBPACK),
        // ActionDispatch::HostAuthorization.
        (StatusCode::FORBIDDEN, "Blocked hosts:", RAILS),
        // DisallowedHost with DEBUG on.
        (StatusCode::BAD_REQUEST, "ALLOWED_HOSTS", DJANGO),
    ];
    signatures
        .into_iter()
        .find(|(s, needle, _)| *s == status && body.contains(needle))
        .map(|(_, _, rejection)| rejection)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_the_host_checks_of_common_frameworks() {
        let vite = "Blocked request. This host (\"web.main.shop.localhost\") is not allowed.\n\
                    To allow this host, add \"web.main.shop.localhost\" to `server.allowedHosts` in vite.config.js.";
        assert_eq!(detect(StatusCode::FORBIDDEN, vite.as_bytes()), Some(VITE));
        assert_eq!(
            detect(StatusCode::FORBIDDEN, b"Invalid Host header"),
            Some(WEBPACK)
        );
        let rails = "<h1>Blocked hosts: main.shop.localhost</h1><p>To allow requests to these hosts, make sure they are valid hostnames";
        assert_eq!(detect(StatusCode::FORBIDDEN, rails.as_bytes()), Some(RAILS));
        let django = "Invalid HTTP_HOST header: 'main.shop.localhost'. You may need to add 'main.shop.localhost' to ALLOWED_HOSTS.";
        assert_eq!(detect(StatusCode::BAD_REQUEST, django.as_bytes()), Some(DJANGO));
    }

    /// What is held has to go away by itself: once the name gets through,
    /// `jiyu doctor` must stop naming it, and nothing restarts the daemon
    /// to make that happen (#104).
    #[test]
    fn a_held_rejection_ends_when_the_name_gets_through_or_stops_running() {
        let host = "main.shop.localhost".to_owned();
        let other = "api.main.shop.localhost".to_owned();
        let running = [host.clone(), other.clone()];
        let seen = Rejections::default();
        assert!(seen.get(&host).is_none());

        let turned = Turned {
            rejection: VITE,
            pid: 42,
        };
        seen.note(&host, turned, &running);
        assert_eq!(seen.get(&host), Some(turned));

        seen.accepted(&host);
        assert!(seen.get(&host).is_none());

        // A name whose dev server is gone leaves with the next rejection.
        seen.note(&host, turned, &running);
        seen.note(&other, turned, std::slice::from_ref(&other));
        assert!(seen.get(&host).is_none());
        assert_eq!(seen.get(&other), Some(turned));
    }

    #[test]
    fn other_errors_pass_through() {
        assert_eq!(detect(StatusCode::FORBIDDEN, b"You are not logged in"), None);
        assert_eq!(detect(StatusCode::OK, b"server.allowedHosts"), None);
        assert_eq!(detect(StatusCode::NOT_FOUND, b"Invalid Host header"), None);
    }
}
