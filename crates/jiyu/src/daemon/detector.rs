//! The detection loop: scan listeners, settle changes, probe new servers,
//! and report to the core (ADR 0007).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::Duration;

use jiyu_core::server::{ServerId, Upstream};
use jiyu_core::table::Process;
use jiyu_detect::candidate::{self, Candidate, Exclusion};
use jiyu_detect::git::{self, Placement};
use jiyu_detect::probe::{self, Classification, Timeouts};
use jiyu_detect::settle::{Change, SETTLE, Settler};
use jiyu_platform::listen::{self, Processes};

use crate::registered;
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until};

use super::state::Msg;

/// Time between scans (ADR 0007), and how far it stretches where a scan is
/// slow, so that scanning stays a small share of the processor.
///
/// The stretch is public because it is the longest the loop may leave a
/// dev server waiting of its own accord, which is what the measurement of
/// URL arrival in `crates/jiyu/tests/detection.rs` holds the machine to:
/// scans further apart than this were not the loop's doing.
pub const SCAN_INTERVAL: Duration = Duration::from_secs(1);
pub const MAX_SCAN_INTERVAL: Duration = Duration::from_secs(2);

/// What the loop has done since this daemon started: how many scans it has
/// made, and how many of them listed the listeners in full.
///
/// Taking the cheap path instead of listing is the whole of how the daemon
/// stays under its processor target
/// (docs/tech-notes/performance-2026-09.md), and this is that in a form a
/// busy machine cannot change. The time the loop costs is partly the
/// machine's, so a measurement of it says different things on a quiet Mac
/// and beside three builds; how often the loop listed is the same number
/// either way. It is what #94 broke — a window that never closed, so every
/// scan listed — and the measurement in `crates/jiyu/tests/scale.rs` holds
/// the loop to it whatever the machine was doing.
///
/// Two relaxed adds once a second, read by nothing but that measurement.
pub mod counts {
    use std::sync::atomic::{AtomicU64, Ordering};

    pub(super) static SCANS: AtomicU64 = AtomicU64::new(0);
    pub(super) static LISTINGS: AtomicU64 = AtomicU64::new(0);

    /// The scans so far, and how many of them listed in full.
    pub fn taken() -> (u64, u64) {
        (SCANS.load(Ordering::Relaxed), LISTINGS.load(Ordering::Relaxed))
    }
}

/// The share of the interval a scan may take before the interval stretches
/// (ADR 0007).
const SCAN_SHARE: u32 = 20;

/// The interval after a scan that took `elapsed`: long enough that scanning
/// stays under a twentieth of the time, within the bounds above.
fn next_interval(current: Duration, elapsed: Duration) -> Duration {
    let wanted = elapsed * SCAN_SHARE;
    let interval = wanted.clamp(SCAN_INTERVAL, MAX_SCAN_INTERVAL);
    if interval != current {
        tracing::debug!(?interval, ?elapsed, "the time between scans changed");
    }
    interval
}

/// How many scans in a row may trust the cheap summary before the listeners
/// are listed in full anyway. The summary misses a process that was already
/// running and opens a listener without touching anything else, so a full
/// listing every ten seconds bounds how long such a server stays unseen.
///
/// Public because it is also the shape of the daemon's own idle cost: one
/// cheap summary a scan and one listing in this many. The measurement in
/// `crates/jiyu/tests/scale.rs` builds what that work costs on the machine
/// it is running on out of the same two numbers.
pub const MAX_TRUSTED_SUMMARIES: u32 = 10;

/// How many scans a process is watched for after it appears, which is the
/// window in which a dev server that is still building may start to listen.
/// Thirty seconds covers the builds seen so far; a slower one is still
/// found by the listing that happens anyway every ten scans.
const YOUNG_SCANS: u32 = 30;

/// How many scans the processes already running at the first scan are
/// watched for.
///
/// They are a weaker signal than a process the daemon watched appear: that
/// one is known to be at most a scan old, so [`YOUNG_SCANS`] are that many
/// seconds of its own life, while these have been up for a time the daemon
/// cannot know and are mostly hours old. They are also the expensive case,
/// being every process this user runs at once, which is what a full listing
/// costs.
///
/// [`MAX_TRUSTED_SUMMARIES`] scans is where what the first scan knows runs
/// out. By then the listing that happens anyway has run once, so every
/// process that listens is known and the summary watches it. One that was
/// still building at the daemon's start and binds later than that is no
/// different from a process that has sat idle for hours and suddenly binds,
/// which is the gap [`MAX_TRUSTED_SUMMARIES`] is there to bound.
const FIRST_SCAN_YOUNG_SCANS: u32 = MAX_TRUSTED_SUMMARIES;

