//! Choosing a leaf certificate during the TLS handshake.
//!
//! rustls asks for the certificate synchronously in the middle of the
//! handshake, so this is a shared object guarded by a lock rather than a
//! task that answers messages (docs/design/README.md). Issuing takes well
//! under a millisecond, so issuing under the lock also makes concurrent
//! handshakes for one name share a single issuance.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;

use crate::ca::{Authority, LEAF_LIFETIME};

/// Most leaves kept in memory. Past this, the least recently used goes.
const CACHE_LIMIT: usize = 1024;

/// Most leaves issued per window for names that have no URL. Any page can
/// make the browser start handshakes for arbitrary names, so these are
/// neither cached nor unlimited.
const UNASSIGNED_PER_WINDOW: u32 = 30;
const UNASSIGNED_WINDOW: Duration = Duration::from_secs(10);

/// Most labels before the TLD: `<dir>.<branch>.<repo>` plus one to spare.
const MAX_LABELS: usize = 4;

pub struct Resolver {
    authority: Authority,
    tld: String,
    is_assigned: Box<dyn Fn(&str) -> bool + Send + Sync>,
    state: Mutex<State>,
}

struct State {
    cache: HashMap<String, Cached>,
    unassigned_window_start: Instant,
    unassigned_issued: u32,
}

struct Cached {
    key: Arc<CertifiedKey>,
    issued: Instant,
    last_used: Instant,
}

impl std::fmt::Debug for Resolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Resolver")
            .field("tld", &self.tld)
            .finish_non_exhaustive()
    }
}

impl Resolver {
    /// `is_assigned` tells whether a host has a URL; only those leaves are cached.
    pub fn new(
        authority: Authority,
        tld: &str,
        is_assigned: impl Fn(&str) -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            authority,
            tld: tld.to_owned(),
            is_assigned: Box::new(is_assigned),
            state: Mutex::new(State {
                cache: HashMap::new(),
                unassigned_window_start: Instant::now(),
                unassigned_issued: 0,
            }),
        }
    }

    /// The leaf for `host`, or `None` if jiyu must not present one.
    pub fn leaf_for(&self, host: &str) -> Option<Arc<CertifiedKey>> {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        if !self.within_names(&host) {
            return None;
        }
        let now = Instant::now();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        if let Some(cached) = state.cache.get_mut(&host)
            && now.duration_since(cached.issued) < renew_after()
        {
            cached.last_used = now;
            return Some(cached.key.clone());
        }

        if !(self.is_assigned)(&host) {
            if now.duration_since(state.unassigned_window_start) >= UNASSIGNED_WINDOW {
                state.unassigned_window_start = now;
                state.unassigned_issued = 0;
            }
            if state.unassigned_issued >= UNASSIGNED_PER_WINDOW {
                tracing::debug!(%host, "too many certificates for unassigned names; refusing");
                return None;
            }
            state.unassigned_issued += 1;
            return self.issue(&host);
        }

        let key = self.issue(&host)?;
        if state.cache.len() >= CACHE_LIMIT && !state.cache.contains_key(&host) {
            let oldest = state
                .cache
                .iter()
                .min_by_key(|(_, c)| c.last_used)
                .map(|(h, _)| h.clone());
            if let Some(oldest) = oldest {
                state.cache.remove(&oldest);
            }
        }
        state.cache.insert(
            host,
            Cached {
                key: key.clone(),
                issued: now,
                last_used: now,
            },
        );
        Some(key)
    }

    /// Whether `host` is a name jiyu could assign: under the TLD, with at
    /// most four labels before it, each a valid DNS label.
    fn within_names(&self, host: &str) -> bool {
        let Some(rest) = host
            .strip_suffix(&self.tld)
            .and_then(|rest| rest.strip_suffix('.'))
        else {
            return false;
        };
        let labels: Vec<&str> = rest.split('.').collect();
        labels.len() <= MAX_LABELS && labels.iter().all(|label| is_dns_label(label))
    }

    fn issue(&self, host: &str) -> Option<Arc<CertifiedKey>> {
        match self.authority.issue(host) {
            Ok(key) => Some(key),
            Err(err) => {
                tracing::error!(%host, %err, "issuing a certificate failed");
                None
            }
        }
    }

    #[cfg(test)]
    fn cached(&self) -> usize {
        self.state.lock().unwrap().cache.len()
    }
}

impl ResolvesServerCert for Resolver {
    fn resolve(&self, client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        self.leaf_for(client_hello.server_name()?)
    }
}

/// Leaves are replaced once half their lifetime has passed.
fn renew_after() -> Duration {
    LEAF_LIFETIME.unsigned_abs() / 2
}

fn is_dns_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ca;

    fn resolver(dir: &tempfile::TempDir) -> Resolver {
        ca::generate(dir.path(), &["localhost"]).unwrap();
        let authority = Authority::load(dir.path()).unwrap();
        Resolver::new(authority, "localhost", |host| host == "main.shop.localhost")
    }

    #[test]
    fn assigned_names_are_issued_once_and_cached() {
        let dir = tempfile::tempdir().unwrap();
        let r = resolver(&dir);
        let first = r.leaf_for("main.shop.localhost").unwrap();
        let again = r.leaf_for("Main.Shop.localhost.").unwrap();
        assert!(Arc::ptr_eq(&first, &again));
        assert_eq!(r.cached(), 1);
    }

    #[test]
    fn unassigned_names_get_a_leaf_that_is_not_kept() {
        let dir = tempfile::tempdir().unwrap();
        let r = resolver(&dir);
        assert!(r.leaf_for("gone.shop.localhost").is_some());
        assert_eq!(r.cached(), 0);
    }

    #[test]
    fn unassigned_names_are_rate_limited() {
        let dir = tempfile::tempdir().unwrap();
        let r = resolver(&dir);
        for n in 0..UNASSIGNED_PER_WINDOW {
            assert!(r.leaf_for(&format!("x{n}.localhost")).is_some());
        }
        assert!(r.leaf_for("one-more.localhost").is_none());
        // Assigned names are not affected.
        assert!(r.leaf_for("main.shop.localhost").is_some());
    }

    #[test]
    fn names_jiyu_would_never_assign_get_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let r = resolver(&dir);
        for host in [
            "example.com",
            "localhost",
            "evil-localhost",
            "a.b.c.d.e.localhost",
            "under_score.localhost",
            "-lead.localhost",
            &format!("{}.localhost", "a".repeat(64)),
        ] {
            assert!(r.leaf_for(host).is_none(), "{host}");
        }
    }
}
