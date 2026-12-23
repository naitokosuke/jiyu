//! What one round of detection costs, and what the table costs, at the
//! sizes the requirements name: 50 dev servers running and 500 URLs kept.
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

fn held() -> jiyu::daemon::detector::Reserved {
    jiyu::daemon::reserve::Reservations::default().subscribe()
}

fn no_ties() -> tokio::sync::watch::Receiver<std::sync::Arc<jiyu::registered::Ports>> {
    let (tx, rx) = tokio::sync::watch::channel(std::sync::Arc::new(jiyu::registered::Ports::default()));
    Box::leak(Box::new(tx));
    rx
}

const SERVERS: usize = 50;

const URLS: usize = 500;

struct Cpu(Duration);

impl Cpu {
    fn now() -> Self {
        Self(this_thread_cpu())
    }

    fn elapsed(&self) -> Duration {
        this_thread_cpu().saturating_sub(self.0)
    }
}

fn this_thread_cpu() -> Duration {
    jiyu_platform::usage::of_this_thread_cpu().expect("this thread's processor time")
}

const CHUNK: usize = URLS / 10;

const GROWTH: u32 = 40;

const FLAT: u32 = 5;

const TRIES: usize = 3;

const OURS: u32 = 2;

fn cheapest(mut work: impl FnMut() -> Duration) -> Duration {
    (0..TRIES).map(|_| work()).min().expect("tries")
}

thread_local! {
    static ASKED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn asked() -> usize {
    ASKED.with(std::cell::Cell::take)
}

fn present(_: &jiyu_core::table::Key, _: &jiyu_core::table::Entry) -> jiyu_core::registry::Presence {
    ASKED.with(|n| n.set(n.get() + 1));
    jiyu_core::registry::Presence::Present
}

fn looked_up(key: &jiyu_core::table::Key, entry: &jiyu_core::table::Entry) -> jiyu_core::registry::Presence {
    ASKED.with(|n| n.set(n.get() + 1));
    jiyu_detect::git::presence(key, entry)
}

#[test]
fn fifty_listeners_add_little_to_a_round_of_detection() {
    let _alone = alone();
    let own_uid = jiyu_platform::current_uid();
    let mut processes = Processes::new();
    let _ = round(&mut processes, 0, own_uid);
    let without = rounds(&mut processes, own_uid);
    let before = listening();

    let listeners: Vec<TcpListener> = (0..SERVERS)
        .map(|_| TcpListener::bind("127.0.0.1:0").expect("a free port"))
        .collect();
    let (_, candidates) = round(&mut processes, 0, own_uid);
    assert!(
        candidates >= SERVERS,
        "the listeners of this test are candidates: {candidates}"
    );
    let with = rounds(&mut processes, own_uid);
    let after = listening();
    println!(
        "detection: {without:?} of processor time for {before} listening sockets, {with:?} for {after} with {SERVERS} of this test's"
    );

    let added = with.saturating_sub(without);
    assert!(
        added * before < without * after.saturating_sub(before) * OURS,
        "{SERVERS} listeners added {added:?} to a round of {without:?} over {before} sockets ({after} with them)"
    );
    drop(listeners);
}

fn listening() -> u32 {
    let sockets = listen::listening_tcp().expect("listing listeners").len();
    u32::try_from(sockets.max(1)).expect("a count of sockets")
}

fn rounds(processes: &mut Processes, own_uid: u32) -> Duration {
    cheapest(|| round(processes, 0, own_uid).0)
}

fn round(processes: &mut Processes, own_pid: u32, own_uid: u32) -> (Duration, usize) {
    let started = Cpu::now();
    let sockets = listen::listening_tcp().expect("listing listeners");
    let mut pids: Vec<u32> = sockets.iter().map(|s| s.pid).collect();
    pids.sort_unstable();
    pids.dedup();
    let infos = processes.inspect(&pids).into_iter().collect();
    let (candidates, _excluded) = candidate::sort(
        &sockets,
        &infos,
        own_pid,
        own_uid,
        &std::collections::BTreeMap::new(),
    );
    (started.elapsed(), candidates.len())
}

#[derive(Clone)]
struct Chunks(Vec<Duration>);

impl Chunks {
    fn total(&self) -> Duration {
        self.0.iter().sum()
    }

    fn first(&self) -> Duration {
        self.0[0]
    }

    fn last(&self) -> Duration {
        self.0[self.0.len() - 1]
    }

    fn cheapest(runs: &[Self]) -> Self {
        Self(
            (0..runs[0].0.len())
                .map(|i| runs.iter().map(|run| run.0[i]).min().expect("runs"))
                .collect(),
        )
    }

    fn grows_by_at_most(&self, factor: u32, what: &str) {
        assert!(
            self.last() < self.first() * factor,
            "{what}: the first {CHUNK} URLs took {:?} and the last {CHUNK} {:?} of processor time",
            self.first(),
            self.last()
        );
    }
}

impl std::fmt::Display for Chunks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{:?} ({:?} for the first {CHUNK}, {:?} for the last)",
            self.total(),
            self.first(),
            self.last()
        )
    }
}

