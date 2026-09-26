//! Holding back changes until they have lasted long enough, so short-lived
//! processes and flapping listeners do not assign and remove URLs.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use crate::candidate::ServerId;

/// How long a change must last before it is reported (ADR 0007).
pub const SETTLE: Duration = Duration::from_millis(500);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Appeared(ServerId),
    Vanished(ServerId),
}

/// Tracks which servers have been reported and which changes are pending.
#[derive(Debug)]
pub struct Settler {
    settle: Duration,
    reported: BTreeSet<ServerId>,
    /// Servers seen but not yet reported, with the time they were first seen.
    appearing: BTreeMap<ServerId, Instant>,
    /// Reported servers not seen since the given time.
    vanishing: BTreeMap<ServerId, Instant>,
}

impl Settler {
    pub fn new(settle: Duration) -> Self {
        Self {
            settle,
            reported: BTreeSet::new(),
            appearing: BTreeMap::new(),
            vanishing: BTreeMap::new(),
        }
    }

    /// Takes the servers seen in a scan at `now` and returns the changes that
    /// have now lasted long enough.
    pub fn observe(&mut self, now: Instant, seen: impl IntoIterator<Item = ServerId>) -> Vec<Change> {
        let seen: BTreeSet<ServerId> = seen.into_iter().collect();
        let mut changes = Vec::new();

        // A server that disappears before it settles was short-lived; forget it.
        self.appearing.retain(|id, _| seen.contains(id));
        for &id in &seen {
            if self.reported.contains(&id) {
                self.vanishing.remove(&id);
                continue;
            }
            let since = *self.appearing.entry(id).or_insert(now);
            if now.duration_since(since) >= self.settle {
                self.appearing.remove(&id);
                self.reported.insert(id);
                changes.push(Change::Appeared(id));
            }
        }

        let missing: Vec<ServerId> = self.reported.difference(&seen).copied().collect();
        for id in missing {
            let since = *self.vanishing.entry(id).or_insert(now);
            if now.duration_since(since) >= self.settle {
                self.vanishing.remove(&id);
                self.reported.remove(&id);
                changes.push(Change::Vanished(id));
            }
        }
        changes
    }

    /// Whether `id` has been reported as appeared and not yet as vanished.
    pub fn is_reported(&self, id: ServerId) -> bool {
        self.reported.contains(&id)
    }

    /// Forgets `id`, so that a server still listening is reported as having
    /// appeared again.
    ///
    /// For when what jiyu makes of a server changes while the server itself
    /// does not: tying its port to a directory by hand, or untying it
    /// (ADR 0024). Without this the settler sees no change and nothing is
    /// reported until the server restarts.
    pub fn forget(&mut self, id: ServerId) {
        self.reported.remove(&id);
        self.appearing.remove(&id);
        self.vanishing.remove(&id);
    }

