//! What one round of detection costs, and what the table costs, at the
//! sizes the requirements name: 50 dev servers running and 500 URLs kept.
//!
//! The bounds are loose; they are here to catch a change that makes a
//! round an order of magnitude slower, not to measure the machine. Run
//! with `--nocapture` to see the timings.
#![allow(clippy::print_stdout, reason = "the timings are the point")]

use std::net::TcpListener;
use std::time::{Duration, Instant};

use jiyu_core::name::Origin;
use jiyu_core::registry::Registry;
use jiyu_core::server::{Placement, ServerId, Upstream};
use jiyu_core::table::{DEFAULT_LIMIT, Table};
use jiyu_detect::candidate;
use jiyu_platform::listen::{self, Processes};

/// A detector with no mark from `jiyu run` to find: a directory that does
/// not exist stands for a machine where nothing was started that way.
fn no_marks() -> jiyu::runmark::Marks {
    jiyu::runmark::Marks::in_dir(std::path::PathBuf::from("/nonexistent/jiyu-run-marks"))
}

/// A detector with nothing tied to a directory by hand.
fn no_ties() -> tokio::sync::watch::Receiver<std::sync::Arc<jiyu::registered::Ports>> {
    let (tx, rx) = tokio::sync::watch::channel(std::sync::Arc::new(jiyu::registered::Ports::default()));
    Box::leak(Box::new(tx));
    rx
}

/// Dev servers running at once (requirements: 規模).
const SERVERS: usize = 50;

/// URLs kept, running and stopped (requirements: 規模).
const URLS: usize = 500;

#[test]
fn a_round_of_detection_with_fifty_listeners_is_quick() {
    let listeners: Vec<TcpListener> = (0..SERVERS)
        .map(|_| TcpListener::bind("127.0.0.1:0").expect("a free port"))
        .collect();
    // Not this process: its own listeners are the ones being counted.
    let own_pid = 0;
    let own_uid = jiyu_platform::current_uid();
    let mut processes = Processes::new();

    // The first round reads every process; later rounds are what the daemon
    // does every second.
    let (first, _) = round(&mut processes, own_pid, own_uid);
    let mut slowest = Duration::ZERO;
    let mut total = Duration::ZERO;
    let rounds = 5;
    for _ in 0..rounds {
        let (elapsed, candidates) = round(&mut processes, own_pid, own_uid);
        assert!(
            candidates >= SERVERS,
            "the listeners of this test are candidates: {candidates}"
        );
        slowest = slowest.max(elapsed);
        total += elapsed;
    }
    let average = total / rounds;
    println!("detection: first {first:?}, average {average:?}, slowest {slowest:?}");

    // A round runs once a second (ADR 0007); a tenth of that leaves the
    // machine to the dev servers.
    assert!(slowest < Duration::from_millis(100), "slowest round: {slowest:?}");
    drop(listeners);
}

/// One round: list the listeners, read their processes, and sort them.
fn round(processes: &mut Processes, own_pid: u32, own_uid: u32) -> (Duration, usize) {
    let started = Instant::now();
    let sockets = listen::listening_tcp().expect("listing listeners");
    let mut pids: Vec<u32> = sockets.iter().map(|s| s.pid).collect();
    pids.sort_unstable();
    pids.dedup();
    let infos = processes.inspect(&pids).into_iter().collect();
    let (candidates, _excluded) = candidate::sort(&sockets, &infos, own_pid, own_uid);
    (started.elapsed(), candidates.len())
}

#[test]
fn keeping_five_hundred_urls_stays_quick() {
    let mut registry = Registry::new(Table::new(DEFAULT_LIMIT));
    let started = Instant::now();
    for i in 0..URLS {
        let id = ServerId {
            pid: u32::try_from(i).expect("fits") + 1000,
            port: 3000,
        };
        registry.up(id, placement(i), upstream(), "node".to_owned(), i as u64);
    }
    let filled = started.elapsed();

    // What every detection round does for a server that is already known.
    let again = Instant::now();
    for i in 0..URLS {
        let id = ServerId {
            pid: u32::try_from(i).expect("fits") + 1000,
            port: 3000,
        };
        registry.up(id, placement(i), upstream(), "node".to_owned(), i as u64);
    }
    let repeat = again.elapsed();
    println!("table: {URLS} first assignments {filled:?}, the same again {repeat:?}");

    assert_eq!(registry.table().records().len(), URLS);
    assert!(filled < Duration::from_secs(1), "first assignments: {filled:?}");
    assert!(repeat < Duration::from_millis(100), "the same again: {repeat:?}");
}

fn placement(i: usize) -> Placement {
    let root = std::path::PathBuf::from(format!("/src/shop-{i}"));
    Placement {
        worktree: Some(root.clone()),
        branch: Some(format!("branch-{i}")),
        dir: root,
        origin: Origin::Git {
            repo: "shop".to_owned(),
            branch: Some(format!("branch-{i}")),
            worktree_dir: format!("shop-{i}"),
            subdir: None,
        },
    }
}

fn upstream() -> Upstream {
    Upstream {
        addr: "127.0.0.1:3000".parse().expect("an address"),
        scheme: jiyu_core::server::Scheme::Http,
    }
}

