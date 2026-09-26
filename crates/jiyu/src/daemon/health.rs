//! The checks the daemon repeats while it runs, and how it reports them to
//! the degradation table (requirements: 縮退と修復).

use std::path::PathBuf;
use std::time::Duration;

use jiyu_core::health::{Check, Item};
use tokio::sync::mpsc;

use super::{notifier, state};

/// The interval a row is asked at, as the table itself says it
/// (`Item::watch`): the cadence is part of the row, not of whichever
/// watcher happens to implement it.
fn every(item: Item) -> Duration {
    item.watch()
        .interval()
        .unwrap_or_else(|| panic!("{} is reported on the event, not asked", item.name()))
}

/// Checks whether the OS trusts the root and reports it to the degradation
/// table. The daemon never registers it: that needs an authorization, which
/// may only follow a user's command (ADR 0005).
///
/// The check repeats, so trust lost to an OS update is noticed while the
/// daemon runs (docs/design/README.md).
pub async fn check_trust(root: PathBuf, core: mpsc::Sender<state::Incoming>) {
    let mut tick = tokio::time::interval(every(Item::Trust));
    loop {
        tick.tick().await;
        let root = root.clone();
        let check = match tokio::task::spawn_blocking(move || jiyu_platform::trust::is_trusted(&root)).await {
            Ok(Ok(true)) => Check::Ok,
            Ok(Ok(false)) => failing("browsers do not trust jiyu's root CA and will warn"),
            Ok(Err(err)) => failing(&format!("checking trust failed: {err}")),
            Err(err) => failing(&format!("checking trust failed: {err}")),
        };
        if !send(&core, Item::Trust, check).await {
            return;
        }
    }
}

/// Checks whether the user lets jiyu notify, repeating so that a change in
/// System Settings is noticed.
pub async fn check_notifications(core: mpsc::Sender<state::Incoming>) {
    let mut tick = tokio::time::interval(every(Item::Notifications));
    loop {
        tick.tick().await;
        let check = match tokio::task::spawn_blocking(jiyu_platform::notify::permission).await {
            Ok(permission) => notifier::check(permission),
            Err(err) => failing(&format!("checking the notification permission failed: {err}")),
        };
        if !send(&core, Item::Notifications, check).await {
            return;
        }
    }
}

/// Watches the parts of the setup that live outside the daemon: whether it
/// is registered to start at login, and whether the shells in use source
/// the hook that gives SSR jiyu's CA. `jiyu doctor --fix` installs the
/// `LaunchAgent` or adds the shell hook while the daemon runs, and the
/// table has to catch up without waiting for a restart.
///
/// Both were reported once at startup or not at all, so `jiyu ls` could
/// say a part was broken that had been fixed minutes earlier, and the
/// shell hook never appeared in the table at all.
pub async fn watch_setup(core: mpsc::Sender<state::Incoming>) {
    // One cadence for the two rows this reports, so it is the shorter.
    let interval = every(Item::Autostart).min(every(Item::ShellHook));
    let mut tick = tokio::time::interval(interval);
    loop {
        tick.tick().await;
        let Ok(checks) = tokio::task::spawn_blocking(setup_checks).await else {
            return;
        };
        for (item, check) in checks {
            if !send(&core, item, check).await {
                return;
            }
        }
    }
}

/// What the OS says about the two parts above, right now.
fn setup_checks() -> Vec<(Item, Check)> {
    let mut checks = vec![(
        Item::Autostart,
        if jiyu_platform::service::is_loaded() {
            Check::Ok
        } else {
            failing("jiyu is not registered to start at login")
        },
    )];
    if let Some(home) = std::env::home_dir() {
        let shells = crate::ssr::shells_in_use(&home);
        let missing: Vec<&'static str> = shells
            .iter()
            .filter(|shell| !crate::ssr::is_installed(&home, **shell))
            .map(|shell| shell.name())
            .collect();
        let check = if shells.is_empty() || missing.is_empty() {
            Check::Ok
        } else {
            failing(&format!(
                "{} does not source jiyu's hook, so SSR there does not trust jiyu's CA",
                missing.join(", ")
            ))
        };
        checks.push((Item::ShellHook, check));
    }
    checks
}

