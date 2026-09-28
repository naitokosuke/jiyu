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
use jiyu_core::table::{Process, Table};
use jiyu_detect::candidate;
use jiyu_platform::listen::{self, Processes};

fn no_marks() -> jiyu::runmark::Marks {
    jiyu::runmark::Marks::in_dir(std::path::PathBuf::from("/nonexistent/jiyu-run-marks"))
}

fn no_ties() -> tokio::sync::watch::Receiver<std::sync::Arc<jiyu::registered::Ports>> {
    let (tx, rx) = tokio::sync::watch::channel(std::sync::Arc::new(jiyu::registered::Ports::default()));
    Box::leak(Box::new(tx));
    rx
}

const SERVERS: usize = 50;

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
    let mut registry = Registry::new(Table::new());
    let started = Instant::now();
    fill(&mut registry);
    let filled = started.elapsed();

    // What every detection round does for a server that is already known.
    let again = Instant::now();
    fill(&mut registry);
    let repeat = again.elapsed();
    println!("table: {URLS} first assignments {filled:?}, the same again {repeat:?}");

    assert_eq!(registry.table().records().len(), URLS);
    assert!(filled < Duration::from_secs(1), "first assignments: {filled:?}");
    assert!(repeat < Duration::from_millis(100), "the same again: {repeat:?}");
}

fn fill(registry: &mut Registry) {
    report(registry, std::path::Path::new("/src"), 1000, 0);
}

fn report(registry: &mut Registry, root: &std::path::Path, pids_from: u32, since: u64) {
    for i in 0..URLS {
        let id = ServerId {
            pid: u32::try_from(i).expect("fits") + pids_from,
            port: 3000,
        };
        registry
            .up(
                id,
                jiyu_core::registry::Behind {
                    process: Some(Process {
                        pid: id.pid,
                        started_at: u64::from(id.pid),
                    }),
                    run: None,
                },
                placement(root, i),
                upstream(),
                "node".to_owned(),
                since + i as u64,
            )
            .expect("room");
    }
}

#[test]
fn a_root_that_moved_keeps_five_hundred_urls_and_stays_quick() {
    let tmp = tempfile::tempdir().expect("a temporary directory");
    let src = tmp.path().join("src");
    let work = tmp.path().join("work");
    for i in 0..URLS {
        std::fs::create_dir_all(src.join(format!("shop-{i}"))).expect("a worktree");
    }

    let mut before = Registry::new(Table::new());
    report(&mut before, &src, 1000, 0);

    // The daemon after the move: nothing is running, and the rows it loaded
    // all name places the rename took away.
    let mut registry = Registry::asking(
        Table::from_records(before.table().records()),
        jiyu_detect::git::presence,
    );
    std::fs::rename(&src, &work).expect("the root moves");

    let started = Instant::now();
    report(&mut registry, &work, 20_000, URLS as u64);
    let moved = started.elapsed();
    println!("table: {URLS} URLs taken over after the root moved, in {moved:?}");

    assert_eq!(
        registry.table().records().len(),
        URLS,
        "every row moved; none was left behind and none was added"
    );
    assert!(
        registry.table().iter().all(|(_, entry)| entry.name == entry.base),
        "a URL earned a suffix against a row jiyu already knew was dead"
    );
    // The same bound as the first assignments above: what the move adds is
    // one `exists()` for the one row wearing each name.
    assert!(moved < Duration::from_secs(1), "after the root moved: {moved:?}");
}

fn placement(root: &std::path::Path, i: usize) -> Placement {
    let worktree = root.join(format!("shop-{i}"));
    Placement {
        worktree: Some(worktree.clone()),
        branch: Some(format!("branch-{i}")),
        dir: worktree,
        origin: Origin::Git {
            repo: "shop".to_owned(),
            branch: Some(format!("branch-{i}")),
            worktree_dir: format!("shop-{i}"),
            subdir: None,
        },
        device: None,
    }
}

