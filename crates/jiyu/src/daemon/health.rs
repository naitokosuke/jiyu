//! The checks the daemon repeats while it runs, and how it reports them to
//! the degradation table (requirements: 縮退と修復).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use jiyu_core::health::{Check, Item};
use jiyu_core::tld::Tld;
use tokio::sync::{mpsc, watch};

use jiyu_platform::hosts::HostsFile;
use jiyu_proxy::SharedRoutes;
use jiyu_proxy::routes::RouteHub;

use super::{notifier, state};

/// The interval a row is asked at, as the table itself says it
/// (`Item::watch`): the cadence is part of the row, not of whichever
/// watcher happens to implement it.
pub(super) fn every(item: Item) -> Duration {
    item.watch()
        .interval()
        .unwrap_or_else(|| panic!("{} is reported on the event, not asked", item.name()))
}

pub async fn check_trust(
    root: PathBuf,
    config: crate::config::Watched,
    choices: watch::Receiver<BTreeSet<Item>>,
    core: mpsc::Sender<state::Incoming>,
) {
    watch_trust(root, jiyu_platform::trust::is_trusted, config, choices, core).await;
}

type AskTrust = fn(&Path) -> Result<bool, jiyu_platform::trust::TrustError>;

async fn watch_trust(
    root: PathBuf,
    ask: AskTrust,
    config: crate::config::Watched,
    mut choices: watch::Receiver<BTreeSet<Item>>,
    core: mpsc::Sender<state::Incoming>,
) {
    let mut tick = tokio::time::interval(every(Item::Trust));
    loop {
        // `jiyu trust` and `jiyu untrust` record a choice once they are
        // done, so that `jiyu ls` follows them now rather than within the
        // hour.
        tokio::select! {
            _ = tick.tick() => {}
            changed = choices.changed() => {
                if changed.is_err() {
                    return;
                }
            }
        }
        let root = root.clone();
        let check = match tokio::task::spawn_blocking(move || ask(&root)).await {
            Ok(Ok(true)) => Check::Ok,
            Ok(Ok(false)) => failing("browsers do not trust jiyu's root CA and will warn"),
            Ok(Err(err)) => failing(&format!("checking trust failed: {err}")),
            Err(err) => failing(&format!("checking trust failed: {err}")),
        };
        let registers = config.borrow().trust;
        if !report_trust(&core, registers, check).await {
            return;
        }
    }
}

async fn report_trust(core: &mpsc::Sender<state::Incoming>, registers: bool, check: Check) -> bool {
    let check = match check {
        Check::Failing { cause } if !registers => Check::TurnedOff {
            cause: format!("{cause}, as `trust = false` in the config asks"),
        },
        check => check,
    };
    send(core, Item::Trust, check).await
}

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

/// `LaunchAgent` or adds the shell hook while the daemon runs, and the
/// table has to catch up without waiting for a restart.
pub async fn watch_setup(core: mpsc::Sender<state::Incoming>) {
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

/// A minute is also what makes the check survive the event it exists for.
/// `tokio::time::interval` counts in [`std::time::Instant`], which on
/// macOS does not advance while the machine sleeps, so a timer is blind to
/// exactly the hours 「OS をアップデートした」 spans — hourly like the
/// trust check, a check could sit unfired across a suspend, an update and
/// a wake. At this cadence the blindness costs at most one minute of
/// waking time; and an OS update reboots, which starts a new daemon,
/// whose first tick is immediate.
fn resolution_check_interval() -> Duration {
    every(Item::NameResolution)
}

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
pub async fn watch_name_resolution(
    dns_error: Option<String>,
    tld: Tld,
    routes: SharedRoutes,
    core: mpsc::Sender<state::Incoming>,
) {
    watch_resolution(dns_error, tld, routes, core, ask_the_machine).await;
}

/// What the watcher asks, as a function a test can replace: the machine
/// jiyu is developed on and the Linux the CI runs both answer for
/// themselves, and neither can be made to lose a name (#162).
type Ask = fn(Tld) -> bool;

fn ask_the_machine(tld: Tld) -> bool {
    crate::doctor::checks::resolves(tld.as_str())
}

async fn watch_resolution(
    dns_error: Option<String>,
    tld: Tld,
    routes: SharedRoutes,
    core: mpsc::Sender<state::Incoming>,
    ask: Ask,
) {
    let mut tick = tokio::time::interval(resolution_check_interval());
    // A machine that slept wakes to one tick rather than to every tick it
    // was asleep through: they would all ask the same question and get one
    // answer, and asking once is the whole of the cadence above.
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let Some(check) = resolution(dns_error.as_deref(), tld, &routes, ask).await else {
            return;
        };
        if !send(&core, Item::NameResolution, check).await {
            return;
        }
    }
}