/// How often the names jiyu hands out are asked to resolve.
///
/// One `getaddrinfo` for a name under the TLD costs this Mac about 0.7 ms
/// of waiting and 0.1 ms of processor time — nearly all of the waiting is
/// the mach round trip to `mDNSResponder`, which does the work. A minute
/// apart, jiyu's own share of that is 0.0002% of a core, against the 0.5%
/// the requirement allows a resident daemon (常駐時の資源,
/// `crates/jiyu/tests/scale.rs`), and it is the other process's share that
/// keeps the cadence here rather than at the detector's one second: there
/// is no reason to keep `mDNSResponder` awake for an answer that changes
/// at most a few times in a machine's life.
///
/// A minute is also what makes the check survive the event it exists for.
/// `tokio::time::interval` counts in [`std::time::Instant`], which on
/// macOS does not advance while the machine sleeps, so a timer is blind to
/// exactly the hours 「OS をアップデートした」 spans — hourly like the
/// trust check, a check could sit unfired across a suspend, an update and
/// a wake. At this cadence the blindness costs at most one minute of
/// waking time; and an OS update reboots, which starts a new daemon,
/// whose first tick is immediate.
///
/// The number itself is the row's (`Item::NameResolution.watch()`); this
/// is why it is what it is.
fn resolution_check_interval() -> Duration {
    every(Item::NameResolution)
}

/// How long a name that failed to resolve is left before it is asked
/// again, and the failure believed.
///
/// The table is read by a desktop notification that must arrive once
/// (requirements: OS をアップデートした), and [`Health`] announces every
/// fall from working — so a check that flickers would announce every
/// flicker. The flicker to expect is real: `mDNSResponder` is restarted by
/// VPN clients and by network changes, and for the moment it is down
/// `getaddrinfo` answers for no name at all. Three seconds is past that
/// and short enough that a machine which has truly lost its names still
/// hears about it within the tick.
///
/// [`Health`]: jiyu_core::health::Health
const RESOLUTION_CONFIRM_AFTER: Duration = Duration::from_secs(3);

/// Watches whether the names jiyu hands out still resolve, which is the
/// one row of the degradation table nothing used to report (#171).
///
/// It asks the question rather than reading the machinery behind it: the
/// resolver file is absent on every Mac that turns `*.localhost` into
/// loopback by itself, so watching that file would see nothing on the
/// machines where there is nothing to see, and would call a removed file a
/// failure on a machine whose names never stopped working (ADR 0003).
///
/// `dns_error` is why jiyu's own DNS is not answering, from
/// [`dns::start`](super::dns::start). It is not a row of its own: a socket
/// nobody asks for costs the user nothing, and where it does cost them
/// something it costs them exactly this — the names stop resolving — so it
/// is carried here as the cause rather than as a second row saying the
/// same failure in jiyu's words instead of theirs.
pub async fn watch_name_resolution(dns_error: Option<String>, core: mpsc::Sender<state::Incoming>) {
    watch_resolution(dns_error, core, ask_the_machine).await;
}

/// What the watcher asks, as a function a test can replace: the machine
/// jiyu is developed on and the Linux the CI runs both answer for
/// themselves, and neither can be made to lose a name (#162).
type Ask = fn() -> bool;

fn ask_the_machine() -> bool {
    crate::doctor::checks::resolves(state::TLD)
}

async fn watch_resolution(dns_error: Option<String>, core: mpsc::Sender<state::Incoming>, ask: Ask) {
    let mut tick = tokio::time::interval(resolution_check_interval());
    // A machine that slept wakes to one tick rather than to every tick it
    // was asleep through: they would all ask the same question and get one
    // answer, and asking once is the whole of the cadence above.
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let Some(check) = resolution(dns_error.as_deref(), ask).await else {
            return;
        };
        if !send(&core, Item::NameResolution, check).await {
            return;
        }
    }
}

/// What the table should say now. `None` once the runtime is going down.
async fn resolution(dns_error: Option<&str>, ask: Ask) -> Option<Check> {
    if resolves(ask).await? {
        return Some(Check::Ok);
    }
    // Asked again before the table is moved: see [`RESOLUTION_CONFIRM_AFTER`].
    tokio::time::sleep(RESOLUTION_CONFIRM_AFTER).await;
    if resolves(ask).await? {
        return Some(Check::Ok);
    }
    // Only now, because reading it is only worth a syscall when there is a
    // failure to explain.
    let ours =
        tokio::task::spawn_blocking(|| jiyu_platform::resolver::points_at(state::TLD, super::dns::PORT))
            .await
            .ok()?;
    Some(resolution_check(
        ours,
        jiyu_platform::resolver::is_supported(),
        dns_error,
    ))
}