fn upstream() -> Upstream {
    Upstream {
        addr: "127.0.0.1:3000".parse().expect("an address"),
        scheme: jiyu_core::server::Scheme::Http,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_branch_of_every_worktree_costs_little_of_one_answer() {
    let tmp = tempfile::tempdir().expect("a temporary directory");
    let servers = jiyu_api::Servers {
        running: (0..SERVERS)
            .map(|i| running_in(&worktree(tmp.path(), i)))
            .collect(),
        ..jiyu_api::Servers::default()
    };

    let reads = best_of_three(|| {
        let mut asked = servers.clone();
        jiyu::daemon::api::note_branch_switches(&mut asked);
        assert!(
            asked.running.iter().all(|s| s.branch_now.is_some()),
            "every worktree was read"
        );
    });

    // The same answer, over the socket, from a daemon that holds exactly
    // this view: what a caller pays before the reads above can even start.
    let socket = tmp.path().join("run").join("jiyu.sock");
    let (_tx, view) = tokio::sync::watch::channel(std::sync::Arc::new(servers));
    let control = jiyu::daemon::ControlServer::bind(&socket)
        .await
        .expect("the socket");
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let daemon = tokio::spawn(control.serve(
        jiyu::daemon::Api {
            servers: view,
            ..jiyu::daemon::Api::empty()
        },
        async {
            let _ = stopped.await;
        },
    ));
    // Warm: the first request of a process pays for TLS-free connection setup
    // and the JSON machinery, which every later one does not.
    let listed = jiyu::client::servers(&socket).await.expect("the list");
    assert_eq!(listed.running.len(), SERVERS);
    let mut round_trip = Duration::MAX;
    for _ in 0..3 {
        let started = Instant::now();
        jiyu::client::servers(&socket).await.expect("the list");
        round_trip = round_trip.min(started.elapsed());
    }
    stop.send(()).expect("the daemon is listening");
    daemon.await.expect("the daemon task").expect("a clean shutdown");

    println!(
        "branch_now: {SERVERS} worktrees read in {reads:?}, of a {round_trip:?} round trip \
         the caller has already paid ({:.0}%)",
        reads.as_secs_f64() / round_trip.as_secs_f64() * 100.0,
    );
    // An order of magnitude over the 2.35 ms measured, which is what catches
    // a change that starts asking Git rather than reading `HEAD`.
    assert!(
        reads < Duration::from_millis(100),
        "reading {SERVERS} branches took {reads:?}"
    );
}

fn worktree(root: &std::path::Path, i: usize) -> std::path::PathBuf {
    let dir = root.join(format!("shop-{i}"));
    let head = format!("ref: refs/heads/branch-{i}\n");
    if i.is_multiple_of(2) {
        let git = dir.join(".git");
        std::fs::create_dir_all(&git).expect("a worktree");
        std::fs::write(git.join("HEAD"), head).expect("a HEAD");
    } else {
        let git = root
            .join("shop")
            .join(".git")
            .join("worktrees")
            .join(format!("wt-{i}"));
        std::fs::create_dir_all(&git).expect("a linked worktree");
        std::fs::create_dir_all(&dir).expect("a worktree");
        std::fs::write(git.join("HEAD"), head).expect("a HEAD");
        std::fs::write(dir.join(".git"), format!("gitdir: {}\n", git.display())).expect("a pointer");
    }
    dir
}

fn running_in(worktree: &std::path::Path) -> jiyu_api::RunningServer {
    jiyu_api::RunningServer {
        url: format!(
            "https://{}.shop.localhost",
            worktree.file_name().unwrap().display()
        ),
        collides_with: None,
        branch_now: None,
        rejected: None,
        refused_upgrade: None,
        place: jiyu_api::Place {
            worktree: Some(worktree.display().to_string()),
            repo: Some("shop".to_owned()),
            branch: Some("the-branch-it-was-named-for".to_owned()),
            dir: worktree.display().to_string(),
        },
        pid: 1,
        pids: vec![1],
        port: 3000,
        process_name: "node".to_owned(),
    }
}

fn best_of_three(mut work: impl FnMut()) -> Duration {
    (0..3)
        .map(|_| {
            let started = Instant::now();
            work();
            started.elapsed()
        })
        .min()
        .expect("three runs")
}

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

#[tokio::test(flavor = "multi_thread")]
#[ignore = "takes 20 seconds"]
async fn the_summary_is_cheaper_than_listing_and_mostly_unchanged() {
    let _turn = turn().await;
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
        tokio::time::sleep(SCAN).await;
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

#[tokio::test(flavor = "multi_thread")]
#[ignore = "takes about a minute"]
async fn idle_detection_stays_under_the_processor_target() {
    let _turn = turn().await;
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
    let own_pid = std::process::id();
    // Before anything of jiyu's is running, so that what it charges is the
    // machine's alone.
    let floor_before = floor(own_pid).await;

    let tmp = tempfile::tempdir().expect("a temporary directory");
    let handles =
        jiyu::daemon::state::spawn(Registry::new(Table::new()), jiyu_core::health::Health::default());
    let config = std::sync::Arc::new(jiyu::config::Live::new(tmp.path().join("config")));
    let detector = tokio::spawn(jiyu::daemon::detector::run(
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
    let (scans_before, listings_before) = jiyu::daemon::detector::counts::taken();
    let watched = Duration::from_secs(20);
    tokio::time::sleep(watched).await;
    let after = jiyu_platform::usage::of_this_process();
    let (scans, listings) = jiyu::daemon::detector::counts::taken();
    let (scans, listings) = (scans - scans_before, listings - listings_before);

    // The loop stops here, so the floor at this end measures the machine
    // and nothing else. A scan already handed to `spawn_blocking` is not
    // cancelled by this, so the floor starts a scan later.
    detector.abort();
    tokio::time::sleep(SCAN).await;
    let floor_after = floor(own_pid).await;

    let cpu = after.cpu.saturating_sub(before.cpu);
    let share = cpu.as_secs_f64() / watched.as_secs_f64() * 100.0;
    // The memory half of the same requirement is not here: this process
    // holds the harness and every other measurement in this binary besides
    // the detector, and what it would report of its own accord is a
    // high-water mark that never comes down. It is measured on its own in
    // `the_state_at_size_stays_within_the_memory_target`, where what is
    // held is known.
    println!("idle detection: {cpu:?} of processor time in {watched:?} ({share:.2}% of one core)");
    println!(
        "  the cheap path was taken in {} of {scans} scans; the work itself costs this machine \
         {:.2}% of a core before and {:.2}% after, with {} and {} changes to what is listening",
        scans - listings,
        floor_before.share(),
        floor_after.share(),
        floor_before.changes,
        floor_after.changes,
    );

    // Idle is what the requirement names, and it is about the machine as
    // much as about the daemon: a dev server coming or going anywhere on
    // it is work the daemon is right to do and this measurement is not
    // about. The run knows whether that happened, because the floor takes
    // the same summary the daemon takes, at either end and with no daemon
    // running: while it holds still, nothing was coming or going.
    //
    // Three builds in other windows do not move it — a compiler opens no
    // listeners — so the ordinary busy Mac still judges everything below.
    // What does move it is another jiyu test run on the same machine,
    // starting and stopping dev servers a second apart, and then this
    // daemon lists in full every time it should and the number it spent is
    // not its idle cost.
    if floor_before.changes > 0 || floor_after.changes > 0 {
        println!(
            "  dev servers were coming and going on this machine, so the daemon was not idle \
             and neither number above is judged"
        );
        return;
    }

    // What a busy machine cannot change: how often the loop listed in full.
    // Taking the cheap path instead is the whole of how the daemon stays
    // under the target (ADR 0007,
    // docs/tech-notes/performance-2026-09.md), and the count says the same
    // thing whatever the machine was doing, where the share below does not.
    // A daemon at rest lists once in `MAX_TRUSTED_SUMMARIES` scans, so half
    // of them is far beyond anything but the shape of #94, where a window
    // that never closed left the cheap path never taken.
    assert!(
        listings * 2 <= scans,
        "the loop listed the listeners in full in {listings} of {scans} scans, although nothing \
         on this machine started or stopped listening, so the cheap path that keeps it under the \
         target was not being taken"
    );

    // And what a busy machine can change: the share itself. The work is the
    // same work either way, but what the kernel charges for it is not, so
    // the run asks whether the charge left room for jiyu's own doing to be
    // visible in the number — the same question #113 asks of the proxy's
    // latency, where the baseline's own spread says whether a percentile is
    // the proxy's or the machine's.
    let floor = floor_before.share().max(floor_after.share());
    if floor > TARGET * ROOM {
        println!(
            "  the machine was busy: the work an idle daemon cannot avoid already costs \
             {floor:.2}% of a core here, half of the {TARGET}% the requirement allows, so the \
             share above is not judged"
        );
        return;
    }
    assert!(
        share < TARGET,
        "processor share: {share:.2}%, over the {TARGET}% the requirement allows, on a machine \
         where the work itself costs only {floor:.2}%"
    );
}

const TARGET: f64 = 0.5;

const ROOM: f64 = 0.5;

const SCAN: Duration = jiyu::daemon::detector::SCAN_INTERVAL;

const FLOOR_SCANS: u32 = 5;

const FLOOR_LISTINGS: u32 = 3;

struct Floor {
    probe: Duration,
    listing: Duration,
    changes: u32,
}

impl Floor {
    fn share(&self) -> f64 {
        let per_scan = self.probe + self.listing / jiyu::daemon::detector::MAX_TRUSTED_SUMMARIES;
        per_scan.as_secs_f64() / SCAN.as_secs_f64() * 100.0
    }
}

async fn floor(own_pid: u32) -> Floor {
    let listeners: Vec<u32> = listen::listening_tcp()
        .map(|sockets| sockets.iter().map(|s| s.pid).collect())
        .unwrap_or_default();
    let at_first: std::collections::BTreeSet<u32> = listen::processes_of_this_user()
        .unwrap_or_default()
        .into_iter()
        .collect();
    let mut young = std::collections::BTreeSet::new();
    let mut last = None;
    let mut changes = 0;

    let before = jiyu_platform::usage::of_this_process().cpu;
    for _ in 0..FLOOR_SCANS {
        tokio::time::sleep(SCAN).await;
        let now: std::collections::BTreeSet<u32> = listen::processes_of_this_user()
            .unwrap_or_default()
            .into_iter()
            .collect();
        young.extend(now.difference(&at_first).copied());
        young.retain(|pid| now.contains(pid));
        let mut watched: Vec<u32> = listeners
            .iter()
            .chain(young.iter())
            .copied()
            .filter(|pid| *pid != own_pid)
            .collect();
        watched.sort_unstable();
        watched.dedup();
        let summary = listen::activity_summary(&watched);
        if last.is_some_and(|last| last != summary) {
            changes += 1;
        }
        last = Some(summary);
    }
    let probes = jiyu_platform::usage::of_this_process().cpu.saturating_sub(before);

    let before = jiyu_platform::usage::of_this_process().cpu;
    for _ in 0..FLOOR_LISTINGS {
        let _ = listen::listening_tcp();
    }
    let listings = jiyu_platform::usage::of_this_process().cpu.saturating_sub(before);

    Floor {
        probe: probes / FLOOR_SCANS,
        listing: listings / FLOOR_LISTINGS,
        changes,
    }
}

async fn turn() -> tokio::sync::MutexGuard<'static, ()> {
    static ONE_AT_A_TIME: std::sync::LazyLock<tokio::sync::Mutex<()>> =
        std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));
    ONE_AT_A_TIME.lock().await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement; `cargo xtask measure` runs it"]
async fn the_state_at_size_stays_within_the_memory_target() {
    let _turn = turn().await;
    let empty = jiyu_platform::usage::of_this_process().resident_memory;

    // 50 dev servers listening, and the tables a scan builds from them:
    // one entry per process the daemon has looked at, kept for as long as
    // the process listens.
    let listeners: Vec<TcpListener> = (0..SERVERS)
        .map(|_| TcpListener::bind("127.0.0.1:0").expect("a free port"))
        .collect();
    let own_uid = jiyu_platform::current_uid();
    let mut processes = Processes::new();
    let _ = round(&mut processes, 0, own_uid);

    // 500 URLs kept, the core holding them, and the snapshot it publishes
    // for the proxy.
    let mut registry = Registry::new(Table::new());
    fill(&mut registry);
    let handles = jiyu::daemon::state::spawn(registry, jiyu_core::health::Health::default());
    let routes = handles.routes.load();
    let proxy = jiyu_proxy::Proxy::new(handles.routes.clone());
    assert_eq!(routes.len(), URLS, "the snapshot holds every URL");

    // One leaf certificate per name, minted the way a handshake mints them
    // and kept the way the resolver keeps them. Its cache holds 1024, so at
    // this size nothing is evicted and what is measured is all 500 at once.
    let dir = tempfile::tempdir().expect("a temporary directory");
    jiyu_pki::ca::generate(dir.path(), &[jiyu::daemon::state::TLD]).expect("a CA");
    let authority = jiyu_pki::ca::Authority::load(dir.path()).expect("the CA loads");
    let names: Vec<String> = routes.running_hosts().to_vec();
    let assigned: std::collections::HashSet<String> = names.iter().cloned().collect();
    let resolver = jiyu_pki::Resolver::new(authority, jiyu::daemon::state::TLD, move |host| {
        assigned.contains(host)
    });
    let minting = Instant::now();
    for name in &names {
        assert!(resolver.leaf_for(name).is_some(), "no leaf for {name}");
    }
    let minted = minting.elapsed();

    let usage = jiyu_platform::usage::of_this_process();
    println!(
        "memory at {SERVERS} servers and {URLS} URLs: {} MB resident, {} MB of it built here \
         ({} MB was held before), peak {} MB; {} leaves minted in {minted:?}",
        megabytes(usage.resident_memory),
        megabytes(usage.resident_memory.saturating_sub(empty)),
        megabytes(empty),
        megabytes(usage.peak_memory),
        names.len(),
    );
    println!(
        "  this is the test process and not a daemon: no test starts one. What an idle daemon \
         holds is the daemon's own to report, and `jiyu doctor` prints it (18.1 MB of the \
         {TARGET_MEMORY_MB} on the Mac this was written on)"
    );

    assert!(
        usage.resident_memory > 0,
        "the resident set was not read on this platform, so nothing above is measured"
    );
    assert!(
        usage.resident_memory < TARGET_MEMORY_MB * 1024 * 1024,
        "resident set {} MB, over the {TARGET_MEMORY_MB} MB the requirement allows, holding the \
         table, the routes, the proxy and {} leaves at the sizes 規模 names",
        megabytes(usage.resident_memory),
        names.len(),
    );

    // Held until the reading is taken and no longer, so that what the
    // number covers is what this test built.
    drop((listeners, processes, proxy, resolver, handles));
}

const TARGET_MEMORY_MB: u64 = 50;

fn megabytes(bytes: u64) -> u64 {
    bytes / 1024 / 1024
}
