use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::Duration;

use jiyu_core::probe::{Next, Pending, Verdict};
use jiyu_core::server::{ServerId, Upstream};
use jiyu_core::table::Process;
use jiyu_core::view::Whose;
use jiyu_detect::candidate::{self, Candidate, Exclusion};
use jiyu_detect::git::{self, Placement};
use jiyu_detect::probe::{self, Classification, Timeouts};
use jiyu_detect::settle::{Change, SETTLE, Settler};
use jiyu_platform::listen::{self, Processes};

use crate::registered;
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until};

use super::state::{Incoming, Msg};

pub const SCAN_INTERVAL: Duration = Duration::from_secs(1);
pub const MAX_SCAN_INTERVAL: Duration = Duration::from_secs(2);

pub mod counts {
    use std::sync::atomic::{AtomicU64, Ordering};

    pub(super) static SCANS: AtomicU64 = AtomicU64::new(0);
    pub(super) static LISTINGS: AtomicU64 = AtomicU64::new(0);

    pub fn taken() -> (u64, u64) {
        (SCANS.load(Ordering::Relaxed), LISTINGS.load(Ordering::Relaxed))
    }
}

const SCAN_SHARE: u32 = 20;

fn next_interval(current: Duration, elapsed: Duration) -> Duration {
    let wanted = elapsed * SCAN_SHARE;
    let interval = wanted.clamp(SCAN_INTERVAL, MAX_SCAN_INTERVAL);
    if interval != current {
        tracing::debug!(?interval, ?elapsed, "the time between scans changed");
    }
    interval
}

pub type Reserved = tokio::sync::watch::Receiver<Vec<jiyu_api::ReservedPort>>;

pub const MAX_TRUSTED_SUMMARIES: u32 = 10;

const YOUNG_SCANS: u32 = 30;

const FIRST_SCAN_YOUNG_SCANS: u32 = MAX_TRUSTED_SUMMARIES;

pub const FIRST_SCAN_YOUNG_WINDOW: Duration = MAX_SCAN_INTERVAL.saturating_mul(FIRST_SCAN_YOUNG_SCANS + 1);

struct Listing {
    sockets: Vec<listen::ListeningSocket>,
    summary: Option<u64>,
    trusted: u32,
    registered: registered::Ports,
    ties: tokio::sync::watch::Receiver<std::sync::Arc<registered::Ports>>,
    reserved: Reserved,
    marks: crate::runmark::Marks,
    ties_changed: Vec<u16>,
    reconsider: Vec<ServerId>,
    starts: BTreeMap<u32, Option<u64>>,
    seen_pids: Option<BTreeSet<u32>>,
    young: HashMap<u32, u32>,
    processes: Processes,
    decided: HashMap<ServerId, (Option<u64>, Decision)>,
    known_processes: BTreeMap<u32, listen::ProcessInfo>,
}

impl Listing {
    fn new(
        ties: tokio::sync::watch::Receiver<std::sync::Arc<registered::Ports>>,
        reserved: Reserved,
        marks: crate::runmark::Marks,
    ) -> Self {
        Self {
            sockets: Vec::new(),
            summary: None,
            trusted: 0,
            registered: registered::Ports::default(),
            ties,
            reserved,
            marks,
            ties_changed: Vec::new(),
            reconsider: Vec::new(),
            starts: BTreeMap::new(),
            seen_pids: None,
            young: HashMap::new(),
            processes: Processes::new(),
            decided: HashMap::new(),
            known_processes: BTreeMap::new(),
        }
    }

    fn worth_listing(&mut self, own_pid: u32) -> bool {
        let registered = registered::Ports::clone(&self.ties.borrow_and_update());
        if registered != self.registered {
            self.ties_changed = changed_ports(&self.registered, &registered);
            self.registered = registered;
            return true;
        }
        if !self.watch_young() {
            return true;
        }
        let mut watched: Vec<u32> = self.sockets.iter().map(|s| s.pid).collect();
        watched.dedup();
        watched.extend(self.young.keys().copied());
        watched.retain(|pid| *pid != own_pid);
        watched.sort_unstable();
        watched.dedup();
        !self.trusts(listen::activity_summary(&watched))
    }

    fn trusts(&mut self, summary: Option<u64>) -> bool {
        if summary.is_some() && summary == self.summary && self.trusted < MAX_TRUSTED_SUMMARIES {
            self.trusted += 1;
            return true;
        }
        self.summary = summary;
        self.trusted = 0;
        false
    }

