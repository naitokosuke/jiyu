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
use std::time::Duration;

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

    /// How the item is named to the user, and on the control API: this is
    /// the string in `jiyu_api::HealthStatus::item`, which is what
    /// `jiyu ls` puts at its head and `jiyu ls --json` prints.
    pub fn name(self) -> &'static str {
        match self {
            Item::Trust => "trust",
            Item::StandardPorts => "standard ports",
            Item::Autostart => "start at login",
            Item::Notifications => "notifications",
            Item::ShellHook => "shell hook",
            Item::NameResolution => "name resolution",
        }
    }

    /// The item a row of the control API names, and `None` for a name
    /// this jiyu does not know — a row reported by a daemon newer than
    /// the client reading it.
    ///
    /// It searches [`Item::ALL`] rather than keeping a second list, so
    /// that a name and the item it names cannot drift apart.
    pub fn from_name(name: &str) -> Option<Item> {
        Item::ALL.into_iter().find(|item| item.name() == name)
    }

    /// Who still reaches the URLs jiyu has handed out while this item is
    /// failing (requirements: 縮退と修復).
    ///
    /// The cost of a degradation belongs to the thing that degraded, not
    /// to whoever happens to be asking. `jiyu url` used to decide it from
    /// a list of item names it kept itself, which held one name; the row
    /// added for name resolution two days earlier had the same cost and
    /// was not on that list, so an agent was handed a URL that reached
    /// nothing and a zero exit saying it was fine (#193). Asked here, a
    /// row added later cannot slip the same way: the match is exhaustive,
    /// so a new [`Item`] stops this crate compiling until whoever adds it
    /// says what its failure costs.
    pub fn reach_when_broken(self) -> Reach {
        match self {
            // 「一つの機能の縮退がほかの機能の稼働を妨げない」 names trust
            // as the example: the URL still carries the request, and the
            // browser warns about the certificate on the far end of it.
            Item::Trust | Item::Autostart | Item::Notifications | Item::ShellHook => Reach::Everyone,
            Item::NameResolution => Reach::OwnResolverBrowsers,
            Item::StandardPorts => Reach::Nobody,
        }
    }

    /// How the daemon keeps this row current (docs/design/README.md,
    /// 縮退の記録): the interval it asks at, or the part that reports the
    /// row the moment it changes. Exhaustive, so that a row added without
    /// anyone to watch it does not compile — which is how name resolution
    /// once had a name and a fix and never a row (#171).
    pub fn watch(self) -> Watch {
        match self {
            // Trust is lost to an OS update, which reboots; an hour is
            // what the outline allows the check to cost (docs/design/README.md).
            Item::Trust => Watch::Every(Duration::from_hours(1)),
            // The listener knows the moment the ports come or go.
            Item::StandardPorts => Watch::OnEvent,
            // `jiyu doctor --fix` and System Settings change the first
            // three while the daemon runs, and a minute is how long the
            // table lags them. The names are asked once a minute too: one
            // `getaddrinfo` a minute keeps `mDNSResponder` asleep and still
            // hears about a lost name within the minute
            // (`jiyu::daemon::health::watch_name_resolution`).
            Item::Autostart | Item::Notifications | Item::ShellHook | Item::NameResolution => {
                Watch::Every(Duration::from_secs(60))
            }
        }
    }
}

/// How a row of the table is kept current ([`Item::watch`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Watch {
    /// Asked again this often.
    Every(Duration),
    /// Reported by the part that owns it, the moment it changes.
    OnEvent,
}

impl Watch {
    /// The interval a watcher asks at; `None` for a row that is reported on
    /// the event rather than asked.
    pub fn interval(self) -> Option<Duration> {
        match self {
            Watch::Every(interval) => Some(interval),
            Watch::OnEvent => None,
        }
    }
}