/// How long the processes of the first scan stay young, at worst: that many
/// scans, plus the one that ages the last of them out, each of them
/// possibly stretched to [`MAX_SCAN_INTERVAL`].
///
/// Until it has passed, the daemon is still taking stock of what was
/// running before it started. What it does after is its idle behaviour,
/// which is what the resource targets are about (requirements: 常駐時の資源),
/// so the test that measures them waits this out first.
pub const FIRST_SCAN_YOUNG_WINDOW: Duration = MAX_SCAN_INTERVAL.saturating_mul(FIRST_SCAN_YOUNG_SCANS + 1);

/// The listeners of the last scan, what says whether they can have changed
/// since, and the state each scan decides them against.
struct Listing {
    /// The listeners themselves, sorted, to skip the work when a listing
    /// finds what the last one found.
    sockets: Vec<listen::ListeningSocket>,
    /// The summary that held when those listeners were listed.
    summary: Option<u64>,
    /// How many scans in a row have trusted that summary.
    trusted: u32,
    /// The ports tied to a directory by hand (ADR 0024), as they were at
    /// the last scan.
    registered: registered::Ports,
    /// The core's copy, which every `jiyu register` goes through.
    ties: tokio::sync::watch::Receiver<std::sync::Arc<registered::Ports>>,
    /// Where `jiyu run` says which process it started (ADR 0025), for the
    /// dev servers that lose the environment marker.
    marks: crate::runmark::Marks,
    /// Ports whose tie was made, moved, or undone since the last scan.
    ties_changed: Vec<u16>,
    /// Servers to report again, because the tie decided them differently
    /// than the last scan did, or because another process wears their pid
    /// now. Drained by the caller after each scan.
    reconsider: Vec<ServerId>,
    /// The microsecond each listening process started, at the last scan:
    /// what says whether a pid still names the process it did
    /// (docs/design/README.md, 観測の写真).
    starts: BTreeMap<u32, Option<u64>>,
    /// The processes this user ran at the last scan, and how many scans
    /// each recent one is still watched for.
    seen_pids: Option<BTreeSet<u32>>,
    young: HashMap<u32, u32>,
}

impl Listing {
    /// Whether listing the listeners in full is worth its cost now.
    ///
    /// The daemon's own process is left out: it opens and closes a socket
    /// for every request it proxies and every server it probes, which says
    /// nothing about what others listen on.
    ///
    /// A tie made or undone since the last scan is worth a listing whatever
    /// the summary says: the sockets have not changed, what jiyu makes of
    /// them has.
    fn worth_listing(&mut self, own_pid: u32) -> bool {
        let registered = registered::Ports::clone(&self.ties.borrow_and_update());
        if registered != self.registered {
            self.ties_changed = changed_ports(&self.registered, &registered);
            self.registered = registered;
            return true;
        }
        // A dev server binds a while after it starts — `pnpm dev` builds
        // first — and nothing about the process is different until it does:
        // it was already there, and opening the socket is all that changes.
        // So the processes that recently appeared are held against the
        // summary alongside the ones that already listen. The summary asks
        // what everything it is given listens on, so it sees the socket a
        // young process opens, and a scan where nothing moved still costs
        // the cheap path rather than a full listing.
        //
        // Listing in full for as long as anything is young would not be a
        // startup cost: a machine at rest starts and ends processes every
        // few seconds, so something is nearly always within its window and
        // the cheap path would almost never be taken (#94).
        if !self.watch_young() {
            // Without a process list there is nothing cheaper than listing.
            return true;
        }
        // The listeners are sorted by process, so this holds each once.
        let mut watched: Vec<u32> = self.sockets.iter().map(|s| s.pid).collect();
        watched.dedup();
        watched.extend(self.young.keys().copied());
        watched.retain(|pid| *pid != own_pid);
        // The summary hashes what it is given in order, so the same set has
        // to read the same whichever side each pid came from.
        watched.sort_unstable();
        watched.dedup();
        let summary = listen::activity_summary(&watched);
        if summary.is_some() && summary == self.summary && self.trusted < MAX_TRUSTED_SUMMARIES {
            self.trusted += 1;
            return false;
        }
        self.summary = summary;
        self.trusted = 0;
        true
    }