    fn watch_young(&mut self) -> bool {
        let Some(pids) = listen::processes_of_this_user() else {
            return false;
        };
        self.watch(pids.into_iter().collect());
        true
    }

    fn watch(&mut self, pids: BTreeSet<u32>) {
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
    }
}

const MAX_SHOWN_COMMANDS: usize = 3;

const MAX_COMMAND_CHARS: usize = 80;

struct ProbeResult {
    id: ServerId,
    pending: Pending,
    classification: Classification,
    upstream_addr: std::net::SocketAddr,
    placement: Option<Placement>,
}

pub async fn run(
    core: mpsc::Sender<Incoming>,
    config: crate::config::Watched,
    ties: tokio::sync::watch::Receiver<std::sync::Arc<registered::Ports>>,
    marks: crate::runmark::Marks,
    reserved: Reserved,
) {
    let own_pid = std::process::id();
    let own_uid = jiyu_platform::current_uid();
    let mut listing = Some(Listing::new(ties, reserved, marks));
    let mut settler = Settler::new(SETTLE);
    let mut latest: Scanned = HashMap::new();
    let mut retries: BTreeMap<ServerId, (Instant, Pending)> = BTreeMap::new();
    let (probe_tx, mut probe_rx) = mpsc::channel::<ProbeResult>(64);
    let mut interval = SCAN_INTERVAL;
    let mut next_scan = Instant::now();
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
        if now >= next_scan {
            let mut seen = listing
                .take()
                .expect("the listeners are returned after each scan");
            let settings = config.borrow().clone();
            let started = Instant::now();
            let (mut seen, scanned) = tokio::task::spawn_blocking(move || {
                let result = scan(own_pid, own_uid, &settings, &mut seen);
                (seen, result)
            })
            .await
            .expect("the scan does not panic");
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
                            send(&core, excluded(&candidate, decision.whose, reason.to_string())).await;
                        }
                        None => start_probe(candidate, decision.placement, Pending::new(), probe_tx.clone()),
                    }
                }
                Change::Vanished(id) => {
                    retries.remove(&id);
                    send(&core, Msg::Down { id }).await;
                }
            }
        }

        let due: Vec<(ServerId, Pending)> = retries
            .iter()
            .filter(|(_, (at, _))| *at <= now)
            .map(|(id, (_, pending))| (*id, *pending))
            .collect();
        for (id, pending) in due {
            retries.remove(&id);
            if let Some((candidate, decision)) = latest.get(&id)
                && decision.exclusion.is_none()
                && settler.is_reported(id)
            {
                start_probe(
                    candidate.clone(),
                    decision.placement.clone(),
                    pending,
                    probe_tx.clone(),
                );
            }
        }
    }
}

#[derive(Clone, Debug)]
struct Decision {
    exclusion: Option<Exclusion>,
    whose: Whose,
    placement: Option<Placement>,
    run: Option<Process>,
    command: Option<String>,
}

type Scanned = HashMap<ServerId, (Candidate, Decision)>;

