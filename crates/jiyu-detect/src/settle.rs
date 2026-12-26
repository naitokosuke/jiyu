use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use crate::candidate::ServerId;

pub const SETTLE: Duration = Duration::from_millis(500);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Appeared(ServerId),
    Vanished(ServerId),
}

#[derive(Debug)]
pub struct Settler {
    settle: Duration,
    reported: BTreeSet<ServerId>,
    appearing: BTreeMap<ServerId, Instant>,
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

    pub fn observe(&mut self, now: Instant, seen: impl IntoIterator<Item = ServerId>) -> Vec<Change> {
        let seen: BTreeSet<ServerId> = seen.into_iter().collect();
        let mut changes = Vec::new();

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

    pub fn is_reported(&self, id: ServerId) -> bool {
        self.reported.contains(&id)
    }

    pub fn forget(&mut self, id: ServerId) {
        self.reported.remove(&id);
        self.appearing.remove(&id);
        self.vanishing.remove(&id);
    }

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
    fn a_server_back_from_a_gap_has_to_be_gone_a_whole_settle_again() {
        let t = Instant::now();
        let mut s = Settler::new(SETTLE);
        s.observe(at(t, 0), [A]);
        s.observe(at(t, 500), [A]);
        assert!(s.observe(at(t, 1000), []).is_empty());
        assert!(s.observe(at(t, 1200), [A]).is_empty());
        assert_eq!(s.next_deadline(), None, "nothing is pending once it is back");

        assert!(s.observe(at(t, 1300), []).is_empty());
        assert!(
            s.observe(at(t, 1600), []).is_empty(),
            "gone 300ms since it came back, not 600ms since the first gap"
        );
        assert_eq!(s.observe(at(t, 1800), []), [Change::Vanished(A)]);
    }

    #[test]
    fn a_server_that_comes_back_before_settling_starts_its_wait_over() {
        let t = Instant::now();
        let mut s = Settler::new(SETTLE);
        s.observe(at(t, 0), [A]);
        s.observe(at(t, 300), []);
        assert!(s.observe(at(t, 400), [A]).is_empty());
        assert!(s.observe(at(t, 600), [A]).is_empty(), "lasted 200ms, not 600ms");
        assert_eq!(s.next_deadline(), Some(at(t, 900)));
        assert_eq!(s.observe(at(t, 900), [A]), [Change::Appeared(A)]);
    }

    #[test]
    fn the_next_deadline_is_the_soonest_of_everything_pending() {
        let t = Instant::now();
        let mut s = Settler::new(SETTLE);
        s.observe(at(t, 0), [A]);
        s.observe(at(t, 500), [A]);
        s.observe(at(t, 600), [B]);
        assert_eq!(s.next_deadline(), Some(at(t, 1100)), "B appearing, A vanishing");

        s.observe(at(t, 700), [A, B]);
        assert_eq!(s.next_deadline(), Some(at(t, 1100)), "B alone");

        let changes = s.observe(at(t, 1100), [B]);
        assert_eq!(changes, [Change::Appeared(B)]);
        assert_eq!(s.next_deadline(), Some(at(t, 1600)), "A vanishing since 1100");
    }

    #[test]
    fn appearing_and_vanishing_in_one_scan_are_both_reported() {
        let t = Instant::now();
        let mut s = Settler::new(Duration::ZERO);
        assert_eq!(s.observe(t, [A]), [Change::Appeared(A)]);
        assert_eq!(s.observe(t, [B]), [Change::Appeared(B), Change::Vanished(A)]);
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
