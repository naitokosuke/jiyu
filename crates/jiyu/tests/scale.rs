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

/// Reports [`URLS`] dev servers up, each in a worktree of its own, which is
/// the table at the size 規模 names.
fn fill(registry: &mut Registry) {
    report(registry, std::path::Path::new("/src"), 1000, 0);
}

/// The same, under `root`, with pids from `pids_from` and one second per
/// server from `since`.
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

/// What a root that moved costs, at the size 規模 names.
///
/// A name is chosen against the rows already in the table, and a row under
/// this very name in a place that is no longer there is this place from
/// before it moved, so the row moves here rather than leaving behind a
/// suffix that never comes off (#190). Finding it asks Git about that row,
/// on the path 応答性 holds to three seconds, so it is asked only for a row
/// wearing the name this place wants. Here every one of the [`URLS`] rows is
/// such a row, because one rename of a `ghq` root moves every repository on
/// the machine at once — which is the worst this can be.
///
/// Git's real answer is measured, syscall included, and the places it is
/// asked about are directories this test made and then moved: what comes
/// back cannot depend on the machine, which is what broke #162 on Linux.
///
/// On the Mac this was written on, best of three: 67.3 ms to take over all
/// [`URLS`] of them, against 53.9 ms for the same [`URLS`] first
/// assignments above.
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

/// What reading the branch of every worktree costs the answer it now rides
/// on, at the size 規模 names (#185).
///
/// It moved out of the CLI and into the daemon's `/v1/servers` handler, which
/// is on the response path of `jiyu ls` — something a person waits for, and
/// something agents run in a loop. The reason the doc comment gave for not
/// doing it was the cost, so the cost is measured against the one the caller
/// cannot avoid: the connection and round trip over the control socket it has
/// already paid for by the time the handler runs.
///
/// Both shapes of `.git` a user of jiyu has: a repository's own directory,
/// and the file `git worktree add` leaves behind, which is what 想定する利用者
/// works in when they let agents loose in several worktrees at once. The
/// worktrees are this test's own, written by hand rather than by `git`, so
/// what comes back cannot depend on the machine — that is what broke #162 on
/// Linux.
///
/// On the Mac this was written on, best of three of each: 2.35 ms to read all
/// [`SERVERS`] worktrees, against a 3.4 ms round trip — two thirds of a cost
/// the caller cannot avoid, and not one byte of it new, because the CLI made
/// these very reads on the other side of the socket until #185.
///
/// The bound below is absolute and loose, in the way the rest of this file's
/// are: the round trip is the machine's, so failing against it would make this
/// test about the machine. The ratio is printed instead, because it is what
/// says whether a cache is worth having.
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

/// A worktree at `<root>/shop-<i>` on `branch-<i>`, so that every row the
/// measurement builds has a branch to read and none of them matches.
///
/// Every other one is a linked worktree, whose `.git` is a file pointing at a
/// directory under the main repository's — one more read than a repository of
/// its own, which is the shape that costs more.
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

/// A running dev server in `worktree`, named for a branch it is no longer on,
/// which is the row the reading has something to say about.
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

/// The quickest of three runs, so that another process getting the processor
/// mid-measurement does not decide the number.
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

/// What the daemon's detection costs while nothing changes, which is what
/// the resource targets are about (requirements: 常駐時の資源).
///
/// Ignored by default: it takes about a minute, because it waits out the
/// daemon's first scans before it starts measuring and takes the floor
/// below at either end of the window. `cargo xtask measure` runs it with the
/// rest of the ignored tests; by hand it is
/// `cargo test -p jiyu --test scale -- --ignored --nocapture`.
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

/// The requirement: a daemon at rest stays under this share of one core
/// (requirements: 常駐時の資源).
///
/// It is the requirement and not what this Mac gave on the day.
const TARGET: f64 = 0.5;

/// How much of that share the machine may already be charging for the work
/// the daemon cannot avoid, before this run stops judging what it measured.
///
/// Half leaves the other half of the budget for what jiyu does with the
/// answers, which is the part a change to jiyu can move.
///
/// It is placed so that it is reached before a false failure would be. On
/// this Mac the measured share runs about a tenth of a core's percent above
/// the floor — 0.27% against a floor of 0.14% with nothing else running,
/// 0.25% against 0.21% beside three workspace builds and four spinners, the
/// floor staying that low because processor time is charged for work done
/// and not for waiting. A machine where the share came near the 0.5% would
/// therefore have a floor well past this line, and would say so instead of
/// failing.
const ROOM: f64 = 0.5;

/// Time between scans (ADR 0007), which is the cadence the floor below is
/// taken at.
const SCAN: Duration = jiyu::daemon::detector::SCAN_INTERVAL;

/// Scans of the floor. Enough that the young processes a busy machine makes
/// gather in it the way they gather in the daemon's own watched set, and
/// few enough to keep the measurement to a minute.
const FLOOR_SCANS: u32 = 5;