async fn resolution(dns_error: Option<&str>, tld: Tld, routes: &RouteHub, ask: Ask) -> Option<Check> {
    if resolves(ask, tld).await? {
        return Some(Check::Ok);
    }
    tokio::time::sleep(RESOLUTION_CONFIRM_AFTER).await;
    if resolves(ask, tld).await? {
        return Some(Check::Ok);
    }
    // Only now, because reading them is only worth a syscall when there is
    // a failure to explain.
    let (ours, registered) = tokio::task::spawn_blocking(move || {
        (
            jiyu_platform::resolver::points_at(tld.as_str(), super::dns::PORT),
            HostsFile::system().registered().unwrap_or_default(),
        )
    })
    .await
    .ok()?;
    let routes = routes.load();
    let lacking = crate::hosts::lacking(&registered, routes.hosts());
    Some(resolution_check(
        tld,
        ours,
        jiyu_platform::resolver::is_supported(),
        dns_error,
        lacking.as_deref(),
    ))
}

/// One `getaddrinfo`, off the runtime's threads: it can wait on another
/// process, and on a machine that cannot resolve these names it waits out
/// a resolver's timeout.
async fn resolves(ask: Ask, tld: Tld) -> Option<bool> {
    tokio::task::spawn_blocking(move || ask(tld)).await.ok()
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
///
/// Lines of jiyu's in the hosts file answer before anything else: the user
/// asked for them, so they are how the names resolve here, and the row
/// works while every name jiyu has given out has one (ADR 0003).
fn resolution_check(
    tld: Tld,
    ours: bool,
    supported: bool,
    dns_error: Option<&str>,
    lacking: Option<&[String]>,
) -> Check {
    match lacking {
        Some([]) => return Check::Ok,
        Some(lacking) => return failing(&crate::hosts::lacking_cause(tld, lacking)),
        None => {}
    }
    let file = jiyu_platform::resolver::path(tld.as_str());
    let lost = format!(
        "*.{tld} does not resolve to loopback; {} reach no URL of jiyu's",
        crate::hosts::left_out(tld)
    );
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
    if !tld.browsers_resolve() {
        return failing(&format!(
            "{lost}; `jiyu hosts add` writes the names into /etc/hosts"
        ));
    }
    failing(&format!(
        "{lost}; Chrome, Firefox, and Edge resolve them on their own, and the rest need \
         systemd-resolved on this OS, or `jiyu hosts add` to write the names into /etc/hosts"
    ))
}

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
pub(super) async fn send(core: &mpsc::Sender<state::Incoming>, item: Item, check: Check) -> bool {
    core.send(state::Msg::Health { item, check }.into()).await.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::unnecessary_wraps, reason = "it stands in for the OS's answer")]
    fn untrusted(_: &Path) -> Result<bool, jiyu_platform::trust::TrustError> {
        Ok(false)
    }

    #[tokio::test(start_paused = true)]
    async fn a_choice_about_trust_is_checked_at_once_rather_than_within_the_hour() {
        let dir = tempfile::tempdir().unwrap();
        let config = crate::config::read_once(dir.path());
        let (chosen, choices) = watch::channel(BTreeSet::new());
        let (tx, mut rx) = mpsc::channel(4);
        let started = tokio::time::Instant::now();
        tokio::spawn(watch_trust(
            PathBuf::from("/data/ca/root.pem"),
            untrusted,
            config,
            choices,
            tx,
        ));
        assert!(rx.recv().await.is_some(), "the first check is at once");

        // What `jiyu trust` and `jiyu untrust` send once they are done.
        chosen.send_replace(BTreeSet::from([Item::Trust]));
        let Some(state::Incoming::Plain(state::Msg::Health { item, .. })) = rx.recv().await else {
            panic!("a check");
        };
        assert_eq!(item, Item::Trust);
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "checked after {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn the_setting_not_to_register_leaves_no_choice_behind() {
        let (tx, mut rx) = mpsc::channel(4);
        assert!(report_trust(&tx, false, failing("not trusted")).await);
        // A refusal sent to the core would be written to the choices file
        // and outlive the line in the config (ADR 0029).
        let Some(state::Incoming::Plain(state::Msg::Health { item, check })) = rx.recv().await else {
            panic!("the setting reaches the table as the check, not as a recorded refusal");
        };
        assert_eq!(item, Item::Trust);
        assert!(matches!(check, Check::TurnedOff { .. }), "{check:?}");
        assert!(rx.try_recv().is_err(), "nothing but the check");

        // Without the setting, the check goes as it is.
        assert!(report_trust(&tx, true, failing("not trusted")).await);
        let Some(state::Incoming::Plain(state::Msg::Health { check, .. })) = rx.recv().await else {
            panic!("the check");
        };
        assert_eq!(check, failing("not trusted"));
    }

    fn no_names() -> SharedRoutes {
        jiyu_proxy::routes::shared(jiyu_proxy::routes::Routes::default())
    }

    #[test]
    fn the_setup_checks_cover_starting_at_login_and_the_shell_hook() {
        let items: Vec<Item> = setup_checks().into_iter().map(|(item, _)| item).collect();
        assert!(items.contains(&Item::Autostart));
        if std::env::home_dir().is_some() {
            assert!(items.contains(&Item::ShellHook));
        }
    }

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
            Item::Network => Some("network::run"),
            Item::Interception => Some("intercept::run"),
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

    #[tokio::test(start_paused = true)]
    async fn a_machine_that_resolves_its_names_is_quiet_whatever_is_under_etc() {
        fn yes(_: Tld) -> bool {
            true
        }
        assert_eq!(
            resolution(None, Tld::LOCALHOST, &no_names(), yes).await,
            Some(Check::Ok)
        );
        assert_eq!(
            resolution(Some("Address already in use"), Tld::LOCALHOST, &no_names(), yes).await,
            Some(Check::Ok)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_name_that_fails_once_and_answers_again_never_reaches_the_table() {
        fn flicker(_: Tld) -> bool {
            static ASKED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            ASKED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) > 0
        }
        assert_eq!(
            resolution(None, Tld::LOCALHOST, &no_names(), flicker).await,
            Some(Check::Ok)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_name_that_keeps_failing_becomes_a_row() {
        fn no(_: Tld) -> bool {
            false
        }
        let Some(Check::Failing { cause }) = resolution(None, Tld::LOCALHOST, &no_names(), no).await else {
            panic!("a machine that resolves nothing is a failing row");
        };
        assert!(cause.contains("does not resolve to loopback"), "{cause}");
    }

    #[tokio::test(start_paused = true)]
    async fn the_watcher_reports_the_row_and_ends_with_the_core() {
        fn no(_: Tld) -> bool {
            false
        }
        let (tx, mut rx) = mpsc::channel(4);
        let watcher = tokio::spawn(watch_resolution(None, Tld::LOCALHOST, no_names(), tx, no));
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

    #[test]
    fn the_cause_names_what_would_make_the_names_resolve_again() {
        let file = jiyu_platform::resolver::path(Tld::LOCALHOST.as_str());
        let file = file.display().to_string();

        // macOS, no resolver file: the one thing that would help is the
        // file `jiyu doctor --fix` writes.
        let Check::Failing { cause } = resolution_check(Tld::LOCALHOST, false, true, None, None) else {
            panic!("a failing check");
        };
        assert!(cause.contains(&file), "{cause}");
        assert!(cause.contains("would send them"), "{cause}");

        let Check::Failing { cause } = resolution_check(Tld::LOCALHOST, true, true, None, None) else {
            panic!("a failing check");
        };
        assert!(cause.contains("is not answering"), "{cause}");

        // Linux, where there is no /etc/resolver to write and `--fix` has
        // nothing to offer, so the cause carries what would work instead.
        let Check::Failing { cause } = resolution_check(Tld::LOCALHOST, false, false, None, None) else {
            panic!("a failing check");
        };
        assert!(cause.contains("systemd-resolved"), "{cause}");
        assert!(!cause.contains(&file), "nothing to write here: {cause}");
    }

    #[test]
    fn under_another_tld_no_browser_is_said_to_resolve_the_names() {
        let tld: Tld = "test".parse().unwrap();
        let Check::Failing { cause } = resolution_check(tld, false, true, None, None) else {
            panic!("a failing check");
        };
        assert!(cause.starts_with("*.test does not resolve"), "{cause}");
        assert!(cause.contains("/etc/resolver/test"), "{cause}");
        assert!(cause.contains("browsers, curl, and SSR"), "{cause}");

        let Check::Failing { cause } = resolution_check(tld, false, false, None, None) else {
            panic!("a failing check");
        };
        assert!(!cause.contains("Chrome"), "{cause}");
        assert!(cause.contains("`jiyu hosts add`"), "{cause}");
    }

    #[test]
    fn the_dns_failing_to_take_its_port_is_the_same_row_and_names_it() {
        let Check::Failing { cause } =
            resolution_check(Tld::LOCALHOST, true, true, Some("Address already in use"), None)
        else {
            panic!("a failing check");
        };
        assert!(cause.contains(&super::super::dns::PORT.to_string()), "{cause}");
        assert!(cause.contains("Address already in use"), "{cause}");
    }

    #[test]
    fn jiyus_lines_in_the_hosts_file_answer_for_the_names_they_hold() {
        for (ours, supported) in [(false, true), (true, true), (false, false)] {
            assert_eq!(
                resolution_check(Tld::LOCALHOST, ours, supported, None, Some(&[])),
                Check::Ok
            );
            let lacking = ["new.shop.localhost".to_owned()];
            let Check::Failing { cause } =
                resolution_check(Tld::LOCALHOST, ours, supported, None, Some(&lacking))
            else {
                panic!("a name the hosts file lacks does not resolve");
            };
            assert!(cause.contains("new.shop.localhost"), "{cause}");
            assert!(cause.contains("`jiyu hosts add`"), "{cause}");
        }
    }
}
