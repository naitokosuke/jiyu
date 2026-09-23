//! The degradation table: which parts of jiyu are not working, why, and how
//! to fix them (docs/design/README.md, requirements: 縮退と修復).
//!
//! `jiyu ls`, `jiyu doctor`, and desktop notifications all read this one
//! table, so they never disagree about what is wrong. What they show
//! follows from the kind of each row:
//!
//! - A part the user turned down in `jiyu init` is shown as their choice,
//!   never notified, and never pushed to be fixed.
//! - A part that used to work and stopped (trust lost after an OS update,
//!   for example) is notified once, when it is first seen.
//! - Anything else that fails is shown with the command that fixes it.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// A part of jiyu that can degrade.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Item {
    /// jiyu's root CA in the OS trust store (ADR 0005).
    Trust,
    /// Ports 80 and 443 (ADR 0006).
    StandardPorts,
    /// Starting at login (ADR 0010).
    Autostart,
    /// Desktop notifications (ADR 0019).
    Notifications,
    /// The shell hook that sets SSR CA variables (ADR 0009).
    ShellHook,
    /// The resolver file that sends jiyu's TLD to its own DNS, on a
    /// machine whose resolver does not turn those names into loopback by
    /// itself (ADR 0003).
    NameResolution,
}

impl Item {
    pub const ALL: [Item; 6] = [
        Item::Trust,
        Item::StandardPorts,
        Item::Autostart,
        Item::Notifications,
        Item::ShellHook,
        Item::NameResolution,
    ];

    /// The command that fixes the item.
    pub fn fix(self) -> &'static str {
        match self {
            Item::Trust => "jiyu trust",
            Item::StandardPorts
            | Item::Autostart
            | Item::Notifications
            | Item::ShellHook
            | Item::NameResolution => "jiyu doctor --fix",
        }
    }
}

/// The result of checking an item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Check {
    Ok,
    Failing { cause: String },
}

/// What is kept across restarts for each item, so that "used to work" and
/// "already notified" survive the daemon restarting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct History {
    pub was_ok: bool,
    pub notified: bool,
}

/// One row of the table as shown to the user.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub item: Item,
    pub ok: bool,
    pub cause: Option<String>,
    pub fix: Option<String>,
    /// The user turned this down in `jiyu init`.
    pub declined: bool,
    /// It used to work and stopped.
    pub lost: bool,
}

/// A part that stopped working and should be announced once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub item: Item,
    pub cause: String,
}

#[derive(Clone, Debug, Default)]
pub struct Health {
    history: BTreeMap<Item, History>,
    current: BTreeMap<Item, Status>,
    declined: BTreeSet<Item>,
}

impl Health {
    pub fn new(history: BTreeMap<Item, History>, declined: BTreeSet<Item>) -> Self {
        Self {
            history,
            current: BTreeMap::new(),
            declined,
        }
    }

    pub fn history(&self) -> &BTreeMap<Item, History> {
        &self.history
    }

    pub fn declined(&self) -> &BTreeSet<Item> {
        &self.declined
    }

    /// Records that the user turned `items` down, or accepted them.
    ///
    /// A part turned down is shown as their choice and no longer announced,
    /// so this must take effect while jiyu runs, not at the next start.
    pub fn set_declined(&mut self, items: &[Item], declined: bool) {
        for item in items {
            if declined {
                self.declined.insert(*item);
            } else {
                self.declined.remove(item);
            }
        }
    }

    /// Records a check. Returns a notice when the item has just been found
    /// broken after working, and has not been announced yet.
    pub fn report(&mut self, item: Item, check: Check) -> Option<Notice> {
        let declined = self.declined.contains(&item);
        let history = self.history.entry(item).or_default();
        let (status, notice) = match check {
            Check::Ok => {
                *history = History {
                    was_ok: true,
                    notified: false,
                };
                (
                    Status {
                        item,
                        ok: true,
                        cause: None,
                        fix: None,
                        declined,
                        lost: false,
                    },
                    None,
                )
            }
            Check::Failing { cause } => {
                let lost = history.was_ok && !declined;
                let notice = (lost && !history.notified).then(|| Notice {
                    item,
                    cause: cause.clone(),
                });
                if notice.is_some() {
                    history.notified = true;
                }
                let fix = (!declined).then(|| item.fix().to_owned());
                (
                    Status {
                        item,
                        ok: false,
                        cause: Some(cause),
                        fix,
                        declined,
                        lost,
                    },
                    notice,
                )
            }
        };
        self.current.insert(item, status);
        notice
    }

    /// Whether `item` worked at its last check; `None` before any check.
    pub fn is_ok(&self, item: Item) -> Option<bool> {
        self.current.get(&item).map(|s| s.ok)
    }

    /// Every checked item, in a fixed order.
    pub fn statuses(&self) -> Vec<Status> {
        self.current.values().cloned().collect()
    }

    /// Failing items to put at the top of `jiyu ls`: everything failing
    /// except what the user chose to turn down.
    pub fn problems(&self) -> Vec<Status> {
        self.current
            .values()
            .filter(|s| !s.ok && !s.declined)
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failing(cause: &str) -> Check {
        Check::Failing { cause: cause.into() }
    }

    #[test]
    fn a_part_that_never_worked_is_shown_but_not_announced() {
        let mut health = Health::default();
        assert_eq!(health.report(Item::Trust, failing("not trusted")), None);
        let problems = health.problems();
        assert_eq!(problems.len(), 1);
        assert!(!problems[0].lost);
        assert_eq!(problems[0].fix.as_deref(), Some("jiyu trust"));
    }

    #[test]
    fn a_part_that_stops_working_is_announced_once() {
        let mut health = Health::default();
        health.report(Item::Trust, Check::Ok);
        let notice = health.report(Item::Trust, failing("trust was removed"));
        assert_eq!(
            notice,
            Some(Notice {
                item: Item::Trust,
                cause: "trust was removed".into()
            })
        );
        assert!(health.problems()[0].lost);
        assert_eq!(health.report(Item::Trust, failing("trust was removed")), None);
    }

    #[test]
    fn it_is_announced_again_after_recovering_and_breaking_again() {
        let mut health = Health::default();
        health.report(Item::Trust, Check::Ok);
        health.report(Item::Trust, failing("gone"));
        health.report(Item::Trust, Check::Ok);
        assert!(health.report(Item::Trust, failing("gone again")).is_some());
    }

    #[test]
    fn a_declined_part_is_neither_announced_nor_pushed() {
        let mut health = Health::new(BTreeMap::new(), BTreeSet::from([Item::Autostart]));
        health.report(Item::Autostart, Check::Ok);
        assert_eq!(health.report(Item::Autostart, failing("not loaded")), None);
        assert!(health.problems().is_empty());
        let status = &health.statuses()[0];
        assert!(status.declined && !status.ok && status.fix.is_none());
    }

    #[test]
    fn announcements_survive_a_restart() {
        let mut before = Health::default();
        before.report(Item::StandardPorts, Check::Ok);
        before.report(Item::StandardPorts, failing("port 443 is taken"));

        let mut after = Health::new(before.history().clone(), BTreeSet::new());
        assert_eq!(
            after.report(Item::StandardPorts, failing("port 443 is taken")),
            None
        );
        assert!(after.problems()[0].lost);
    }
}