/// Who reaches the URLs jiyu has handed out, worst last: the order is
/// what lets a caller take the greatest of several failing rows and say
/// the one thing that is true of them all.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Reach {
    /// Every client. Something is broken somewhere else.
    Everyone,
    /// Only the browsers that resolve `*.localhost` for themselves —
    /// Chrome since 2015, Firefox since 84, and Edge. Safari has no such
    /// table and asks the OS, and so do curl, an SSR runtime, and
    /// whatever an agent makes its requests with (ADR 0003).
    ///
    /// A flat "no URLs" would be wrong here: the ADR calls this a
    /// degradation to those three browsers, and taking the list away
    /// would take away the one way of working that is left.
    OwnResolverBrowsers,
    /// Nothing at all: the URL jiyu promises carries no port number, and
    /// on the fallback ports nothing carries such a URL to the proxy
    /// (ADR 0006).
    Nobody,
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
            // The row already checked carries both whether it is the
            // user's choice and what would fix it, and both were settled
            // at that check. Without redoing them here, a part just turned
            // down goes on being shown as a problem with a command to run
            // until its next check — an hour away for trust — and that is
            // the pushing the choice was supposed to stop.
            let was_ok = self.history.get(item).is_some_and(|history| history.was_ok);
            if let Some(status) = self.current.get_mut(item) {
                status.declined = declined;
                // The same three lines [`Health::report`] would reach at
                // the item's next check, so that the row says now what it
                // would say then.
                status.lost = was_ok && !declined && !status.ok;
                status.fix = (!declined && !status.ok).then(|| item.fix().to_owned());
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

    /// Every row's name round-trips, so that a client holding the string
    /// the control API sent can ask the item itself what its failure
    /// costs instead of matching the string against a list of its own
    /// (#193).
    #[test]
    fn a_rows_name_leads_back_to_the_item_it_names() {
        for item in Item::ALL {
            assert_eq!(Item::from_name(item.name()), Some(item), "{}", item.name());
        }
        // A row from a daemon newer than this client names nothing here.
        assert_eq!(Item::from_name("quantum entanglement"), None);
    }

    /// Which degradations cost the URLs their reach. The match in
    /// [`Item::reach_when_broken`] is exhaustive, so a row added later
    /// must answer; this says that the answers standing now are the ones
    /// the requirements and the ADRs give.
    #[test]
    fn only_the_ports_and_the_names_take_the_urls_away() {
        // 「一つの機能の縮退がほかの機能の稼働を妨げない」: the URL works,
        // and what is broken is felt elsewhere.
        for item in [Item::Trust, Item::Autostart, Item::Notifications, Item::ShellHook] {
            assert_eq!(item.reach_when_broken(), Reach::Everyone, "{}", item.name());
        }
        // ADR 0006: a URL without a port number reaches nothing at all.
        assert_eq!(Item::StandardPorts.reach_when_broken(), Reach::Nobody);
        // ADR 0003: Chrome, Firefox and Edge resolve these names
        // themselves, and nothing else does.
        assert_eq!(
            Item::NameResolution.reach_when_broken(),
            Reach::OwnResolverBrowsers
        );
    }

    /// Two rows failing at once are one thing to say, and it is the worse
    /// of the two: a machine that has lost both its ports and its names
    /// hands out no URL, not a URL for Chrome.
    #[test]
    fn the_worse_reach_is_the_greater() {
        assert!(Reach::Nobody > Reach::OwnResolverBrowsers);
        assert!(Reach::OwnResolverBrowsers > Reach::Everyone);
        let worst = [Item::NameResolution, Item::StandardPorts, Item::Trust]
            .into_iter()
            .map(Item::reach_when_broken)
            .max();
        assert_eq!(worst, Some(Reach::Nobody));
    }

    /// Every row is watched, on an interval or on the event, and no
    /// interval is zero: the match is exhaustive, so this says what the
    /// answers standing now are.
    #[test]
    fn every_row_is_watched() {
        for item in Item::ALL {
            match item.watch() {
                Watch::Every(interval) => assert!(!interval.is_zero(), "{}", item.name()),
                Watch::OnEvent => assert_eq!(item, Item::StandardPorts),
            }
        }
    }

    /// The interval a watcher asks at is the row's own, and a row reported
    /// on the event has none to ask at.
    #[test]
    fn the_interval_is_the_rows_own() {
        for item in Item::ALL {
            match item.watch() {
                Watch::Every(interval) => assert_eq!(item.watch().interval(), Some(interval)),
                Watch::OnEvent => assert_eq!(item.watch().interval(), None),
            }
        }
        assert_eq!(Item::Trust.watch().interval(), Some(Duration::from_hours(1)));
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