#[test]
fn keeping_five_hundred_urls_costs_each_one_at_most_a_pass_over_the_table_and_asks_nothing() {
    let runs: Vec<(Chunks, Chunks)> = (0..TRIES).map(|_| keep()).collect();
    let filled = Chunks::cheapest(&runs.iter().map(|run| run.0.clone()).collect::<Vec<_>>());
    let repeat = Chunks::cheapest(&runs.iter().map(|run| run.1.clone()).collect::<Vec<_>>());
    println!("table: {URLS} first assignments {filled}, the same again {repeat} of processor time");

    filled.grows_by_at_most(GROWTH, "first assignments");
    repeat.grows_by_at_most(FLAT, "the same again");
    assert!(
        repeat.total() * 10 < filled.total(),
        "assigning what is already assigned costs {:?}, beside {:?} the first time",
        repeat.total(),
        filled.total()
    );
}

fn keep() -> (Chunks, Chunks) {
    let mut registry = Registry::asking(Table::new(), present);
    asked();
    let filled = fill(&mut registry);
    let repeat = fill(&mut registry);

    assert_eq!(registry.table().records().len(), URLS);
    assert_eq!(
        asked(),
        0,
        "nothing moved, so no place was looked up on the file system"
    );
    (filled, repeat)
}

fn fill(registry: &mut Registry) -> Chunks {
    report(registry, std::path::Path::new("/src"), 1000, 0)
}

fn report(registry: &mut Registry, root: &std::path::Path, pids_from: u32, since: u64) -> Chunks {
    let mut chunks = Vec::new();
    let mut started = Cpu::now();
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
        if (i + 1) % CHUNK == 0 {
            chunks.push(started.elapsed());
            started = Cpu::now();
        }
    }
    Chunks(chunks)
}

#[test]
fn a_root_that_moved_keeps_five_hundred_urls_at_most_a_pass_over_the_table_each() {
    let runs: Vec<Chunks> = (0..TRIES).map(|_| take_over()).collect();
    let moved = Chunks::cheapest(&runs);
    println!("table: {URLS} URLs taken over after the root moved in {moved} of processor time");

    moved.grows_by_at_most(GROWTH, "after the root moved");
}

fn take_over() -> Chunks {
    let tmp = tempfile::tempdir().expect("a temporary directory");
    let src = tmp.path().join("src");
    let work = tmp.path().join("work");
    for i in 0..URLS {
        std::fs::create_dir_all(src.join(format!("shop-{i}"))).expect("a worktree");
    }

    let mut before = Registry::new(Table::new());
    report(&mut before, &src, 1000, 0);

    let mut registry = Registry::asking(Table::from_records(before.table().records()), looked_up);
    std::fs::rename(&src, &work).expect("the root moves");

    asked();
    let moved = report(&mut registry, &work, 20_000, URLS as u64);

    assert_eq!(
        registry.table().records().len(),
        URLS,
        "every row moved; none was left behind and none was added"
    );
    assert!(
        registry.table().iter().all(|(_, entry)| entry.name == entry.base),
        "a URL earned a suffix against a row jiyu already knew was dead"
    );
    assert!(
        asked() <= URLS,
        "each URL looked up more than the one place it left"
    );
    moved
}

#[test]
#[ignore = "a measurement; `cargo xtask measure` runs it"]
fn the_sizes_the_requirements_name_take_little_processor_time() {
    let _alone = alone();
    let listeners: Vec<TcpListener> = (0..SERVERS)
        .map(|_| TcpListener::bind("127.0.0.1:0").expect("a free port"))
        .collect();
    let own_uid = jiyu_platform::current_uid();
    let mut processes = Processes::new();
    let _ = round(&mut processes, 0, own_uid);
    let detection = (0..5)
        .map(|_| round(&mut processes, 0, own_uid).0)
        .max()
        .expect("rounds");
    drop(listeners);

    let (filled, repeat) = keep();
    let moved = take_over();
    println!(
        "at {SERVERS} servers and {URLS} URLs: the slowest round of detection {detection:?}, \
         first assignments {filled}, the same again {repeat}, after the root moved {moved} \
         of processor time"
    );

    assert!(
        detection < Duration::from_millis(100),
        "slowest round: {detection:?}"
    );
    assert!(
        filled.total() < Duration::from_secs(1),
        "first assignments: {filled}"
    );
    assert!(
        repeat.total() < Duration::from_millis(100),
        "the same again: {repeat}"
    );
    assert!(
        moved.total() < Duration::from_secs(1),
        "after the root moved: {moved}"
    );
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
        "branch_now: {SERVERS} worktrees read in {reads:?} of processor time, beside a {round_trip:?} round trip \
         the caller has already paid ({:.0}%)",
        reads.as_secs_f64() / round_trip.as_secs_f64() * 100.0,
    );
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
        network_url: None,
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
            let started = Cpu::now();
            work();
            started.elapsed()
        })
        .min()
        .expect("three runs")
}