    /// When the next pending change will have settled, so the caller can
    /// scan again then instead of waiting for the regular interval.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.appearing
            .values()
            .chain(self.vanishing.values())
            .min()
            .map(|since| *since + self.settle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: ServerId = ServerId { pid: 1, port: 5173 };
    const B: ServerId = ServerId { pid: 2, port: 3000 };

    fn at(start: Instant, millis: u64) -> Instant {
        start + Duration::from_millis(millis)
    }

    #[test]
    fn reports_a_server_once_it_has_lasted() {
        let t = Instant::now();
        let mut s = Settler::new(SETTLE);
        assert!(s.observe(at(t, 0), [A]).is_empty());
        assert_eq!(s.next_deadline(), Some(at(t, 500)));
        assert_eq!(s.observe(at(t, 500), [A]), [Change::Appeared(A)]);
        assert!(s.observe(at(t, 1500), [A]).is_empty());
    }

    #[test]
    fn ignores_a_server_that_vanishes_before_settling() {
        let t = Instant::now();
        let mut s = Settler::new(SETTLE);
        s.observe(at(t, 0), [A]);
        assert!(s.observe(at(t, 300), []).is_empty());
        assert!(s.observe(at(t, 1000), []).is_empty());
        assert_eq!(s.next_deadline(), None);
    }

    #[test]
    fn a_brief_gap_does_not_remove_a_server() {
        let t = Instant::now();
        let mut s = Settler::new(SETTLE);
        s.observe(at(t, 0), [A]);
        s.observe(at(t, 500), [A]);
        assert!(s.observe(at(t, 1000), []).is_empty());
        assert!(s.observe(at(t, 1200), [A]).is_empty());
        assert!(s.observe(at(t, 2000), [A]).is_empty());
    }

    #[test]
    fn reports_a_server_gone_for_long_enough() {
        let t = Instant::now();
        let mut s = Settler::new(SETTLE);
        s.observe(at(t, 0), [A, B]);
        s.observe(at(t, 500), [A, B]);
        assert!(s.observe(at(t, 1000), [B]).is_empty());
        assert_eq!(s.observe(at(t, 1500), [B]), [Change::Vanished(A)]);
    }

    #[test]
    fn zero_settle_reports_immediately() {
        let t = Instant::now();
        let mut s = Settler::new(Duration::ZERO);
        assert_eq!(s.observe(t, [A]), [Change::Appeared(A)]);
        assert_eq!(s.observe(t, []), [Change::Vanished(A)]);
    }

    /// The caller asks which servers the core already knows about, to tell
    /// a scan's news from what it has already said. A settler that
    /// answered the same for every server would have it report a running
    /// one again, or never report one at all.
    #[test]
    fn a_server_counts_as_reported_only_between_appearing_and_vanishing() {
        let t = Instant::now();
        let mut s = Settler::new(SETTLE);
        assert!(!s.is_reported(A), "nothing has been said about it yet");

        s.observe(at(t, 0), [A]);
        assert!(!s.is_reported(A), "seen, but not yet settled");

        s.observe(at(t, 500), [A]);
        assert!(s.is_reported(A));
        assert!(!s.is_reported(B), "another server is not this one");

        s.observe(at(t, 1000), []);
        assert!(s.is_reported(A), "gone, but not yet for long enough");

        s.observe(at(t, 1500), []);
        assert!(!s.is_reported(A));
    }

    /// Tying a port to a directory by hand, or untying it, changes what
    /// jiyu makes of a server without the server itself changing
    /// (ADR 0024). The settler is told to forget it, so the next scan
    /// reports it as having appeared and the core names it again. Without
    /// that, nothing is reported until the server restarts.
    #[test]
    fn a_forgotten_server_is_reported_as_appearing_again() {
        let t = Instant::now();
        let mut s = Settler::new(SETTLE);
        s.observe(at(t, 0), [A]);
        assert_eq!(s.observe(at(t, 500), [A]), [Change::Appeared(A)]);
        assert!(s.observe(at(t, 1000), [A]).is_empty(), "no news");

        s.forget(A);
        assert!(!s.is_reported(A));
        assert!(
            s.observe(at(t, 1500), [A]).is_empty(),
            "it has to last again before it is reported again"
        );
        assert_eq!(s.observe(at(t, 2000), [A]), [Change::Appeared(A)]);
    }

    /// Forgetting a server that is on its way out drops the pending change
    /// with it, so the deadline it set does not wake a scan for news that
    /// will not come.
    #[test]
    fn forgetting_a_server_drops_what_was_pending_for_it() {
        let t = Instant::now();
        let mut s = Settler::new(SETTLE);
        s.observe(at(t, 0), [A]);
        s.observe(at(t, 500), [A]);
        s.observe(at(t, 1000), []);
        assert_eq!(s.next_deadline(), Some(at(t, 1500)), "vanishing");

        s.forget(A);
        assert_eq!(s.next_deadline(), None);
        assert!(s.observe(at(t, 2000), []).is_empty(), "nothing to report");
    }
}
