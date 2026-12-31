use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

use jiyu_core::probe::{Next, Pending, Verdict};
use jiyu_core::server::{ServerId, Upstream};
use jiyu_core::table::Process;
use jiyu_core::view::Whose;
use jiyu_detect::candidate::Candidate;
use jiyu_detect::git::Placement;
use jiyu_detect::probe::{self, Classification, Timeouts};
use jiyu_detect::settle::{Change, SETTLE, Settler};

use crate::registered;
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep_until};

use super::state::{Incoming, Msg};

mod scan;

pub use scan::{FIRST_SCAN_YOUNG_WINDOW, MAX_TRUSTED_SUMMARIES, counts};
use scan::{Listing, Scanned, scan};

pub const SCAN_INTERVAL: Duration = Duration::from_secs(1);
pub const MAX_SCAN_INTERVAL: Duration = Duration::from_secs(2);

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

    #[test]
    fn the_time_between_scans_grows_with_what_a_scan_takes_up_to_a_limit() {
        let after = |took| next_interval(SCAN_INTERVAL, Duration::from_millis(took));
        assert_eq!(after(0), SCAN_INTERVAL);
        assert_eq!(after(75), Duration::from_millis(1500));
        assert_eq!(after(5000), MAX_SCAN_INTERVAL);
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
}