    /// Takes in the processes that appeared since the last scan and ages
    /// the ones already being watched, so that [`Listing::young`] holds the
    /// ones that may still be about to listen.
    ///
    /// `false` where the platform has no process list: nothing there can be
    /// told apart, and the caller has nothing cheaper than a full listing.
    ///
    /// On the first scan every process is taken in. The daemon has just
    /// started and has nothing to compare against, so it cannot tell a
    /// process that has been up for hours from one launched a second ago
    /// and still building — and the second is the case that matters, since
    /// a daemon starts at login and after every upgrade, exactly when dev
    /// servers are starting too. They are watched for fewer scans than one
    /// the daemon saw appear, for the reason on [`FIRST_SCAN_YOUNG_SCANS`].
    fn watch_young(&mut self) -> bool {
        let Some(pids) = listen::processes_of_this_user() else {
            return false;
        };
        let pids: BTreeSet<u32> = pids.into_iter().collect();
        for scans in self.young.values_mut() {
            *scans = scans.saturating_sub(1);
        }
        self.young.retain(|pid, scans| *scans > 0 && pids.contains(pid));
        match &self.seen_pids {
            Some(seen) => {
                for pid in pids.difference(seen) {
                    self.young.insert(*pid, YOUNG_SCANS);
                }
            }
            None => {
                for pid in &pids {
                    self.young.insert(*pid, FIRST_SCAN_YOUNG_SCANS);
                }
            }
        }
        self.seen_pids = Some(pids);
        true
    }
}

/// Time between probes of a server that accepts connections but has not
/// answered one yet, and how many times to try before giving up.
///
/// A minute of retries, one connection a second, is what a dev server that
/// holds its port while it builds needs: Nuxt's Nitro logged `built in
/// 9337ms` on the run in #144, and answered nothing until then. Only the
/// classifications that learned nothing about the protocol come back here,
/// so a Postgres or a Redis — which answers the probe with its own error
/// frame — is still excluded on the first one.
const RETRY_INTERVAL: Duration = Duration::from_secs(1);
const MAX_PROBES: u32 = 60;

/// How many command lines to show when a server was not registered.
const MAX_SHOWN_COMMANDS: usize = 3;

/// How much of each command line to show.
const MAX_COMMAND_CHARS: usize = 80;

struct ProbeResult {
    id: ServerId,
    attempt: u32,
    classification: Classification,
    upstream_addr: std::net::SocketAddr,
    placement: Option<Placement>,
}

