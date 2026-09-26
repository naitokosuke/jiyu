//! Choosing a leaf certificate during the TLS handshake.
//!
//! rustls asks for the certificate synchronously in the middle of the
//! handshake, so this is a shared object guarded by a lock rather than a
//! task that answers messages (docs/design/README.md). Issuing takes well
//! under a millisecond, so issuing under the lock also makes concurrent
//! handshakes for one name share a single issuance.
//!
//! The authority sits under that lock too, rather than beside it. The CA
//! can be made again while the daemon runs — `jiyu trust --renew` does
//! exactly that — and every leaf in the cache goes stale the moment it is,
//! because its root has just left the trust store. Keeping both under one
//! lock makes the swap and the emptying of the cache a single step, so no
//! handshake can fall between them and be handed a leaf from a CA nothing
//! trusts any more.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;

use time::OffsetDateTime;

use crate::ca::Authority;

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
    tld: String,
    is_assigned: Box<dyn Fn(&str) -> bool + Send + Sync>,
    state: Mutex<State>,
}

struct State {
    authority: Authority,
    cache: HashMap<String, Cached>,
    unassigned_window_start: Instant,
    unassigned_issued: u32,
}

struct Cached {
    key: Arc<CertifiedKey>,
    /// When the certificate stops being valid, which is a wall clock date.
    /// The monotonic clock cannot stand in for it: on macOS it stops while
    /// the machine sleeps, so a laptop shut most of the day would hold a
    /// certificate that expired days ago and keep serving it.
    not_after: OffsetDateTime,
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
            tld: tld.to_owned(),
            is_assigned: Box::new(is_assigned),
            state: Mutex::new(State {
                authority,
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
            && still_good(cached.not_after, OffsetDateTime::now_utc())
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
            return state.issue(&host).map(|leaf| leaf.key);
        }

        let leaf = state.issue(&host)?;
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
        let key = leaf.key.clone();
        state.cache.insert(
            host,
            Cached {
                key: leaf.key,
                not_after: leaf.not_after,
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

    /// Issues from `authority` from now on, and forgets every leaf issued
    /// from the one before it. Says whether anything changed.
    ///
    /// Nothing happens when `authority` is the CA already in use, which is
    /// what makes this safe to call on a timer: the caller does not have to
    /// know whether the CA on disk is the one being signed with, only that
    /// it loaded.
    ///
    /// The cache is emptied rather than left to expire because a cached
    /// leaf outliving the CA that signed it is exactly the failure this
    /// exists to prevent: its chain ends at a root the trust store no
    /// longer holds, so the browser rejects it however fresh its dates are.
    pub fn adopt(&self, authority: Authority) -> bool {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.authority.intermediate() == authority.intermediate() {
            return false;
        }
        state.authority = authority;
        state.cache.clear();
        true
    }

    #[cfg(test)]
    fn cached(&self) -> usize {
        self.state.lock().unwrap().cache.len()
    }
}

impl State {
    /// Issues a leaf from the authority in use. Called with the lock held,
    /// so a failure here cannot be answered by anything but `None`.
    fn issue(&self, host: &str) -> Option<crate::ca::Leaf> {
        match self.authority.issue(host) {
            Ok(leaf) => Some(leaf),
            Err(err) => {
                tracing::error!(%host, %err, "issuing a certificate failed");
                None
            }
        }
    }
}

impl ResolvesServerCert for Resolver {
    fn resolve(&self, client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        self.leaf_for(client_hello.server_name()?)
    }
}

/// How much of a leaf's life has to be left for it to be handed out again.
/// A handshake takes milliseconds, so an hour is ample, and it keeps a
/// certificate from expiring in the middle of a long-lived connection.
const RENEW_BEFORE: time::Duration = time::Duration::hours(1);

/// Whether a cached leaf can still be presented at `now`.
///
/// Both moments are wall clock, because that is what decides whether a
/// browser accepts the certificate. Measuring how long the leaf has been
/// held instead would be measuring the wrong thing: on macOS the monotonic
/// clock stops while the machine sleeps, so a laptop that is shut most of
/// the day would keep presenting a certificate that expired days ago.
fn still_good(not_after: OffsetDateTime, now: OffsetDateTime) -> bool {
    now + RENEW_BEFORE < not_after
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
    use crate::ca::{self, LEAF_LIFETIME};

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

    /// The rule is about the certificate's own dates, not about how long
    /// jiyu has held it. A machine that slept for a week wakes with a leaf
    /// that expired while it slept.
    #[test]
    fn a_leaf_is_kept_until_its_own_expiry_comes_near() {
        let now = OffsetDateTime::now_utc();
        assert!(still_good(now + time::Duration::days(7), now));
        assert!(still_good(now + time::Duration::hours(2), now));
        assert!(!still_good(now + time::Duration::minutes(30), now));
        assert!(!still_good(now - time::Duration::days(1), now));

        // Exactly `RENEW_BEFORE` left is not enough: that margin is what a
        // long-lived connection is given, so it has to be whole.
        assert!(!still_good(now + RENEW_BEFORE, now));
        assert!(still_good(now + RENEW_BEFORE + time::Duration::seconds(1), now));

        // The same leaf, seen a week later by a machine that was asleep.
        let issued_expiry = now + LEAF_LIFETIME;
        assert!(!still_good(issued_expiry, now + time::Duration::days(8)));
    }

    #[test]
    fn issuing_says_when_the_leaf_stops_being_valid() {
        let dir = tempfile::tempdir().unwrap();
        ca::generate(dir.path(), &["localhost"]).unwrap();
        let authority = Authority::load(dir.path()).unwrap();
        let leaf = authority.issue("main.shop.localhost").unwrap();
        let left = leaf.not_after - OffsetDateTime::now_utc();
        assert!(left <= LEAF_LIFETIME && left > LEAF_LIFETIME - time::Duration::minutes(1));
    }

    /// What `jiyu trust --renew` leaves behind: the CA in the directory is
    /// another one, and the leaf handed out before it was replaced was
    /// signed by a root that has just left the System keychain.
    #[test]
    fn a_new_ca_takes_over_and_its_leaves_replace_the_old_ones() {
        let dir = tempfile::tempdir().unwrap();
        let r = resolver(&dir);
        let before = r.leaf_for("main.shop.localhost").unwrap();
        assert_eq!(r.cached(), 1);

        ca::generate(dir.path(), &["localhost"]).unwrap();
        let renewed = Authority::load(dir.path()).unwrap();
        let intermediate = renewed.intermediate().clone();
        assert!(r.adopt(renewed));
        assert_eq!(r.cached(), 0, "a leaf from the old CA outlived the swap");

        let after = r.leaf_for("main.shop.localhost").unwrap();
        assert!(!Arc::ptr_eq(&before, &after));
        assert_eq!(after.cert[1], intermediate);
        assert_ne!(before.cert[1], after.cert[1]);
    }

    /// The daemon looks at the CA on a timer, so the ordinary case is that
    /// nothing changed; finding the same CA again must not throw away the
    /// leaves that are still perfectly good.
    #[test]
    fn the_same_ca_loaded_again_is_not_a_change() {
        let dir = tempfile::tempdir().unwrap();
        let r = resolver(&dir);
        let before = r.leaf_for("main.shop.localhost").unwrap();

        assert!(!r.adopt(Authority::load(dir.path()).unwrap()));
        assert_eq!(r.cached(), 1);
        assert!(Arc::ptr_eq(&before, &r.leaf_for("main.shop.localhost").unwrap()));
    }

    #[test]
    fn unassigned_names_get_a_leaf_that_is_not_kept() {
        let dir = tempfile::tempdir().unwrap();
        let r = resolver(&dir);
        assert!(r.leaf_for("gone.shop.localhost").is_some());
        assert_eq!(r.cached(), 0);
    }

    /// The cache is bounded because a page can start a handshake for any
    /// name it likes, and the memory budget of 常駐時の資源 is what bounds
    /// it. At the limit the least recently used leaf goes, and the one
    /// just asked for stays.
    #[test]
    fn the_cache_stops_at_its_limit_and_drops_the_oldest() {
        let dir = tempfile::tempdir().unwrap();
        ca::generate(dir.path(), &["localhost"]).unwrap();
        let authority = Authority::load(dir.path()).unwrap();
        let r = Resolver::new(authority, "localhost", |_| true);

        let host = |n: usize| format!("h{n}.shop.localhost");
        for n in 0..CACHE_LIMIT {
            assert!(r.leaf_for(&host(n)).is_some());
        }
        assert_eq!(r.cached(), CACHE_LIMIT);

        // Touch the first one so that the second is the oldest.
        let first = r.leaf_for(&host(0)).unwrap();
        assert_eq!(r.cached(), CACHE_LIMIT, "a name already held costs no room");

        assert!(r.leaf_for(&host(CACHE_LIMIT)).is_some());
        assert_eq!(r.cached(), CACHE_LIMIT, "one in, one out");
        assert!(
            Arc::ptr_eq(&r.leaf_for(&host(0)).unwrap(), &first),
            "the one just used is not the one dropped"
        );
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
