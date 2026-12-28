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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Item {
    Trust,
    StandardPorts,
    Autostart,
    Notifications,
    ShellHook,
    NameResolution,
    /// Sharing the URLs on the local network (ADR 0012), while the setting
    /// asks for it.
    Network,
    /// The port the browser `jiyu browser` starts sends its HTTPS to
    /// (ADR 0039, ADR 0042).
    Interception,
}

impl Item {
    pub const ALL: [Item; 8] = [
        Item::Trust,
        Item::StandardPorts,
        Item::Autostart,
        Item::Notifications,
        Item::ShellHook,
        Item::NameResolution,
        Item::Network,
        Item::Interception,
    ];

    pub fn fix(self) -> &'static str {
        match self {
            Item::Trust => "jiyu trust",
            Item::StandardPorts
            | Item::Autostart
            | Item::Notifications
            | Item::ShellHook
            | Item::NameResolution => "jiyu doctor --fix",
            // Freeing the port means stopping another program, which
            // `--fix` does not do; `jiyu doctor` names that program.
            Item::Interception | Item::Network => "jiyu doctor",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Item::Trust => "trust",
            Item::StandardPorts => "standard ports",
            Item::Autostart => "start at login",
            Item::Notifications => "notifications",
            Item::ShellHook => "shell hook",
            Item::NameResolution => "name resolution",
            Item::Network => "local network",
            Item::Interception => "interception",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Item::Trust => "Trust",
            Item::StandardPorts => "Standard ports",
            Item::Autostart => "Daemon",
            Item::Notifications => "Notifications",
            Item::ShellHook => "SSR trust",
            Item::NameResolution => "Name resolution",
            Item::Network => "Local network",
            Item::Interception => "Interception",
        }
    }

    pub fn from_name(name: &str) -> Option<Item> {
        Item::ALL.into_iter().find(|item| item.name() == name)
    }

    pub fn reach_when_broken(self) -> Reach {
        match self {
            // The shared names are an addition: the URLs on this machine
            // reach what they reached before.
            Item::Trust
            | Item::Autostart
            | Item::Notifications
            | Item::ShellHook
            | Item::Network
            | Item::Interception => Reach::Everyone,
            Item::NameResolution => Reach::OwnResolverBrowsers,
            Item::StandardPorts => Reach::Nobody,
        }
    }

    pub fn watch(self) -> Watch {
        match self {
            Item::Trust => Watch::Every(Duration::from_hours(1)),
            Item::StandardPorts => Watch::OnEvent,
            // As often as the intercepted domains are read again (ADR
            // 0039), so that a freed port counts as soon as an approval.
            Item::Network | Item::Interception => Watch::Every(Duration::from_secs(3)),
            Item::Autostart | Item::Notifications | Item::ShellHook | Item::NameResolution => {
                Watch::Every(Duration::from_secs(60))
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Watch {
    Every(Duration),
    OnEvent,
}

impl Watch {
    pub fn interval(self) -> Option<Duration> {
        match self {
            Watch::Every(interval) => Some(interval),
            Watch::OnEvent => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Reach {
    Everyone,
    /// Only the browsers that resolve `*.localhost` for themselves —
    /// Chrome since 2015, Firefox since 84, and Edge. Safari has no such
    /// table and asks the OS, and so do curl, an SSR runtime, and
    /// whatever an agent makes its requests with (ADR 0003).
    OwnResolverBrowsers,
    /// Nothing at all: the URL jiyu promises carries no port number, and
    /// on the fallback ports nothing carries such a URL to the proxy
    /// (ADR 0006).
    Nobody,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Check {
    Ok,
    Failing {
        cause: String,
    },
    /// Not working because a setting asks for it: shown as the user's
    /// choice for as long as the setting says so, and recorded nowhere, so
    /// that the next check without it is an ordinary failure.
    TurnedOff {
        cause: String,
    },
}

/// The interception port held by another program (ADR 0042). It costs the
/// user something only while an approved project config declares a domain
/// to intercept; until one does, it is what the configs chose.
pub fn interception_held(cause: String, declared: bool) -> Check {
    if declared {
        Check::Failing { cause }
    } else {
        Check::TurnedOff { cause }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct History {
    pub was_ok: bool,
    pub notified: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub item: Item,
    pub ok: bool,
    pub cause: Option<String>,
    pub fix: Option<String>,
    pub declined: bool,
    pub lost: bool,
}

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
    turned_off: BTreeSet<Item>,
}

impl Health {
    pub fn new(history: BTreeMap<Item, History>, declined: BTreeSet<Item>) -> Self {
        Self {
            history,
            current: BTreeMap::new(),
            declined,
            turned_off: BTreeSet::new(),
        }
    }

    pub fn history(&self) -> &BTreeMap<Item, History> {
        &self.history
    }

    pub fn declined(&self) -> &BTreeSet<Item> {
        &self.declined
    }

    /// A part turned down is shown as their choice and no longer announced,
    /// so this must take effect while jiyu runs, not at the next start.
    pub fn set_declined(&mut self, items: &[Item], declined: bool) {
        for item in items {
            if declined {
                self.declined.insert(*item);
            } else {
                self.declined.remove(item);
            }
            let was_ok = self.history.get(item).is_some_and(|history| history.was_ok);
            if let Some(status) = self.current.get_mut(item) {
                status.redecline(was_ok, declined, self.turned_off.contains(item));
            }
        }
    }

    /// Records a check. Returns a notice when the item has just been found
    /// broken after working, and has not been announced yet.
    pub fn report(&mut self, item: Item, check: Check) -> Option<Notice> {
        let declined = self.declined.contains(&item);
        if matches!(check, Check::TurnedOff { .. }) {
            self.turned_off.insert(item);
        } else {
            self.turned_off.remove(&item);
        }
        let history = self.history.entry(item).or_default();
        let (status, notice) = Self::transition(item, history, declined, check);
        self.current.insert(item, status);
        notice
    }

    fn transition(
        item: Item,
        history: &mut History,
        declined: bool,
        check: Check,
    ) -> (Status, Option<Notice>) {
        match check {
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
            Check::TurnedOff { cause } => {
                // What the setting kept out never worked meanwhile, so
                // taking the setting away does not announce it as lost.
                *history = History::default();
                (
                    Status {
                        item,
                        ok: false,
                        cause: Some(cause),
                        fix: None,
                        declined: true,
                        lost: false,
                    },
                    None,
                )
            }
        }
    }

    pub fn is_ok(&self, item: Item) -> Option<bool> {
        self.current.get(&item).map(|s| s.ok)
    }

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

impl Status {
    fn redecline(&mut self, was_ok: bool, declined: bool, turned_off: bool) {
        let declined = declined || turned_off;
        self.declined = declined;
        self.lost = was_ok && !declined && !self.ok;
        self.fix = (!declined && !self.ok).then(|| self.item.fix().to_owned());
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
    fn turning_a_part_down_and_back_on_is_kept_as_the_users_choice() {
        let mut health = Health::new(BTreeMap::new(), BTreeSet::from([Item::Autostart]));
        assert_eq!(health.declined(), &BTreeSet::from([Item::Autostart]));
        health.set_declined(&[Item::Trust], true);
        assert_eq!(health.declined(), &BTreeSet::from([Item::Autostart, Item::Trust]));
        health.set_declined(&[Item::Autostart], false);
        assert_eq!(health.declined(), &BTreeSet::from([Item::Trust]));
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
    fn a_part_a_setting_turns_off_is_a_choice_only_while_the_setting_says_so() {
        let mut health = Health::default();
        health.report(Item::Trust, Check::Ok);
        let off = Check::TurnedOff {
            cause: "trust = false".into(),
        };
        assert_eq!(health.report(Item::Trust, off), None);
        assert!(health.problems().is_empty());
        let status = &health.statuses()[0];
        assert!(status.declined && !status.ok && status.fix.is_none());
        // Nothing of it is kept: the user's recorded choices are untouched.
        assert!(health.declined().is_empty());

        // The setting gone, an untrusted root is an ordinary failure with
        // its fix, and not a part that stopped working.
        assert_eq!(health.report(Item::Trust, failing("not trusted")), None);
        let problems = health.problems();
        assert_eq!(problems.len(), 1);
        assert!(!problems[0].lost);
        assert_eq!(problems[0].fix.as_deref(), Some("jiyu trust"));
    }

    #[test]
    fn taking_back_a_decline_leaves_a_turned_off_part_reading_as_turned_off() {
        let mut health = Health::default();
        let off = || Check::TurnedOff {
            cause: "nothing to intercept".into(),
        };
        health.report(Item::Interception, off());
        let turned_off = health.statuses();
        health.set_declined(&[Item::Interception], true);
        health.set_declined(&[Item::Interception], false);
        assert_eq!(health.statuses(), turned_off);

        health.report(Item::Interception, failing("the port is taken"));
        health.set_declined(&[Item::Interception], true);
        assert!(health.problems().is_empty());
        health.set_declined(&[Item::Interception], false);
        assert_eq!(health.problems().len(), 1);
    }

    #[test]
    fn only_an_item_fix_can_always_act_on_is_sent_to_fix() {
        assert_eq!(Item::Network.fix(), "jiyu doctor");
        assert_eq!(Item::Interception.fix(), "jiyu doctor");
        assert_eq!(Item::StandardPorts.fix(), "jiyu doctor --fix");
        assert_eq!(Item::Trust.fix(), "jiyu trust");
    }

    #[test]
    fn a_rows_name_leads_back_to_the_item_it_names() {
        for item in Item::ALL {
            assert_eq!(Item::from_name(item.name()), Some(item), "{}", item.name());
        }
        assert_eq!(Item::from_name("quantum entanglement"), None);
    }

    #[test]
    fn a_rows_name_stays_what_the_control_api_has_sent_since_v0_2_0() {
        let names = Item::ALL.map(Item::name);
        assert_eq!(
            names,
            [
                "trust",
                "standard ports",
                "start at login",
                "notifications",
                "shell hook",
                "name resolution",
                "local network",
                "interception",
            ]
        );
    }

    #[test]
    fn a_rows_title_is_what_jiyu_doctor_calls_the_part() {
        let titles = Item::ALL.map(Item::title);
        assert_eq!(
            titles,
            [
                "Trust",
                "Standard ports",
                "Daemon",
                "Notifications",
                "SSR trust",
                "Name resolution",
                "Local network",
                "Interception",
            ]
        );
    }

    #[test]
    fn only_the_ports_and_the_names_take_the_urls_away() {
        // 「一つの機能の縮退がほかの機能の稼働を妨げない」: the URL works,
        // and what is broken is felt elsewhere.
        for item in [
            Item::Trust,
            Item::Autostart,
            Item::Notifications,
            Item::ShellHook,
            Item::Network,
            Item::Interception,
        ] {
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

    #[test]
    fn every_row_is_watched() {
        for item in Item::ALL {
            match item.watch() {
                Watch::Every(interval) => assert!(!interval.is_zero(), "{}", item.name()),
                Watch::OnEvent => assert_eq!(item, Item::StandardPorts),
            }
        }
    }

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

#[cfg(kani)]
mod verification {
    use super::*;

    fn any_item() -> Item {
        let index: usize = kani::any();
        kani::assume(index < Item::ALL.len());
        Item::ALL[index]
    }

    fn any_check() -> Check {
        match kani::any::<u8>() % 3 {
            0 => Check::Ok,
            1 => Check::Failing { cause: String::new() },
            _ => Check::TurnedOff { cause: String::new() },
        }
    }

    fn any_history() -> History {
        History {
            was_ok: kani::any(),
            notified: kani::any(),
        }
    }

    #[kani::proof]
    #[kani::unwind(20)]
    fn report_moves_only_along_the_designed_transitions() {
        let item = any_item();
        let before = any_history();
        let declined: bool = kani::any();
        let check = any_check();

        let mut after = before;
        let (status, notice) = Health::transition(item, &mut after, declined, check.clone());

        assert_eq!(status.item, item);
        match check {
            Check::Ok => {
                assert_eq!(
                    after,
                    History {
                        was_ok: true,
                        notified: false
                    }
                );
                assert!(status.ok && status.fix.is_none() && !status.lost);
                assert_eq!(status.declined, declined);
                assert!(notice.is_none());
            }
            Check::Failing { .. } => {
                let lost = before.was_ok && !declined;
                assert_eq!(notice.is_some(), lost && !before.notified);
                assert_eq!(after.was_ok, before.was_ok);
                assert_eq!(after.notified, before.notified || notice.is_some());
                assert!(!status.ok);
                assert_eq!(status.lost, lost);
                assert_eq!(status.declined, declined);
                assert_eq!(status.fix.is_none(), declined);
            }
            Check::TurnedOff { .. } => {
                assert_eq!(after, History::default());
                assert!(!status.ok && status.declined && !status.lost && status.fix.is_none());
                assert!(notice.is_none());
            }
        }
    }

    #[kani::proof]
    #[kani::unwind(20)]
    fn a_loss_is_announced_at_most_once() {
        let item = any_item();
        let mut history = any_history();
        let declined: bool = kani::any();

        let (_, first) = Health::transition(item, &mut history, declined, any_check());
        let (_, second) = Health::transition(
            item,
            &mut history,
            declined,
            Check::Failing { cause: String::new() },
        );

        assert!(!(first.is_some() && second.is_some()));
    }

    #[kani::proof]
    #[kani::unwind(20)]
    fn declining_says_now_what_the_next_check_would_say() {
        let item = any_item();
        let mut history = any_history();
        let check = any_check();
        let turned_off = matches!(check, Check::TurnedOff { .. });
        let (mut now, _) = Health::transition(item, &mut history, kani::any(), check.clone());
        let declined: bool = kani::any();

        now.redecline(history.was_ok, declined, turned_off);
        let (then, _) = Health::transition(item, &mut history.clone(), declined, check);

        assert_eq!(now.declined, then.declined);
        assert_eq!(now.ok, then.ok);
        assert_eq!(now.lost, then.lost);
        assert_eq!(now.fix, then.fix);
    }
}