/// `ties` carries the ports tied to a directory by hand (ADR 0024) as the
/// core holds them; it is read at every scan, so a tie takes effect at once.
///
/// `marks` is where `jiyu run` says which process it started, for the dev
/// servers that lose the environment marker (`crate::runmark`).
pub async fn run(
    core: mpsc::Sender<Msg>,
    config: std::sync::Arc<crate::config::Live>,
    ties: tokio::sync::watch::Receiver<std::sync::Arc<registered::Ports>>,
    marks: crate::runmark::Marks,
) {
    let own_pid = std::process::id();
    let own_uid = jiyu_platform::current_uid();
    let mut processes = Some(Processes::new());
    // What the command lines said about each server, so they are read once.
    let mut decided = Some(HashMap::new());
    // The owner and working directory of each listening process.
    let mut known_processes = Some(BTreeMap::new());
    // The listeners of the last scan, to skip the work when nothing changed.
    let mut listing = Some(Listing {
        sockets: Vec::new(),
        summary: None,
        trusted: 0,
        registered: registered::Ports::default(),
        ties,
        marks,
        ties_changed: Vec::new(),
        reconsider: Vec::new(),
        starts: BTreeMap::new(),
        seen_pids: None,
        young: HashMap::new(),
    });
    let mut settler = Settler::new(SETTLE);
    let mut latest: Scanned = HashMap::new();
    let mut retries: BTreeMap<ServerId, (Instant, u32)> = BTreeMap::new();
    let (probe_tx, mut probe_rx) = mpsc::channel::<ProbeResult>(64);
    let mut interval = SCAN_INTERVAL;
    let mut next_scan = Instant::now();
    // Servers seen in the first scan were running before the daemon started
    // (after `jiyu init`, or across a restart); their URLs are not announced.
    let mut preexisting: Option<HashSet<ServerId>> = None;

    loop {
        let wake = [
            Some(next_scan),
            settler.next_deadline().map(Instant::from_std),
            first_retry(&retries),
        ]
        .into_iter()
        .flatten()
        .min()
        .expect("the next scan is always scheduled");

        tokio::select! {
            () = sleep_until(wake) => {}
            Some(result) = probe_rx.recv() => {
                let announce = preexisting.as_ref().is_none_or(|ids| !ids.contains(&result.id));
                handle_probe(result, announce, &settler, &latest, &mut retries, &core).await;
                continue;
            }
        }

        let now = Instant::now();
        // Listing the listeners is the costly part of a round, so it only
        // happens when a scan is due. Waking for a settling deadline reports
        // what the last scan already found.
        if now >= next_scan {
            let mut owned = processes.take().expect("processes are returned after each scan");
            let mut known = decided.take().expect("decisions are returned after each scan");
            let mut infos = known_processes
                .take()
                .expect("process info is returned after each scan");
            let mut seen = listing
                .take()
                .expect("the listeners are returned after each scan");
            let settings = config.get();
            let started = Instant::now();
            let (owned, known, infos, mut seen, scanned) = tokio::task::spawn_blocking(move || {
                let result = scan(
                    &mut owned, own_pid, own_uid, &settings, &mut known, &mut infos, &mut seen,
                );
                (owned, known, infos, seen, result)
            })
            .await
            .expect("the scan does not panic");
            processes = Some(owned);
            decided = Some(known);
            known_processes = Some(infos);
            // A tie changed what these servers are, so they are dropped and
            // reported again from scratch (ADR 0024).
            for id in std::mem::take(&mut seen.reconsider) {
                settler.forget(id);
                retries.remove(&id);
                send(&core, Msg::Down { id }).await;
            }
            listing = Some(seen);
            let took = started.elapsed();
            tracing::debug!(?took, "scanned the listeners");
            interval = next_interval(interval, took);
            next_scan = now + interval;

            match scanned {
                // Nothing changed since the last scan; `latest` still holds.
                Ok(None) => {}
                Ok(Some(found)) => {
                    latest = found;
                    preexisting.get_or_insert_with(|| latest.keys().copied().collect());
                }
                Err(err) => {
                    tracing::warn!(%err, "scanning listeners failed");
                    continue;
                }
            }
        }

        for change in settler.observe(now.into_std(), latest.keys().copied()) {
            match change {
                Change::Appeared(id) => {
                    let (candidate, decision) = latest[&id].clone();
                    match decision.exclusion {
                        Some(reason) => {
                            send(&core, excluded(&candidate, reason.to_string())).await;
                        }
                        None => start_probe(candidate, decision.placement, 1, probe_tx.clone()),
                    }
                }
                Change::Vanished(id) => {
                    retries.remove(&id);
                    send(&core, Msg::Down { id }).await;
                }
            }
        }

        let due: Vec<(ServerId, u32)> = retries
            .iter()
            .filter(|(_, (at, _))| *at <= now)
            .map(|(id, (_, attempt))| (*id, *attempt))
            .collect();
        for (id, attempt) in due {
            retries.remove(&id);
            if let Some((candidate, decision)) = latest.get(&id)
                && decision.exclusion.is_none()
                && settler.is_reported(id)
            {
                start_probe(
                    candidate.clone(),
                    decision.placement.clone(),
                    attempt,
                    probe_tx.clone(),
                );
            }
        }
    }
}

/// What a scan decided about one listening process.
#[derive(Clone, Debug)]
struct Decision {
    /// Why it gets no URL; `None` when it is a dev server.
    exclusion: Option<Exclusion>,
    /// Where it runs, for naming it (ADR 0017).
    placement: Option<Placement>,
    /// The mark of the `jiyu run` that started it, where one did
    /// (ADR 0025): the name held for that run is waiting under it (#148).
    run: Option<Process>,
}

type Scanned = HashMap<ServerId, (Candidate, Decision)>;