/// One `getaddrinfo`, off the runtime's threads: it can wait on another
/// process, and on a machine that cannot resolve these names it waits out
/// a resolver's timeout.
async fn resolves(ask: Ask) -> Option<bool> {
    tokio::task::spawn_blocking(ask).await.ok()
}

/// The cause for names that do not resolve, given what jiyu knows about
/// why.
///
/// Split from the asking because the machine jiyu is developed on resolves
/// these names natively and has nothing to take away, so the failing half
/// — the half this whole row exists for — would otherwise be reachable by
/// no test; and because a test that asked the real machine would answer
/// differently on the CI's Linux, which is how #162 broke there.
///
/// `jiyu doctor` says the same thing in its own words. It differs in one
/// place on purpose: doctor, which may be run with no daemon at all,
/// concludes from a resolver file with nothing behind it that the daemon
/// has to be started again, while the daemon is the daemon and knows what
/// happened to its socket.
fn resolution_check(ours: bool, supported: bool, dns_error: Option<&str>) -> Check {
    let tld = state::TLD;
    let file = jiyu_platform::resolver::path(tld);
    let lost = format!("*.{tld} does not resolve to loopback; Safari, curl, and SSR reach no URL of jiyu's");
    if let Some(err) = dns_error {
        return failing(&format!(
            "{lost}; {} sends those names to jiyu's DNS, which could not take port {} ({err})",
            file.display(),
            super::dns::PORT,
        ));
    }
    if ours {
        return failing(&format!(
            "{lost}; {} sends those names to jiyu's DNS, which is not answering",
            file.display()
        ));
    }
    if supported {
        return failing(&format!(
            "{lost}; {} would send them to jiyu's own DNS",
            file.display()
        ));
    }
    // No `/etc/resolver` to write, so there is nothing `--fix` can do here
    // and the cause says what would work instead (ADR 0003).
    failing(&format!(
        "{lost}; Chrome, Firefox, and Edge resolve them on their own, and the rest need \
         systemd-resolved or the names in /etc/hosts on this OS"
    ))
}

/// Reports one check, ignoring a core that has stopped.
pub async fn report(core: &mpsc::Sender<state::Incoming>, item: Item, check: Check) {
    send(core, item, check).await;
}

pub fn failing(cause: &str) -> Check {
    Check::Failing {
        cause: cause.to_owned(),
    }
}