fn scan(
    own_pid: u32,
    own_uid: u32,
    settings: &crate::config::Config,
    listing: &mut Listing,
) -> Result<Option<Scanned>, listen::ListError> {
    counts::SCANS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if !listing.worth_listing(own_pid) {
        return Ok(None);
    }
    let processes = &mut listing.processes;
    let decided = &mut listing.decided;
    let known = &mut listing.known_processes;
    counts::LISTINGS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut sockets = listen::listening_tcp()?;
    sockets.sort_unstable_by_key(|s| (s.pid, s.addr));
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
    let starts: BTreeMap<u32, Option<u64>> = pids.iter().map(|&pid| (pid, listen::started_at(pid))).collect();
    let restarted: Vec<u32> = starts
        .iter()
        .filter(|(pid, start)| listing.starts.get(pid).is_some_and(|before| before != *start))
        .map(|(pid, _)| *pid)
        .collect();
    listing.starts = starts;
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
    let held = super::reserve::held(&listing.reserved.borrow());
    let (candidates, excluded) = candidate::sort(&sockets, known, own_pid, own_uid, &held);
    let commands = settings.commands();
    let marks = &listing.marks;
    let held = &held;
    let mut scanned: Scanned = candidates
        .into_iter()
        .map(|c| {
            let started = listing.starts.get(&c.id.pid).copied().flatten();
            let mut decision = match decided.get(&c.id) {
                Some((at, decision)) if *at == started => decision.clone(),
                _ => {
                    let decision = registration(processes, &c, &commands, marks, held);
                    decided.insert(c.id, (started, decision.clone()));
                    decision
                }
            };
            let command = decision.command.as_deref();
            if let Some(rule) = settings.ignore.rule_for(c.id.port, &c.process_name, command) {
                let exclusion = Exclusion::Ignored { rule };
                decision.whose = whose(&exclusion, c.cwd.as_deref(), || {
                    decision
                        .placement
                        .as_ref()
                        .is_some_and(|place| place.worktree.is_some())
                });
                decision.exclusion = Some(exclusion);
            }
            (c.id, (c, decision))
        })
        .chain(excluded.into_iter().map(|(c, reason)| {
            let whose = whose(&reason, c.cwd.as_deref(), || {
                c.cwd
                    .as_deref()
                    .is_some_and(|cwd| git::place(cwd).worktree.is_some())
            });
            let decision = Decision {
                exclusion: Some(reason),
                whose,
                placement: None,
                run: None,
                command: None,
            };
            (c.id, (c, decision))
        }))
        .collect();
    take_registered(&mut scanned, &sockets, &listing.registered, held);
    listing.reconsider = scanned
        .keys()
        .filter(|id| ties_changed.contains(&id.port) || restarted.contains(&id.pid))
        .copied()
        .collect();
    decided.retain(|id, _| scanned.contains_key(id));
    Ok(Some(scanned))
}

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

fn name_as_started(place: &mut Placement, started_by: Option<u32>, processes: &mut Processes) {
    if !git::in_serving_dir(place) {
        return;
    }
    let Some(pid) = started_by else {
        return;
    };
    let Some(dir) = processes.inspect(&[pid]).remove(&pid).and_then(|info| info.cwd) else {
        return;
    };
    git::skip_serving_dir(place, &dir);
}

fn name_as_declared(place: &mut Placement, project: &crate::config::ProjectConfig, port: u16) {
    let Some(label) = crate::config::service_label(project, port) else {
        return;
    };
    if let jiyu_core::name::Origin::Git { subdir, .. } = &mut place.origin {
        *subdir = label.map(str::to_owned);
    }
}

fn take_registered(
    scanned: &mut Scanned,
    sockets: &[listen::ListeningSocket],
    ports: &registered::Ports,
    held: &BTreeMap<u16, String>,
) {
    for entry in &ports.ports {
        if held.contains_key(&entry.port) {
            continue;
        }
        let own = scanned.iter().any(|(id, (_, decision))| {
            id.port == entry.port && decision.exclusion == Some(Exclusion::OwnProcess)
        });
        if own {
            continue;
        }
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
        scanned.retain(|id, _| id.port != entry.port);
        let decision = Decision {
            exclusion: None,
            whose: Whose::User,
            placement: Some(git::place(&entry.dir)),
            run: None,
            command: None,
        };
        scanned.insert(candidate.id, (candidate, decision));
    }
}