fn scan(
    processes: &mut Processes,
    own_pid: u32,
    own_uid: u32,
    settings: &crate::config::Config,
    decided: &mut HashMap<ServerId, (Option<u64>, Decision)>,
    known: &mut BTreeMap<u32, listen::ProcessInfo>,
    listing: &mut Listing,
) -> Result<Option<Scanned>, listen::ListError> {
    counts::SCANS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // Listing the listeners costs several milliseconds, so a cheap summary
    // decides first whether anything can have changed. This is the usual
    // case at rest, and what keeps the daemon's share of the processor low.
    if !listing.worth_listing(own_pid) {
        return Ok(None);
    }
    counts::LISTINGS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut sockets = listen::listening_tcp()?;
    sockets.sort_unstable_by_key(|s| (s.pid, s.addr));
    // Nothing listens differently than a moment ago, the ties are the same,
    // and every pid is worn by the process it was: the last answer still
    // holds, and the work below can be skipped.
    let ties_changed = std::mem::take(&mut listing.ties_changed);
    if sockets == listing.sockets
        && ties_changed.is_empty()
        && sockets
            .iter()
            .all(|s| listing.starts.get(&s.pid).copied() == Some(listen::started_at(s.pid)))
    {
        return Ok(None);
    }
    listing.sockets.clone_from(&sockets);

    let mut pids: Vec<u32> = sockets.iter().map(|s| s.pid).collect();
    pids.dedup();
    // Which process wears each pid right now, by the microsecond it
    // started. A pid comes round again, and everything read about a
    // process is kept only while the process it was read from is the one
    // listening (docs/design/README.md, 観測の写真).
    let starts: BTreeMap<u32, Option<u64>> = pids.iter().map(|&pid| (pid, listen::started_at(pid))).collect();
    let restarted: Vec<u32> = starts
        .iter()
        .filter(|(pid, start)| listing.starts.get(pid).is_some_and(|before| before != *start))
        .map(|(pid, _)| *pid)
        .collect();
    listing.starts = starts;
    // The owner and the working directory are read once per process: a dev
    // server keeps both, and a process that ends takes its sockets with it.
    let unknown: Vec<u32> = pids
        .iter()
        .copied()
        .filter(|pid| {
            known
                .get(pid)
                .is_none_or(|info| info.started_at != listing.starts[pid])
        })
        .collect();
    if !unknown.is_empty() {
        known.extend(processes.inspect(&unknown));
    }
    known.retain(|pid, _| pids.binary_search(pid).is_ok());
    let (candidates, excluded) = candidate::sort(&sockets, known, own_pid, own_uid);
    let commands = settings.commands();
    let marks = &listing.marks;
    let mut scanned: Scanned = candidates
        .into_iter()
        .map(|c| {
            // Reading the command lines and Git costs system calls, so each
            // server is decided once and the answer is kept — for as long
            // as the process it was decided about is the one listening.
            let started = listing.starts.get(&c.id.pid).copied().flatten();
            let mut decision = match decided.get(&c.id) {
                Some((at, decision)) if *at == started => decision.clone(),
                _ => {
                    let decision = registration(processes, &c, &commands, marks);
                    decided.insert(c.id, (started, decision.clone()));
                    decision
                }
            };
            if let Some(rule) = settings.ignore.rule_for(c.id.port, &c.process_name) {
                decision.exclusion = Some(Exclusion::Ignored { rule });
            }
            (c.id, (c, decision))
        })
        .chain(excluded.into_iter().map(|(c, reason)| {
            let decision = Decision {
                exclusion: Some(reason),
                placement: None,
                run: None,
            };
            (c.id, (c, decision))
        }))
        .collect();
    take_registered(&mut scanned, &sockets, &listing.registered);
    // A server whose tie changed is decided differently now, although it is
    // the same server listening on the same port; the caller reports it
    // again rather than waiting for it to restart. So is a port whose pid
    // is worn by another process than at the last scan: the server it was
    // is gone and this one is new, whatever the numbers say.
    listing.reconsider = scanned
        .keys()
        .filter(|id| ties_changed.contains(&id.port) || restarted.contains(&id.pid))
        .copied()
        .collect();
    decided.retain(|id, _| scanned.contains_key(id));
    Ok(Some(scanned))
}

/// The ports that are tied differently in `now` than they were in `before`.
fn changed_ports(before: &registered::Ports, now: &registered::Ports) -> Vec<u16> {
    let mut ports: Vec<u16> = before
        .ports
        .iter()
        .chain(&now.ports)
        .filter(|entry| before.get(entry.port) != now.get(entry.port))
        .map(|entry| entry.port)
        .collect();
    ports.sort_unstable();
    ports.dedup();
    ports
}