#[test]
fn where_a_round_spends_its_time() {
    let _alone = alone();
    let _listeners: Vec<TcpListener> = (0..SERVERS)
        .map(|_| TcpListener::bind("127.0.0.1:0").expect("a free port"))
        .collect();
    let own_uid = jiyu_platform::current_uid();
    let mut processes = Processes::new();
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
        let _ = candidate::sort(&sockets, &infos, 0, own_uid, &std::collections::BTreeMap::new());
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
    println!(
        "measured: activity summary, per round = {:.1} µs",
        (cost / rounds).as_secs_f64() * 1e6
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
    if listen::processes_of_this_user().is_none() || listen::activity_summary(&[]).is_none() {
        println!("no cheap path on this platform; every scan lists in full");
        return;
    }
    let _listeners: Vec<TcpListener> = (0..SERVERS)
        .map(|_| TcpListener::bind("127.0.0.1:0").expect("a free port"))
        .collect();
    let own_pid = std::process::id();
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
        held(),
    ));

    tokio::time::sleep(jiyu::daemon::detector::FIRST_SCAN_YOUNG_WINDOW).await;
    let before = jiyu_platform::usage::of_this_process();
    let (scans_before, listings_before) = jiyu::daemon::detector::counts::taken();
    let watched = Duration::from_secs(20);
    tokio::time::sleep(watched).await;
    let after = jiyu_platform::usage::of_this_process();
    let (scans, listings) = jiyu::daemon::detector::counts::taken();
    let (scans, listings) = (scans - scans_before, listings - listings_before);

    detector.abort();
    tokio::time::sleep(SCAN).await;
    let floor_after = floor(own_pid).await;

    let cpu = after.cpu.saturating_sub(before.cpu);
    let share = cpu.as_secs_f64() / watched.as_secs_f64() * 100.0;
    println!("idle detection: {cpu:?} of processor time in {watched:?} ({share:.2}% of one core)");
    println!("measured: idle detection, processor share = {share:.3} %");
    println!(
        "  the cheap path was taken in {} of {scans} scans; the work itself costs this machine \
         {:.2}% of a core before and {:.2}% after, with {} and {} changes to what is listening",
        scans - listings,
        floor_before.share(),
        floor_after.share(),
        floor_before.changes,
        floor_after.changes,
    );

    if floor_before.changes > 0 || floor_after.changes > 0 {
        println!(
            "  dev servers were coming and going on this machine, so the daemon was not idle \
             and neither number above is judged"
        );
        return;
    }

    assert!(
        listings * 2 <= scans,
        "the loop listed the listeners in full in {listings} of {scans} scans, although nothing \
         on this machine started or stopped listening, so the cheap path that keeps it under the \
         target was not being taken"
    );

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
    let listeners: Vec<u32> =
        listen::listening_tcp().map_or_default(|sockets| sockets.iter().map(|s| s.pid).collect());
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

static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn turn() -> tokio::sync::MutexGuard<'static, ()> {
    ONE_AT_A_TIME.lock().await
}

fn alone() -> tokio::sync::MutexGuard<'static, ()> {
    ONE_AT_A_TIME.blocking_lock()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement; `cargo xtask measure` runs it"]