fn registration(
    processes: &mut Processes,
    candidate: &Candidate,
    commands: &jiyu_core::devcmd::DevCommands,
    marks: &crate::runmark::Marks,
    held: &BTreeMap<u16, String>,
) -> Decision {
    let mut placement = candidate.cwd.as_deref().map(git::place);
    let project = placement
        .as_ref()
        .and_then(|place| place.worktree.as_deref())
        .map_or_default(crate::config::project_config);
    let lineage = processes.lineage(candidate.id.pid);
    let run = marks.matching(&lineage.pids);
    let commands = if project.dev_commands.is_empty() {
        commands.clone()
    } else {
        commands.with(&project.dev_commands)
    };
    let matched = commands.find_at(&lineage.commands);
    let started_by = run
        .map(|mark| mark.pid)
        .or_else(|| matched.and_then(|(step, _)| lineage.command_pids.get(step).copied()));
    if let Some(place) = &mut placement {
        name_as_started(place, started_by, processes);
        name_as_declared(place, &project, candidate.id.port);
    }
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
        reserved: held.get(&candidate.id.port).map(String::as_str),
        tied: false,
        ignored: None,
        started: Some(jiyu_core::judge::Started {
            by_run: lineage.marked || run.is_some(),
            registered: matched.map(|(_, command)| command),
            below: matched.is_some_and(|(step, _)| lineage.command_pids.get(step) != Some(&candidate.id.pid)),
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
    let command = own_command(&lineage, candidate.id.pid);
    let exclusion = project
        .ignore
        .rule_for(candidate.id.port, &candidate.process_name, command.as_deref())
        .map(|rule| Exclusion::IgnoredByProject { rule })
        .or(exclusion);
    let whose = exclusion.as_ref().map_or(Whose::User, |exclusion| {
        whose(exclusion, candidate.cwd.as_deref(), || {
            placement.as_ref().is_some_and(|place| place.worktree.is_some())
        })
    });
    Decision {
        exclusion,
        whose,
        placement,
        run,
        command,
    }
}

fn own_command(lineage: &listen::Lineage, pid: u32) -> Option<String> {
    match lineage.command_pids.first() {
        Some(&first) if first == pid => Some(jiyu_core::devcmd::shown(&lineage.commands[0]).join(" ")),
        _ => lineage.renamed.clone(),
    }
}

fn whose(exclusion: &Exclusion, cwd: Option<&std::path::Path>, in_git: impl FnOnce() -> bool) -> Whose {
    match exclusion {
        Exclusion::OwnProcess => return Whose::Jiyu,
        Exclusion::OtherUser => return Whose::System,
        Exclusion::Docker => return Whose::User,
        _ => {}
    }
    let Some(cwd) = cwd else {
        return Whose::User;
    };
    if crate::home().is_ok_and(|home| cwd.starts_with(home)) || in_git() {
        Whose::User
    } else {
        Whose::System
    }
}

fn shorten(words: &[String]) -> String {
    let mut line = String::new();
    for word in jiyu_core::devcmd::shown(words) {
        if !line.is_empty() {
            line.push(' ');
        }
        if line.chars().count() + word.chars().count() > MAX_COMMAND_CHARS {
            line.push('…');
            break;
        }
        line.push_str(&word);
    }
    line
}

fn start_probe(
    candidate: Candidate,
    placement: Option<Placement>,
    pending: Pending,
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
            pending,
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
    retries: &mut BTreeMap<ServerId, (Instant, Pending)>,
    core: &mpsc::Sender<Incoming>,
) {
    let Some((candidate, decision)) = latest.get(&result.id).filter(|_| settler.is_reported(result.id))
    else {
        return;
    };
    let verdict = match jiyu_core::probe::step(result.pending, result.classification.answer()) {
        Next::Again {
            after,
            pending,
            notice,
        } => {
            retries.insert(result.id, (Instant::now() + after, pending));
            if let Some(notice) = notice {
                send(core, excluded(candidate, decision.whose, notice.to_owned())).await;
            }
            return;
        }
        Next::Decided(verdict) => verdict,
    };
    let reason = match verdict {
        Verdict::Web(scheme) => match result.placement {
            Some(placement) => {
                let upstream = Upstream {
                    addr: result.upstream_addr,
                    scheme,
                };
                let seen = super::state::Seen {
                    placement,
                    upstream,
                    process_name: candidate.process_name.clone(),
                    process: candidate.started_at.map(|started_at| Process {
                        pid: result.id.pid,
                        started_at,
                    }),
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
        Verdict::NotHttp(why) => why.reason().to_owned(),
    };
    send(core, excluded(candidate, decision.whose, reason)).await;
}

fn excluded(candidate: &Candidate, whose: Whose, reason: String) -> Msg {
    Msg::Excluded {
        id: candidate.id,
        process_name: candidate.process_name.clone(),
        reason,
        whose,
    }
}

fn first_retry(retries: &BTreeMap<ServerId, (Instant, Pending)>) -> Option<Instant> {
    retries.values().map(|(at, _)| *at).min()
}

async fn send(core: &mpsc::Sender<Incoming>, msg: Msg) {
    if core.send(msg.into()).await.is_err() {
        tracing::error!("the core has stopped; detection results are dropped");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    fn listing() -> Listing {
        let (_, ties) = tokio::sync::watch::channel(std::sync::Arc::default());
        let (_, reserved) = tokio::sync::watch::channel(Vec::new());
        let marks = crate::runmark::Marks::in_dir(std::path::PathBuf::from("/nonexistent"));
        Listing::new(ties, reserved, marks)
    }

    #[test]
    fn the_time_between_scans_grows_with_what_a_scan_takes_up_to_a_limit() {
        let after = |took| next_interval(SCAN_INTERVAL, Duration::from_millis(took));
        assert_eq!(after(0), SCAN_INTERVAL);
        assert_eq!(after(75), Duration::from_millis(1500));
        assert_eq!(after(5000), MAX_SCAN_INTERVAL);
    }

    #[test]
    fn listeners_that_look_the_same_are_listed_again_only_after_a_run_of_scans() {
        let mut listing = listing();
        assert!(!listing.trusts(Some(1)), "nothing was listed before");
        for scan in 0..MAX_TRUSTED_SUMMARIES {
            assert!(listing.trusts(Some(1)), "scan {scan}");
        }
        assert!(!listing.trusts(Some(1)), "trusted for too long");
        assert!(listing.trusts(Some(1)));
        assert!(!listing.trusts(Some(2)), "something changed");
        assert!(listing.trusts(Some(2)));
        assert!(!listing.trusts(None));
        assert!(!listing.trusts(None), "no summary says nothing");
    }

    #[test]
    fn only_the_ports_whose_directory_changed_are_looked_at_again() {
        let ties = |entries: &[(u16, &str)]| {
            let mut ports = registered::Ports::default();
            for (port, dir) in entries {
                ports.add(*port, std::path::PathBuf::from(dir));
            }
            ports
        };
        let before = ties(&[(3000, "/shop"), (4000, "/blog"), (5000, "/docs")]);
        let now = ties(&[(3000, "/shop"), (4000, "/news"), (6000, "/wiki")]);
        assert_eq!(changed_ports(&before, &now), [4000, 5000, 6000]);
        assert!(changed_ports(&before, &before).is_empty());
    }

    #[test]
    fn a_process_is_watched_for_a_while_after_it_is_first_seen() {
        let mut listing = listing();
        listing.watch(BTreeSet::from([1, 2]));
        assert_eq!(
            listing.young,
            HashMap::from([(1, FIRST_SCAN_YOUNG_SCANS), (2, FIRST_SCAN_YOUNG_SCANS)])
        );

        listing.watch(BTreeSet::from([1, 3]));
        assert_eq!(
            listing.young,
            HashMap::from([(1, FIRST_SCAN_YOUNG_SCANS - 1), (3, YOUNG_SCANS)])
        );

        for _ in 0..FIRST_SCAN_YOUNG_SCANS - 1 {
            listing.watch(BTreeSet::from([1, 3]));
        }
        assert_eq!(
            listing.young,
            HashMap::from([(3, YOUNG_SCANS - (FIRST_SCAN_YOUNG_SCANS - 1))])
        );
    }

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
    fn a_command_line_is_cut_only_past_the_limit() {
        let word = |length| "x".repeat(length);
        let fits = vec!["a".to_owned(), word(MAX_COMMAND_CHARS - 2)];
        assert_eq!(shorten(&fits), fits.join(" "));
        assert_eq!(shorten(&["a".to_owned(), word(MAX_COMMAND_CHARS - 1)]), "a …");
    }

    #[test]
    fn the_loop_wakes_for_the_earliest_retry() {
        let id = |pid| ServerId { pid, port: 3000 };
        let now = Instant::now();
        let mut retries = BTreeMap::new();
        assert_eq!(first_retry(&retries), None);
        retries.insert(id(1), (now + Duration::from_secs(2), Pending::new()));
        retries.insert(id(2), (now + Duration::from_secs(1), Pending::new()));
        assert_eq!(first_retry(&retries), Some(now + Duration::from_secs(1)));
    }

    #[test]
    fn a_short_command_line_keeps_its_arguments() {
        let shown = shorten(&words("/opt/homebrew/bin/ruby server.rb --port 4567"));
        assert_eq!(shown, "ruby server.rb --port 4567");
    }

    #[test]
    fn a_listener_is_the_users_when_it_runs_in_their_home_or_a_git_repository() {
        let not_registered = Exclusion::NotRegistered { commands: Vec::new() };
        let home = std::env::home_dir().expect("a home directory");
        let elsewhere = std::path::Path::new("/");
        let unasked = || panic!("Git is not read for a directory in the home");

        assert_eq!(
            whose(&not_registered, Some(&home.join("src/app")), unasked),
            Whose::User
        );
        assert_eq!(whose(&not_registered, Some(elsewhere), || true), Whose::User);
        assert_eq!(whose(&not_registered, Some(elsewhere), || false), Whose::System);
        assert_eq!(
            whose(&not_registered, None, || false),
            Whose::User,
            "a directory that could not be read may be the user's"
        );
    }

    #[test]
    fn jiyus_own_ports_other_users_and_docker_are_told_apart_wherever_they_run() {
        let home = std::env::home_dir().expect("a home directory");
        assert_eq!(whose(&Exclusion::OwnProcess, Some(&home), || true), Whose::Jiyu);
        assert_eq!(whose(&Exclusion::OtherUser, Some(&home), || true), Whose::System);
        assert_eq!(
            whose(&Exclusion::Docker, Some(std::path::Path::new("/")), || false),
            Whose::User,
            "the way to a Docker port is the user's to take"
        );
    }

    fn tied(process_name: &str, port: u16, exclusion: Exclusion) -> Decision {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let socket = listen::ListeningSocket {
            pid: 42,
            process_name: process_name.to_owned(),
            executable: format!("/usr/local/bin/{process_name}"),
            addr: format!("127.0.0.1:{port}").parse().expect("an address"),
        };
        let id = ServerId { pid: 42, port };
        let candidate = Candidate {
            id,
            process_name: socket.process_name.clone(),
            executable: socket.executable.clone(),
            addrs: [socket.addr.ip()].into_iter().collect(),
            cwd: None,
            started_at: None,
        };
        let decision = Decision {
            exclusion: Some(exclusion),
            whose: Whose::User,
            placement: None,
            run: None,
            command: None,
        };
        let other = ServerId { pid: 43, port: 1 };
        let mut scanned: Scanned = HashMap::from([
            (id, (candidate.clone(), decision.clone())),
            (other, (candidate, decision)),
        ]);

        let mut ports = registered::Ports::default();
        ports.add(port, dir.path().to_path_buf());
        take_registered(
            &mut scanned,
            std::slice::from_ref(&socket),
            &ports,
            &BTreeMap::new(),
        );
        assert!(
            scanned.contains_key(&other),
            "a tie leaves the other ports as they are"
        );
        scanned.remove(&id).expect("the tied port is scanned").1
    }

    #[test]
    fn a_process_without_a_command_of_its_own_goes_by_the_name_it_took() {
        let lineage = listen::Lineage {
            commands: vec![words("/usr/bin/ruby bin/dev")],
            command_pids: vec![7],
            pids: vec![8, 7],
            marked: false,
            renamed: Some("puma 7.0".to_owned()),
        };
        assert_eq!(own_command(&lineage, 7).as_deref(), Some("ruby bin/dev"));
        assert_eq!(own_command(&lineage, 8).as_deref(), Some("puma 7.0"));
    }

    #[test]
    fn a_tie_cannot_make_the_daemon_a_dev_server_of_itself() {
        let decided = tied("jiyu", 443, Exclusion::OwnProcess);
        assert_eq!(decided.exclusion, Some(Exclusion::OwnProcess));
        assert!(decided.placement.is_none());
    }

    #[test]
    fn a_tie_gets_a_known_service_port_past_its_exclusion() {
        let decided = tied(
            "redis-server",
            6379,
            Exclusion::KnownService {
                name: "redis".to_owned(),
            },
        );
        assert!(decided.exclusion.is_none(), "{:?}", decided.exclusion);
        assert!(
            decided.placement.is_some(),
            "a tie names the server after its directory"
        );
    }

    #[test]
    fn a_tie_opts_a_port_docker_published_in() {
        let decided = tied("com.docker.backend", 8080, Exclusion::Docker);
        assert!(decided.exclusion.is_none(), "{:?}", decided.exclusion);
        assert!(
            decided.placement.is_some(),
            "a tie names the server after its directory (ADR 0024)"
        );
    }

    #[test]
    fn a_script_a_runtime_runs_is_shown_by_its_own_name() {
        let shown = shorten(&words(
            "/nix/store/4l8r0s2r5fna7src82b5fc2hixdvfyw0-python3-3.14.7/bin/python3.14 /nix/store/j0f6wxcz3h0yj18rnrqmm4fd52zya9ky-python3.14-uvicorn-0.51.0/bin/.uvicorn-wrapped main:app --reload --port 8100",
        ));
        assert_eq!(shown, "uvicorn main:app --reload --port 8100");
    }
}
