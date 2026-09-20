//! The detection loop: scan listeners, settle changes, probe new servers,
//! and report to the core (ADR 0007).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use jiyu_core::server::{ServerId, Upstream};
use jiyu_detect::candidate::{self, Candidate, Exclusion};
use jiyu_detect::git::{self, Placement};
use jiyu_detect::probe::{self, Classification, Timeouts};
use jiyu_detect::settle::{Change, SETTLE, Settler};
use jiyu_platform::listen::{self, Processes};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until};

use super::state::Msg;

/// Time between scans (ADR 0007), and how far it stretches where a scan is
/// slow, so that scanning stays a small share of the processor.
const SCAN_INTERVAL: Duration = Duration::from_secs(1);
const MAX_SCAN_INTERVAL: Duration = Duration::from_secs(2);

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
const MAX_TRUSTED_SUMMARIES: u32 = 10;

/// The listeners of the last scan, and what says whether they can have
/// changed since.
#[derive(Default)]
struct Listing {
    /// The listeners themselves, sorted, to skip the work when a listing
    /// finds what the last one found.
    sockets: Vec<listen::ListeningSocket>,
    /// The summary that held when those listeners were listed.
    summary: Option<u64>,
    /// How many scans in a row have trusted that summary.
    trusted: u32,
}

impl Listing {
    /// Whether listing the listeners in full is worth its cost now.
    ///
    /// The daemon's own process is left out: it opens and closes a socket
    /// for every request it proxies and every server it probes, which says
    /// nothing about what others listen on.
    fn worth_listing(&mut self, own_pid: u32) -> bool {
        // The listeners are sorted by process, so this holds each once.
        let mut watched: Vec<u32> = self.sockets.iter().map(|s| s.pid).collect();
        watched.dedup();
        watched.retain(|pid| *pid != own_pid);
        let summary = listen::activity_summary(&watched);
        if summary.is_some() && summary == self.summary && self.trusted < MAX_TRUSTED_SUMMARIES {
            self.trusted += 1;
            return false;
        }
        self.summary = summary;
        self.trusted = 0;
        true
    }
}

/// Time between probes of a server that accepts connections but does not
/// answer yet, and how many times to try before giving up.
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