/// Sends one check to the core. False once the core has stopped, which ends
/// the loops above.
async fn send(core: &mpsc::Sender<state::Incoming>, item: Item, check: Check) -> bool {
    core.send(state::Msg::Health { item, check }.into()).await.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shell hook was checked by `jiyu doctor` and never reported to
    /// the core, so `jiyu ls` could not show it however broken it was.
    #[test]
    fn the_setup_checks_cover_starting_at_login_and_the_shell_hook() {
        let items: Vec<Item> = setup_checks().into_iter().map(|(item, _)| item).collect();
        assert!(items.contains(&Item::Autostart));
        if std::env::home_dir().is_some() {
            assert!(items.contains(&Item::ShellHook));
        }
    }

    /// Which part of the daemon reports each row of the degradation table,
    /// and `None` for a row nothing reports.
    ///
    /// The match is exhaustive, so a variant added to [`Item`] stops this
    /// file compiling until whoever added it says where its check lives.
    /// `None` is there to be written rather than arrived at by forgetting:
    /// that is what happened to name resolution, which had a display name
    /// and a fix and no check at all, and so could never be a row (#171).
    #[allow(
        clippy::unnecessary_wraps,
        reason = "the empty answer is the one this exists to make someone write"
    )]
    fn reported_by(item: Item) -> Option<&'static str> {
        match item {
            Item::Trust => Some("health::check_trust"),
            Item::StandardPorts => Some("daemon::serve_http"),
            Item::Autostart => Some("daemon::run, then health::watch_setup"),
            Item::Notifications => Some("daemon::start_notifications, then health::check_notifications"),
            Item::ShellHook => Some("health::watch_setup"),
            Item::NameResolution => Some("health::watch_name_resolution"),
        }
    }

    #[test]
    fn every_row_of_the_table_is_reported_by_some_part_of_the_daemon() {
        for item in Item::ALL {
            let part = reported_by(item).unwrap_or_else(|| {
                panic!(
                    "{} can degrade and nothing in the daemon ever reports it, so `jiyu ls` \
                     cannot put it at its head however broken it is, and no notice can carry \
                     it (#171)",
                    item.name(),
                )
            });
            assert!(!part.is_empty());
        }
    }

    /// `*.localhost` resolving to loopback with no resolver file anywhere
    /// is the ordinary case on macOS 26 and later (ADR 0003), and the row
    /// says nothing about it: what is watched is whether the names
    /// resolve, not whether the file that makes them resolve elsewhere is
    /// present.
    #[tokio::test(start_paused = true)]
    async fn a_machine_that_resolves_its_names_is_quiet_whatever_is_under_etc() {
        fn yes() -> bool {
            true
        }
        assert_eq!(resolution(None, yes).await, Some(Check::Ok));
        // Including one whose DNS never got its port: nobody was asking it.
        assert_eq!(
            resolution(Some("Address already in use"), yes).await,
            Some(Check::Ok)
        );
    }

    /// `mDNSResponder` is restarted by VPN clients and by network changes,
    /// and while it is down every name fails. That must not become a fall
    /// from working, because every fall is announced and the requirement
    /// says once (OS をアップデートした).
    #[tokio::test(start_paused = true)]
    async fn a_name_that_fails_once_and_answers_again_never_reaches_the_table() {
        fn flicker() -> bool {
            static ASKED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            ASKED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) > 0
        }
        assert_eq!(resolution(None, flicker).await, Some(Check::Ok));
    }

    /// A machine that has really lost its names says so, whatever is or is
    /// not under `/etc/resolver` here.
    #[tokio::test(start_paused = true)]
    async fn a_name_that_keeps_failing_becomes_a_row() {
        fn no() -> bool {
            false
        }
        let Some(Check::Failing { cause }) = resolution(None, no).await else {
            panic!("a machine that resolves nothing is a failing row");
        };
        assert!(cause.contains("does not resolve to loopback"), "{cause}");
    }

    /// The daemon reports the row itself, and stops when the core does.
    #[tokio::test(start_paused = true)]
    async fn the_watcher_reports_the_row_and_ends_with_the_core() {
        fn no() -> bool {
            false
        }
        let (tx, mut rx) = mpsc::channel(4);
        let watcher = tokio::spawn(watch_resolution(None, tx, no));
        let Some(state::Incoming::Plain(state::Msg::Health { item, check })) = rx.recv().await else {
            panic!("the first tick reports, so that a daemon started after the break says so");
        };
        assert_eq!(item, Item::NameResolution);
        assert!(matches!(check, Check::Failing { .. }));
        drop(rx);
        watcher
            .await
            .expect("the watcher ends rather than spinning on a closed core");
    }

    /// What the user is told, on each of the machines the ADR names. The
    /// states are given rather than asked of the machine: this one
    /// resolves its names natively and the CI's Linux answers differently
    /// again, which is how #162 broke there.
    #[test]
    fn the_cause_names_what_would_make_the_names_resolve_again() {
        let file = jiyu_platform::resolver::path(state::TLD);
        let file = file.display().to_string();

        // macOS, no resolver file: the one thing that would help is the
        // file `jiyu doctor --fix` writes.
        let Check::Failing { cause } = resolution_check(false, true, None) else {
            panic!("a failing check");
        };
        assert!(cause.contains(&file), "{cause}");
        assert!(cause.contains("would send them"), "{cause}");

        // The file is there and jiyu's DNS is silent.
        let Check::Failing { cause } = resolution_check(true, true, None) else {
            panic!("a failing check");
        };
        assert!(cause.contains("is not answering"), "{cause}");

        // Linux, where there is no /etc/resolver to write and `--fix` has
        // nothing to offer, so the cause carries what would work instead.
        let Check::Failing { cause } = resolution_check(false, false, None) else {
            panic!("a failing check");
        };
        assert!(cause.contains("systemd-resolved"), "{cause}");
        assert!(!cause.contains(&file), "nothing to write here: {cause}");
    }

    /// jiyu's DNS failing to take 8453 is this row and not one of its own:
    /// the user meets it as names that do not resolve, and a row for the
    /// socket would be a row that says nothing on the machines where the
    /// socket is never bound. The port is in the cause, because it is the
    /// one thing `jiyu doctor --fix` cannot write its way out of.
    #[test]
    fn the_dns_failing_to_take_its_port_is_the_same_row_and_names_it() {
        let Check::Failing { cause } = resolution_check(true, true, Some("Address already in use")) else {
            panic!("a failing check");
        };
        assert!(cause.contains(&super::super::dns::PORT.to_string()), "{cause}");
        assert!(cause.contains("Address already in use"), "{cause}");
    }
}