/// Full listings taken for the floor, averaged: one alone is noisy, and
/// they cost milliseconds.
const FLOOR_LISTINGS: u32 = 3;

/// What the machine charges for the work a daemon at rest has to do
/// whatever jiyu's own code does.
///
/// This is the idle measurement's equivalent of what the proxy's latency
/// measurement holds its percentile against (#113): the same work with
/// nothing of jiyu's own in it. Every scan asks the kernel for this user's
/// processes and asks the watched ones what they listen on, and every tenth
/// scan lists every listener in full. None of that is jiyu's code being
/// quick or slow — it is what the kernel charges for the question, and on a
/// machine with three builds on it the same question costs several times
/// what it costs on a quiet one, because there are several times the
/// processes to walk. When the charge alone fills the target, the share the
/// measurement takes is the machine's answer and not jiyu's.
struct Floor {
    /// One scan's cheap path.
    probe: Duration,
    /// One full listing.
    listing: Duration,
    /// How many of its scans found something listening differently than the
    /// scan before, which is what a dev server coming or going looks like
    /// and what tells the daemon to list in full.
    changes: u32,
}

impl Floor {
    /// The share of one core the daemon's own cadence spends on it: the
    /// cheap path every scan, and a listing every
    /// [`MAX_TRUSTED_SUMMARIES`](jiyu::daemon::detector::MAX_TRUSTED_SUMMARIES)
    /// scans.
    fn share(&self) -> f64 {
        let per_scan = self.probe + self.listing / jiyu::daemon::detector::MAX_TRUSTED_SUMMARIES;
        per_scan.as_secs_f64() / SCAN.as_secs_f64() * 100.0
    }
}

/// Takes the floor, with no daemon running.
///
/// The watched set is the daemon's at rest: the processes that listen, and
/// the ones that have appeared since — a dev server builds before it binds,
/// so both are asked every scan. Which is also why the floor is taken at
/// the daemon's own cadence rather than as fast as the calls will go: on a
/// busy machine what makes the question expensive is the processes that
/// appear while it is being asked, and asking it back to back would not
/// meet them.
///
/// Taking the daemon's own summary also answers the other half of what the
/// run needs to know about the machine, at no extra cost: whether anything
/// was coming or going while this ran.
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

/// The measurements take the machine one at a time, as the proxy's do.
///
/// `getrusage` answers for the whole process, so two measurements running
/// side by side in this binary each read the other's work as their own: the
/// summary above costs what a scan costs, twenty times over, and all of it
/// lands in the idle share below. The harness runs them together by
/// default, and this is what keeps them apart.
async fn turn() -> tokio::sync::MutexGuard<'static, ()> {
    static ONE_AT_A_TIME: std::sync::LazyLock<tokio::sync::Mutex<()>> =
        std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));
    ONE_AT_A_TIME.lock().await
}

/// What jiyu holds in memory at the sizes 規模 names, against the 50 MB
/// 常駐時の資源 allows (requirements: 常駐時の資源, 規模).
///
/// What this is not is the daemon's own resident set, and it cannot be:
/// nothing in the suite starts a daemon. One wants the standard ports, the
/// control socket under the user's home, and a data directory of its own,
/// and on the machine this runs on the daemon the user is working with
/// already holds all three. The daemon's own reading is the daemon's to
/// take — a process reads its own usage without privileges where it cannot
/// read another's — and it answers with it on `/v1/status`, which is the
/// line `jiyu doctor` prints: 18.1 MB of the 50 on the Mac this was
/// written on, with `/bin/ps -o rss=` agreeing.
///
/// What this process holds instead is every part of jiyu's that grows with
/// the sizes: the table at its 500-URL limit, the route snapshot the proxy
/// reads on every request, the proxy itself, the process tables a scan
/// builds out of 50 listeners, and a leaf certificate per name, which is
/// what a browser that has opened all 500 URLs leaves in the resolver's
/// cache. Those are the parts the requirement was written to bound, and at
/// size one none of them is visible.
///
/// It holds them in a process that also holds the test harness and this
/// binary's other measurements, so the reading is larger than the same
/// state in a daemon; the bound is the requirement's 50 MB all the same,
/// which makes passing it the stricter promise and failing it a real
/// finding.
///
/// The reading is the resident set and not `ru_maxrss`: a high-water mark
/// answers what the most expensive moment since startup cost and never
/// comes back down, where 常駐セットサイズ asks what is held now. The peak
/// is printed beside it, because the difference between them is what says
/// whether a number came from the state or from building it.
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

/// The requirement: an idle daemon's resident set stays under this many
/// megabytes (requirements: 常駐時の資源).
///
/// It is the requirement and not what this Mac gave on the day.
const TARGET_MEMORY_MB: u64 = 50;

fn megabytes(bytes: u64) -> u64 {
    bytes / 1024 / 1024
}