pub async fn run(core: mpsc::Sender<Msg>, config: std::sync::Arc<crate::config::Live>) {
    let own_pid = std::process::id();
    let own_uid = jiyu_platform::current_uid();
    let mut processes = Some(Processes::new());
    // What the command lines said about each server, so they are read once.
    let mut decided = Some(HashMap::new());
    // The owner and working directory of each listening process.
    let mut known_processes = Some(BTreeMap::new());
    // The listeners of the last scan, to skip the work when nothing changed.
    let mut listing = Some(Listing::default());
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
            let (owned, known, infos, seen, scanned) = tokio::task::spawn_blocking(move || {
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
}

type Scanned = HashMap<ServerId, (Candidate, Decision)>;

fn scan(
    processes: &mut Processes,
    own_pid: u32,
    own_uid: u32,
    settings: &crate::config::Config,
    decided: &mut HashMap<ServerId, Decision>,
    known: &mut BTreeMap<u32, listen::ProcessInfo>,
    listing: &mut Listing,
) -> Result<Option<Scanned>, listen::ListError> {
    // Listing the listeners costs several milliseconds, so a cheap summary
    // decides first whether anything can have changed. This is the usual
    // case at rest, and what keeps the daemon's share of the processor low.
    if !listing.worth_listing(own_pid) {
        return Ok(None);
    }
    let mut sockets = listen::listening_tcp()?;
    sockets.sort_unstable_by_key(|s| (s.pid, s.addr));
    // Nothing listens differently than a moment ago: the last answer still
    // holds, and the work below can be skipped.
    if sockets == listing.sockets {
        return Ok(None);
    }
    listing.sockets.clone_from(&sockets);

    let mut pids: Vec<u32> = sockets.iter().map(|s| s.pid).collect();
    pids.dedup();
    // The owner and the working directory are read once per process: a dev
    // server keeps both, and a process that ends takes its sockets with it.
    let unknown: Vec<u32> = pids
        .iter()
        .copied()
        .filter(|pid| !known.contains_key(pid))
        .collect();
    if !unknown.is_empty() {
        known.extend(processes.inspect(&unknown));
    }
    known.retain(|pid, _| pids.binary_search(pid).is_ok());
    let (candidates, excluded) = candidate::sort(&sockets, known, own_pid, own_uid);
    let commands = settings.commands();
    let scanned: Scanned = candidates
        .into_iter()
        .map(|c| {
            // Reading the command lines and Git costs system calls, so each
            // server is decided once and the answer is kept.
            let mut decision = decided
                .entry(c.id)
                .or_insert_with(|| registration(processes, &c, &commands))
                .clone();
            if let Some(rule) = settings.ignore.rule_for(c.id.port, &c.process_name) {
                decision.exclusion = Some(Exclusion::Ignored { rule });
            }
            (c.id, (c, decision))
        })
        .chain(excluded.into_iter().map(|(c, reason)| {
            let decision = Decision {
                exclusion: Some(reason),
                placement: None,
            };
            (c.id, (c, decision))
        }))
        .collect();
    decided.retain(|id, _| scanned.contains_key(id));
    Ok(Some(scanned))
}

/// Whether a registered command started this server (ADR 0023). `None` means
/// it did, so nothing excludes it.
fn registration(
    processes: &mut Processes,
    candidate: &Candidate,
    commands: &jiyu_core::devcmd::DevCommands,
) -> Decision {
    // Where the process runs decides its name (ADR 0017) and which project
    // settings apply; both are read once, here.
    let placement = candidate.cwd.as_deref().map(git::place);
    let lineage = processes.lineage(candidate.id.pid);
    if lineage.marked {
        tracing::debug!(pid = candidate.id.pid, "started by jiyu run");
        return Decision {
            exclusion: None,
            placement,
        };
    }
    // A project registers its own commands for everyone working on it.
    let project = placement
        .as_ref()
        .and_then(|place| place.worktree.as_deref())
        .map(crate::config::project_dev_commands)
        .unwrap_or_default();
    let commands = if project.is_empty() {
        commands.clone()
    } else {
        commands.with(&project)
    };
    if let Some(matched) = commands.find(&lineage.commands) {
        tracing::debug!(
            pid = candidate.id.pid,
            command = matched,
            "started by a registered command"
        );
        return Decision {
            exclusion: None,
            placement,
        };
    }
    Decision {
        exclusion: Some(Exclusion::NotRegistered {
            commands: lineage
                .commands
                .iter()
                .take(MAX_SHOWN_COMMANDS)
                .map(|words| shorten(words))
                .collect(),
        }),
        placement,
    }
}

/// A command line short enough to read in `jiyu ls --all`. An app's can run
/// to thousands of characters (Visual Studio Code's helpers do).
///
/// The program keeps only its file name, which is also how a registered
/// command is matched, so what is left reads like what the user would
/// register.
fn shorten(words: &[String]) -> String {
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
    let Some((candidate, _)) = latest.get(&result.id).filter(|_| settler.is_reported(result.id)) else {
        return;
    };
    let reason = match result.classification {
        Classification::Web(scheme) => match result.placement {
            Some(placement) => {
                let upstream = Upstream {
                    addr: result.upstream_addr,
                    scheme,
                };
                let msg = Msg::Up {
                    id: result.id,
                    placement,
                    upstream,
                    process_name: candidate.process_name.clone(),
                    announce,
                };
                send(core, msg).await;
                return;
            }
            None => "working directory could not be read".to_owned(),
        },
        Classification::Unresponsive | Classification::Refused if result.attempt < MAX_PROBES => {
            retries.insert(result.id, (Instant::now() + RETRY_INTERVAL, result.attempt + 1));
            return;
        }
        Classification::Unresponsive | Classification::Refused => "did not answer HTTP".to_owned(),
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
}