/// Where a round spends its time, to aim any work at the right part.
#[test]
fn where_a_round_spends_its_time() {
    let _listeners: Vec<TcpListener> = (0..SERVERS)
        .map(|_| TcpListener::bind("127.0.0.1:0").expect("a free port"))
        .collect();
    let own_uid = jiyu_platform::current_uid();
    let mut processes = Processes::new();
    // Warm up: the first round reads every process.
    let _ = round(&mut processes, 0, own_uid);

    let rounds = 5;
    let (mut listing, mut inspecting, mut sorting) = (Duration::ZERO, Duration::ZERO, Duration::ZERO);
    for _ in 0..rounds {
        let started = Instant::now();
        let sockets = listen::listening_tcp().expect("listing listeners");
        listing += started.elapsed();

        let mut pids: Vec<u32> = sockets.iter().map(|s| s.pid).collect();
        pids.sort_unstable();
        pids.dedup();
        let started = Instant::now();
        let infos: std::collections::BTreeMap<_, _> = processes.inspect(&pids).into_iter().collect();
        inspecting += started.elapsed();

        let started = Instant::now();
        let _ = candidate::sort(&sockets, &infos, 0, own_uid);
        sorting += started.elapsed();
    }
    println!(
        "listing {:?}, inspecting {:?}, sorting {:?} per round",
        listing / rounds,
        inspecting / rounds,
        sorting / rounds
    );
}

/// What the cheap summary saves: how much it costs, how often it changes on
/// a machine at rest, and what a full listing costs beside it.
///
/// Ignored by default: it takes 20 seconds. Run it with
/// `cargo test -p jiyu --test scale -- --ignored --nocapture`.
#[test]
#[ignore = "takes 20 seconds"]
fn the_summary_is_cheaper_than_listing_and_mostly_unchanged() {
    let mut watched: Vec<u32> = listen::listening_tcp()
        .expect("listing listeners")
        .iter()
        .map(|s| s.pid)
        .collect();
    watched.sort_unstable();
    watched.dedup();
    let Some(mut last) = listen::activity_summary(&watched) else {
        println!("no summary on this platform; every round lists in full");
        return;
    };

    let rounds = 20;
    let mut changes = 0;
    let mut cost = Duration::ZERO;
    for _ in 0..rounds {
        std::thread::sleep(Duration::from_secs(1));
        let started = Instant::now();
        let now = listen::activity_summary(&watched).expect("a summary");
        cost += started.elapsed();
        if now != last {
            changes += 1;
            last = now;
        }
    }

    let started = Instant::now();
    let listeners = listen::listening_tcp().expect("listing listeners").len();
    let listing = started.elapsed();
    println!(
        "summary of {} processes: {:?} per round, changed {changes} of {rounds} rounds; \
         listing {listeners} listeners takes {listing:?}",
        watched.len(),
        cost / rounds,
    );
    assert!(
        cost / rounds < listing,
        "the summary is only worth taking while it is cheaper than listing"
    );
}

/// What the daemon's detection costs while nothing changes, which is what
/// the resource targets are about (requirements: 常駐時の資源).
///
/// Ignored by default: it takes most of a minute, because it waits out the
/// daemon's first scans before it starts measuring. `cargo xtask ci` runs
/// it with the rest of the ignored tests; by hand it is
/// `cargo test -p jiyu --test scale -- --ignored --nocapture`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "takes most of a minute"]
async fn idle_detection_stays_under_the_processor_target() {
    // The cheap path is what keeps the daemon under the target, and it
    // needs both halves: the process list, to know which processes may
    // still be about to listen, and the summary, to ask what they listen
    // on. Where either is missing the daemon lists in full every scan, and
    // measuring that here would only report the listing's cost.
    if listen::processes_of_this_user().is_none() || listen::activity_summary(&[]).is_none() {
        println!("no cheap path on this platform; every scan lists in full");
        return;
    }
    let _listeners: Vec<TcpListener> = (0..SERVERS)
        .map(|_| TcpListener::bind("127.0.0.1:0").expect("a free port"))
        .collect();
    let tmp = tempfile::tempdir().expect("a temporary directory");
    let handles = jiyu::daemon::state::spawn(
        Registry::new(Table::new(DEFAULT_LIMIT)),
        jiyu_core::health::Health::default(),
    );
    let config = std::sync::Arc::new(jiyu::config::Live::new(tmp.path().join("config")));
    tokio::spawn(jiyu::daemon::detector::run(
        handles.tx.clone(),
        config,
        no_ties(),
        no_marks(),
    ));

    // Idle is what the requirement names: no proxy requests and no dev
    // server coming or going. A daemon that has just started is not there
    // yet — every process it finds on its first scan may be a dev server
    // still building, so it watches them all for a while (#89) — and what
    // it costs while doing that is a different number from the one the
    // target is about. So the measurement begins once that window has
    // closed and what is left is the daemon at rest.
    tokio::time::sleep(jiyu::daemon::detector::FIRST_SCAN_YOUNG_WINDOW).await;
    let before = jiyu_platform::usage::of_this_process();
    let watched = Duration::from_secs(20);
    tokio::time::sleep(watched).await;
    let after = jiyu_platform::usage::of_this_process();

    let cpu = after.cpu.saturating_sub(before.cpu);
    let share = cpu.as_secs_f64() / watched.as_secs_f64() * 100.0;
    println!(
        "idle detection: {cpu:?} of processor time in {watched:?} ({share:.2}% of one core), \
         peak memory {} MB",
        after.peak_memory / 1024 / 1024
    );
    assert!(share < 0.5, "processor share: {share:.2}%");
}