async fn the_state_at_size_stays_within_the_memory_target() {
    let _turn = turn().await;
    let empty = jiyu_platform::usage::of_this_process().resident_memory;

    let listeners: Vec<TcpListener> = (0..SERVERS)
        .map(|_| TcpListener::bind("127.0.0.1:0").expect("a free port"))
        .collect();
    let own_uid = jiyu_platform::current_uid();
    let mut processes = Processes::new();
    let _ = round(&mut processes, 0, own_uid);

    let mut registry = Registry::new(Table::new());
    fill(&mut registry);
    let handles = jiyu::daemon::state::spawn(registry, jiyu_core::health::Health::default());
    let routes = handles.routes.load();
    let proxy = jiyu_proxy::Proxy::new(handles.routes.clone());
    assert_eq!(routes.len(), URLS, "the snapshot holds every URL");

    let dir = tempfile::tempdir().expect("a temporary directory");
    jiyu_pki::ca::generate(dir.path(), &["localhost"]).expect("a CA");
    let authority = jiyu_pki::ca::Authority::load(dir.path()).expect("the CA loads");
    let names: Vec<String> = routes.running_hosts().to_vec();
    let assigned: std::collections::HashSet<String> = names.iter().cloned().collect();
    let resolver = jiyu_pki::Resolver::new(authority, "localhost", move |host| assigned.contains(host));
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
        "measured: memory at size, resident = {} MB",
        megabytes(usage.resident_memory)
    );
    println!(
        "measured: memory at size, peak = {} MB",
        megabytes(usage.peak_memory)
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

    drop((listeners, processes, proxy, resolver, handles));
}

const TARGET_MEMORY_MB: u64 = 50;

fn megabytes(bytes: u64) -> u64 {
    bytes / 1024 / 1024
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement; `cargo xtask measure` runs it"]
async fn a_message_to_the_core_at_size_stays_a_small_part_of_the_arrival_budget() {
    let _turn = turn().await;
    let at_size = core_messages(SERVERS);
    println!(
        "a core message at {SERVERS} servers and {URLS} URLs, median of {STEPS}: {:?}: the step \
         {:?}, the route snapshot {:?}, the view {:?}",
        at_size.total, at_size.step, at_size.routes, at_size.view,
    );
    let all_running = core_messages(URLS);
    println!(
        "  with all {URLS} URLs running, beyond the {SERVERS} 規模 names: {:?}: the step {:?}, the \
         route snapshot {:?}, the view {:?}",
        all_running.total, all_running.step, all_running.routes, all_running.view,
    );
    assert!(
        at_size.total < STEP_BUDGET,
        "a message to the core took {:?} at the median, and every dev server that starts sends \
         one inside the 3 seconds 応答性 allows",
        at_size.total,
    );
}

const STEPS: u32 = 200;

const STEP_BUDGET: Duration = Duration::from_millis(10);

struct CoreMessage {
    step: Duration,
    routes: Duration,
    view: Duration,
    total: Duration,
}

fn core_messages(running: usize) -> CoreMessage {
    let mut registry = Registry::new(Table::new());
    fill(&mut registry);
    for i in running..URLS {
        let pid = u32::try_from(i).expect("fits") + 1000;
        registry.down(ServerId { pid, port: 3000 }, (URLS + i) as u64);
    }
    let mut state = jiyu::daemon::state::State::new(
        registry,
        jiyu_core::health::Health::default(),
        jiyu_core::ports::Ports::default(),
        jiyu_core::approval::Approvals::default(),
        |_| true,
    );
    assert_eq!(state.registry().running().count(), running);
    assert_eq!(state.registry().table().records().len(), URLS);

    let restarted = ServerId {
        pid: 1000,
        port: 3000,
    };
    let (mut steps, mut routes, mut views, mut totals) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for round in 0..STEPS {
        let msg = if round % 2 == 0 {
            jiyu::daemon::state::Msg::Down { id: restarted }
        } else {
            jiyu::daemon::state::Msg::Up {
                id: restarted,
                seen: Box::new(jiyu::daemon::state::Seen {
                    placement: placement(std::path::Path::new("/src"), 0),
                    upstream: upstream(),
                    process_name: "node".to_owned(),
                    process: Some(Process {
                        pid: restarted.pid,
                        started_at: u64::from(restarted.pid),
                    }),
                    run: None,
                }),
                announce: true,
            }
        };
        let started = Instant::now();
        std::hint::black_box(state.step(msg, (10 * URLS) as u64 + u64::from(round)));
        let stepped = Instant::now();
        std::hint::black_box(state.routes());
        let routed = Instant::now();
        std::hint::black_box(state.view());
        let viewed = Instant::now();
        steps.push(stepped - started);
        routes.push(routed - stepped);
        views.push(viewed - routed);
        totals.push(viewed - started);
    }
    assert_eq!(
        state.view().running.len(),
        running,
        "the restarted server is back"
    );
    CoreMessage {
        step: median(&mut steps),
        routes: median(&mut routes),
        view: median(&mut views),
        total: median(&mut totals),
    }
}

fn median(samples: &mut [Duration]) -> Duration {
    samples.sort_unstable();
    samples[samples.len() / 2]
}
