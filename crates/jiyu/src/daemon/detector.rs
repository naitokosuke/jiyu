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

/// Time between scans (ADR 0007).
const SCAN_INTERVAL: Duration = Duration::from_secs(1);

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
    let mut settler = Settler::new(SETTLE);
    let mut latest: HashMap<ServerId, (Candidate, Option<Exclusion>)> = HashMap::new();
    let mut retries: BTreeMap<ServerId, (Instant, u32)> = BTreeMap::new();
    let (probe_tx, mut probe_rx) = mpsc::channel::<ProbeResult>(64);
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
        if now >= next_scan
            || settler
                .next_deadline()
                .is_some_and(|d| Instant::from_std(d) <= now)
        {
            let mut owned = processes.take().expect("processes are returned after each scan");
            let mut known = decided.take().expect("decisions are returned after each scan");
            let settings = config.get();
            let (owned, known, scanned) = tokio::task::spawn_blocking(move || {
                let result = scan(&mut owned, own_pid, own_uid, &settings, &mut known);
                (owned, known, result)
            })
            .await
            .expect("the scan does not panic");
            processes = Some(owned);
            decided = Some(known);
            next_scan = now + SCAN_INTERVAL;

            match scanned {
                Ok(found) => {
                    latest = found;
                    preexisting.get_or_insert_with(|| latest.keys().copied().collect());
                }
                Err(err) => {
                    tracing::warn!(%err, "scanning listeners failed");
                    continue;
                }
            }

            for change in settler.observe(now.into_std(), latest.keys().copied()) {
                match change {
                    Change::Appeared(id) => {
                        let (candidate, exclusion) = latest[&id].clone();
                        match exclusion {
                            Some(reason) => {
                                send(&core, excluded(&candidate, reason.to_string())).await;
                            }
                            None => start_probe(candidate, 1, probe_tx.clone()),
                        }
                    }
                    Change::Vanished(id) => {
                        retries.remove(&id);
                        send(&core, Msg::Down { id }).await;
                    }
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
            if let Some((candidate, None)) = latest.get(&id)
                && settler.is_reported(id)
            {
                start_probe(candidate.clone(), attempt, probe_tx.clone());
            }
        }
    }
}

type Scanned = HashMap<ServerId, (Candidate, Option<Exclusion>)>;

fn scan(
    processes: &mut Processes,
    own_pid: u32,
    own_uid: u32,
    settings: &crate::config::Config,
    decided: &mut HashMap<ServerId, Option<Exclusion>>,
) -> Result<Scanned, listen::ListError> {
    let sockets = listen::listening_tcp()?;
    let mut pids: Vec<u32> = sockets.iter().map(|s| s.pid).collect();
    pids.sort_unstable();
    pids.dedup();
    let infos = processes.inspect(&pids).into_iter().collect();
    let (candidates, excluded) = candidate::sort(&sockets, &infos, own_pid, own_uid);
    let commands = settings.commands();
    let scanned: Scanned = candidates
        .into_iter()
        .map(|c| {
            let exclusion = settings
                .ignore
                .rule_for(c.id.port, &c.process_name)
                .map(|rule| Exclusion::Ignored { rule })
                .or_else(|| {
                    // Reading the command lines costs a system call per
                    // ancestor, so each server is decided once.
                    decided
                        .entry(c.id)
                        .or_insert_with(|| registration(processes, &c, &commands))
                        .clone()
                });
            (c.id, (c, exclusion))
        })
        .chain(excluded.into_iter().map(|(c, reason)| (c.id, (c, Some(reason)))))
        .collect();
    decided.retain(|id, _| scanned.contains_key(id));
    Ok(scanned)
}

/// Whether a registered command started this server (ADR 0023). `None` means
/// it did, so nothing excludes it.
fn registration(
    processes: &mut Processes,
    candidate: &Candidate,
    commands: &jiyu_core::devcmd::DevCommands,
) -> Option<Exclusion> {
    let lineage = processes.lineage(candidate.id.pid);
    if lineage.marked {
        tracing::debug!(pid = candidate.id.pid, "started by jiyu run");
        return None;
    }
    // A project registers its own commands for everyone working on it.
    let project = candidate
        .cwd
        .as_deref()
        .and_then(|cwd| git::place(cwd).worktree)
        .map(|root| crate::config::project_dev_commands(&root))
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
        return None;
    }
    Some(Exclusion::NotRegistered {
        commands: lineage
            .commands
            .iter()
            .take(MAX_SHOWN_COMMANDS)
            .map(|words| shorten(words))
            .collect(),
    })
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

fn start_probe(candidate: Candidate, attempt: u32, results: mpsc::Sender<ProbeResult>) {
    tokio::spawn(async move {
        let upstream_addr = candidate.connect_addr();
        let classification = probe::classify(upstream_addr, Timeouts::default()).await;
        let placement = match (classification, candidate.cwd) {
            (Classification::Web(_), Some(cwd)) => {
                tokio::task::spawn_blocking(move || git::place(&cwd)).await.ok()
            }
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