/// Gives a server the name of the directory the process `started_by` runs
/// in, when a framework put the process that listens in a serving directory
/// below it (ADR 0017, #147).
///
/// Reading another process's working directory is a system call, and the
/// answer can only matter for a server whose own directory names no
/// project, so that is asked first — every other dev server is named from
/// what it was already read for.
fn name_as_started(place: &mut Placement, started_by: Option<u32>, processes: &mut Processes) {
    if !git::in_serving_dir(place) {
        return;
    }
    let Some(pid) = started_by else {
        // Nothing says which process the user started: the environment
        // marker of `jiyu run` is inherited by everything below it and
        // names no one ancestor. The listening process names the server, as
        // it did before.
        return;
    };
    let Some(dir) = processes.inspect(&[pid]).remove(&pid).and_then(|info| info.cwd) else {
        return;
    };
    git::skip_serving_dir(place, &dir);
}

/// Gives a server the label its project declared for its port, in place of
/// the one its working directory would give it (ADR 0017).
///
/// A monorepo that runs several servers can then say which is which,
/// instead of leaving it to where each was started from.
fn name_as_declared(place: &mut Placement, project: &crate::config::ProjectConfig, port: u16) {
    let Some(label) = crate::config::service_label(project, port) else {
        return;
    };
    if let jiyu_core::name::Origin::Git { subdir, .. } = &mut place.origin {
        *subdir = label.map(str::to_owned);
    }
}

/// Gives the ports tied by hand (ADR 0024) to the directory they were tied
/// to, whatever detection made of them.
///
/// A tie holds only while something listens on the port: it says which
/// server to look at, not that one is always there. Which process listens
/// does not matter, so a port published by Docker, or held by a process of
/// another user, gets its URL like any other.
fn take_registered(scanned: &mut Scanned, sockets: &[listen::ListeningSocket], ports: &registered::Ports) {
    for entry in &ports.ports {
        let mut listening = sockets.iter().filter(|s| s.addr.port() == entry.port).peekable();
        let Some(first) = listening.peek().copied() else {
            continue;
        };
        if !entry.dir.exists() {
            continue;
        }
        let candidate = Candidate {
            id: ServerId {
                pid: first.pid,
                port: entry.port,
            },
            process_name: first.process_name.clone(),
            executable: first.executable.clone(),
            addrs: listening.map(|s| s.addr.ip()).collect(),
            cwd: Some(entry.dir.clone()),
            started_at: listen::started_at(first.pid),
        };
        // Detection may have made this port into another server, or into a
        // reason for having none; the tie replaces both.
        scanned.retain(|id, _| id.port != entry.port);
        let decision = Decision {
            exclusion: None,
            placement: Some(git::place(&entry.dir)),
            // A tie says which directory names this port, whatever
            // started it, so it takes the tie's name and not a run's
            // (ADR 0024).
            run: None,
        };
        scanned.insert(candidate.id, (candidate, decision));
    }
}

/// Whether a registered command started this server (ADR 0023). `None` means
/// it did, so nothing excludes it.
fn registration(
    processes: &mut Processes,
    candidate: &Candidate,
    commands: &jiyu_core::devcmd::DevCommands,
    marks: &crate::runmark::Marks,
) -> Decision {
    // Where the process runs decides its name (ADR 0017) and which project
    // settings apply; both are read once, here.
    let mut placement = candidate.cwd.as_deref().map(git::place);
    // A project says what its servers are called and which commands start
    // them; its file is read once per server, with the rest.
    let project = placement
        .as_ref()
        .and_then(|place| place.worktree.as_deref())
        .map(crate::config::project_config)
        .unwrap_or_default();
    let lineage = processes.lineage(candidate.id.pid);
    // The marker `jiyu run` sets travels in the environment; the mark it
    // leaves beside it is for the servers that lose their environment, and
    // it is looked up by the process and its ancestors alike (#127).
    let run = marks.matching(&lineage.pids);
    // A project registers its own commands for everyone working on it.
    let commands = if project.dev_commands.is_empty() {
        commands.clone()
    } else {
        commands.with(&project.dev_commands)
    };
    let matched = commands.find_at(&lineage.commands);
    // Which process the user started, before the project has its say: what
    // `jiyu run` marked, or the ancestor whose command line is registered.
    let started_by = run
        .map(|mark| mark.pid)
        .or_else(|| matched.and_then(|(step, _)| lineage.command_pids.get(step).copied()));
    if let Some(place) = &mut placement {
        name_as_started(place, started_by, processes);
        name_as_declared(place, &project, candidate.id.port);
    }
    // The judgement itself is made in the core, from these facts and
    // nothing else (docs/design/README.md, 開発サーバーの判定). The cheap
    // facts were judged before the lineage was read, in
    // `jiyu_detect::candidate::sort`, so they are given again as they
    // were: what this adds is what started the process.
    let commands: Vec<String> = lineage
        .commands
        .iter()
        .take(MAX_SHOWN_COMMANDS)
        .map(|words| shorten(words))
        .collect();
    let facts = jiyu_core::judge::Facts {
        own_process: false,
        own_user: true,
        cwd: candidate.cwd.as_deref(),
        process_name: &candidate.process_name,
        port: candidate.id.port,
        tied: false,
        ignored: None,
        started: Some(jiyu_core::judge::Started {
            by_run: lineage.marked || run.is_some(),
            registered: matched.map(|(_, command)| command),
            renamed: lineage.renamed.as_deref(),
            commands: &commands,
        }),
    };
    let exclusion = match jiyu_core::judge::judge(&facts) {
        jiyu_core::judge::Judgement::DevServer => {
            tracing::debug!(
                pid = candidate.id.pid,
                "started by jiyu run or a registered command"
            );
            None
        }
        jiyu_core::judge::Judgement::Excluded(exclusion) => Some(exclusion),
        jiyu_core::judge::Judgement::AskWhatStartedIt => {
            unreachable!("what started the process was given")
        }
    };
    Decision {
        exclusion,
        placement,
        run,
    }
}

/// A command line short enough to read in `jiyu ls --all`. An app's can run
/// to thousands of characters (Visual Studio Code's helpers do).
///
/// The program keeps only its file name, which is also how a registered
/// command is matched, so what is left reads like what the user would
/// register. A command a runtime runs as a script is shown by the script's
/// name for the same reason: `python /nix/store/…/bin/uvicorn main:app`
/// spends the whole width on a store path, and the word the user needs to
/// register is `uvicorn`.
fn shorten(words: &[String]) -> String {
    let folded = jiyu_core::devcmd::folded_script(words);
    let words = folded.as_deref().unwrap_or(words);
    let mut line = String::new();
    for (i, word) in words.iter().enumerate() {
        let word = if i == 0 { file_name(word) } else { word };
        if !line.is_empty() {
            line.push(' ');
        }
        if line.chars().count() + word.chars().count() > MAX_COMMAND_CHARS {
            line.push('…');
            break;
        }
        line.push_str(word);
    }
    line
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Probes a candidate, with the placement Git already gave for it: reading
/// Git again for every retry would repeat work that cannot have changed
/// while the same process keeps listening.
fn start_probe(
    candidate: Candidate,
    placement: Option<Placement>,
    attempt: u32,
    results: mpsc::Sender<ProbeResult>,
) {
    tokio::spawn(async move {
        let upstream_addr = candidate.connect_addr();
        let classification = probe::classify(upstream_addr, Timeouts::default()).await;
        let placement = match classification {
            Classification::Web(_) => placement,
            _ => None,
        };
        let result = ProbeResult {
            id: candidate.id,
            attempt,
            classification,
            upstream_addr,
            placement,
        };
        let _ = results.send(result).await;
    });
}

async fn handle_probe(
    result: ProbeResult,
    announce: bool,
    settler: &Settler,
    latest: &Scanned,
    retries: &mut BTreeMap<ServerId, (Instant, u32)>,
    core: &mpsc::Sender<Msg>,
) {
    // The server may have vanished while it was being probed; its Down has
    // already been sent, so an Up now would bring back a dead server.
    let Some((candidate, decision)) = latest.get(&result.id).filter(|_| settler.is_reported(result.id))
    else {
        return;
    };
    let reason = match result.classification {
        Classification::Web(scheme) => match result.placement {
            Some(placement) => {
                let upstream = Upstream {
                    addr: result.upstream_addr,
                    scheme,
                };
                let seen = super::state::Seen {
                    placement,
                    upstream,
                    process_name: candidate.process_name.clone(),
                    // The pid on its own says nothing across a restart, so
                    // it travels with the microsecond it started (#135).
                    process: candidate.started_at.map(|started_at| Process {
                        pid: result.id.pid,
                        started_at,
                    }),
                    // The mark of the run that started it, so the core can
                    // give it the name that run was promised (#148).
                    run: decision.run,
                };
                let msg = Msg::Up {
                    id: result.id,
                    seen: Box::new(seen),
                    announce,
                };
                send(core, msg).await;
                return;
            }
            None => "working directory could not be read".to_owned(),
        },
        // Nothing was answered, so nothing is known yet: the port may
        // belong to a server that has not finished starting.
        Classification::Unresponsive | Classification::Refused | Classification::Closed
            if result.attempt < MAX_PROBES =>
        {
            retries.insert(result.id, (Instant::now() + RETRY_INTERVAL, result.attempt + 1));
            return;
        }
        Classification::Unresponsive | Classification::Refused => "did not answer HTTP".to_owned(),
        Classification::Closed => "closed the connections without answering".to_owned(),
        // A greeting is a protocol answering, so it is as final as an
        // answer that is not HTTP: no HTTP server writes before it reads.
        Classification::SpeaksFirst => "speaks first, so it is not HTTP".to_owned(),
        Classification::NotHttp => "answered, but not with HTTP".to_owned(),
    };
    send(core, excluded(candidate, reason)).await;
}

fn excluded(candidate: &Candidate, reason: String) -> Msg {
    Msg::Excluded {
        id: candidate.id,
        process_name: candidate.process_name.clone(),
        reason,
    }
}

fn first_retry(retries: &BTreeMap<ServerId, (Instant, u32)>) -> Option<Instant> {
    retries.values().map(|(at, _)| *at).min()
}

async fn send(core: &mpsc::Sender<Msg>, msg: Msg) {
    if core.send(msg).await.is_err() {
        tracing::error!("the core has stopped; detection results are dropped");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    /// Found on a real Mac: Visual Studio Code's helpers pass hundreds of
    /// flags, and their path is long before the first one.
    #[test]
    fn a_long_command_line_keeps_the_program_name_and_the_first_arguments() {
        let mut long = vec!["/Applications/Visual Studio Code.app/Contents/MacOS/Code Helper".to_owned()];
        long.extend(words(&"--flag=value ".repeat(40)));
        let shown = shorten(&long);
        assert!(shown.starts_with("Code Helper --flag=value"), "{shown}");
        assert!(shown.ends_with('…'), "{shown}");
        assert!(shown.chars().count() <= MAX_COMMAND_CHARS + 1, "{shown}");
    }

    #[test]
    fn a_short_command_line_keeps_its_arguments() {
        let shown = shorten(&words("/opt/homebrew/bin/ruby server.rb --port 4567"));
        assert_eq!(shown, "ruby server.rb --port 4567");
    }

    /// The one way past a name-based exclusion (ADR 0024, #151).
    ///
    /// `candidate::sort` decides the known-service lists before this file
    /// reads anything, so neither the `jiyu run` mark nor a registered
    /// command reaches a process called `redis-server`. A tie replaces what
    /// detection made of the port whatever that was, which is why it is the
    /// way out `Exclusion::KnownService` names.
    #[test]
    fn a_tie_gets_a_known_service_port_past_its_exclusion() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let socket = listen::ListeningSocket {
            pid: 42,
            process_name: "redis-server".to_owned(),
            executable: "/opt/homebrew/bin/redis-server".to_owned(),
            addr: "127.0.0.1:6379".parse().expect("an address"),
        };
        let id = ServerId { pid: 42, port: 6379 };
        let candidate = Candidate {
            id,
            process_name: socket.process_name.clone(),
            executable: socket.executable.clone(),
            addrs: [socket.addr.ip()].into_iter().collect(),
            cwd: None,
            started_at: None,
        };
        let decision = Decision {
            exclusion: Some(Exclusion::KnownService {
                name: "redis".to_owned(),
            }),
            placement: None,
            run: None,
        };
        let mut scanned: Scanned = HashMap::from([(id, (candidate, decision))]);

        let mut ports = registered::Ports::default();
        ports.add(6379, dir.path().to_path_buf());
        take_registered(&mut scanned, std::slice::from_ref(&socket), &ports);

        let (_, decided) = &scanned[&id];
        assert!(decided.exclusion.is_none(), "{:?}", decided.exclusion);
        assert!(
            decided.placement.is_some(),
            "a tie names the server after its directory"
        );
    }

    /// Taken from a real Mac: uvicorn's own path is longer than the whole
    /// line may be, so without folding the user is told to register `…`.
    #[test]
    fn a_script_a_runtime_runs_is_shown_by_its_own_name() {
        let shown = shorten(&words(
            "/nix/store/4l8r0s2r5fna7src82b5fc2hixdvfyw0-python3-3.14.7/bin/python3.14 /nix/store/j0f6wxcz3h0yj18rnrqmm4fd52zya9ky-python3.14-uvicorn-0.51.0/bin/.uvicorn-wrapped main:app --reload --port 8100",
        ));
        assert_eq!(shown, "uvicorn main:app --reload --port 8100");
    }
}
