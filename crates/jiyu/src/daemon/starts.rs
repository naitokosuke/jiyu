//! When the daemon last started, so that one crashing over and over stops
//! being started again (requirements: 常駐と管理).
//!
//! The `LaunchAgent` asks launchd to restart the daemon after a failed exit
//! and to wait ten seconds in between (`jiyu_platform::service`). That
//! spaces the restarts out; it does not end them, so a daemon that dies a
//! second after starting is started again every ten seconds for as long as
//! the machine is up, each time scanning every process on it.
//!
//! Stopping means exiting cleanly. `KeepAlive` is conditioned on
//! `SuccessfulExit` being false, so a daemon that finds a loop and returns
//! zero is one launchd does not start again — while the job stays loaded
//! and the plist stays on disk, so nothing has to be put back by hand:
//! `jiyu daemon start` and the next login both bring it up, and both clear
//! this record first.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::store::{read_json_or_default, write_json};

/// How many starts in [`WINDOW`] make a crash loop.
///
/// Two is one unlucky crash away from a false alarm; three is twenty
/// seconds of launchd's throttle, so it is reached quickly and only by a
/// daemon that really cannot stay up.
const IN_A_ROW: usize = 3;

/// How close together those starts have to be, in seconds. A daemon that
/// ran for a few minutes and then died is not looping, it had one bad
/// moment, and launchd restarting it is what the requirement asks for.
const WINDOW: u64 = 60;

/// How many starts the record keeps. Enough to see the loop with a
/// deliberate handover or two mixed in, and small enough to stay one read.
const KEEP: usize = 8;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
struct Start {
    at: u64,
    /// Whether the daemon that ended just before this one meant to end,
    /// having handed over to a new binary (#109). launchd restarts only
    /// after a failed exit, so a handover has to look like one to it; this
    /// is what keeps it from looking like one here.
    #[serde(default)]
    planned: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Record {
    starts: Vec<Start>,
    /// Set by the daemon that is about to hand over, read by the one that
    /// takes its place.
    #[serde(default)]
    handover: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Crashing {
    pub starts: usize,
    pub within: u64,
    pub last: u64,
}

/// Beside daemon.log, which is where the report sends the user next: both
/// say what happened rather than what jiyu holds.
fn path() -> Option<PathBuf> {
    Some(jiyu_platform::paths::state_dir().ok()?.join("starts.json"))
}

/// Writes down that the daemon is starting now, and says whether it is
/// starting for the third time in a minute.
///
/// Called at the top of [`crate::daemon::run`], right after binding the
/// control socket and before anything else that can fail, so that the
/// record is the one thing a daemon which dies in its first second still
/// leaves behind. A start refused because another daemon holds the socket
/// is not recorded: it is no crash, and counting it would stop the next
/// daemon over starts that never ran.
pub fn record() -> Option<Crashing> {
    record_at(&path()?)
}

pub fn recorded() -> Option<Crashing> {
    let record: Record = read_json_or_default(&path()?);
    crashing(&record.starts)
}

/// Forgets the starts so far. An explicit `jiyu daemon start`, `jiyu init`,
/// or `jiyu doctor --fix` is the user saying to try again, so the loop that
/// stopped the last daemon is not held against the next one.
pub fn clear() {
    let Some(path) = path() else { return };
    if let Err(err) = write_json(&path, &Record::default()) {
        tracing::debug!(%err, file = %path.display(), "could not clear the record of starts");
    }
}

/// Says that the exit about to happen is a handover to a new binary, not a
/// crash, so the start that follows is not counted as one (#109).
///
/// The daemon that replaces itself has to exit in a way launchd restarts,
/// which is a failed exit — indistinguishable, from launchd's side, from a
/// panic. Calling this immediately before that exit is what keeps a run of
/// upgrades from reading here as a daemon that cannot stay up.
pub fn note_handover() {
    let Some(path) = path() else { return };
    if let Err(err) = mark_handover_at(&path) {
        tracing::warn!(
            %err,
            file = %path.display(),
            "could not note the handover; the start after it counts as a crash"
        );
    }
}

pub fn withdraw_handover() {
    let Some(path) = path() else { return };
    if let Err(err) = withdraw_handover_at(&path) {
        tracing::warn!(
            %err,
            file = %path.display(),
            "could not withdraw the handover; the next crash counts as a planned start"
        );
    }
}

fn record_at(path: &Path) -> Option<Crashing> {
    let mut record: Record = read_json_or_default(path);
    record.starts.push(Start {
        at: now(),
        // A handover is noted once and spent by the start it leads to.
        planned: std::mem::take(&mut record.handover),
    });
    if let Some(extra) = record.starts.len().checked_sub(KEEP) {
        record.starts.drain(..extra);
    }
    let crashing = crashing(&record.starts);
    if let Err(err) = write_json(path, &record) {
        // Worth a line, not worth refusing to run over: a daemon that
        // serves is more use than the record of it having started.
        tracing::warn!(%err, file = %path.display(), "could not write down this start");
    }
    crashing
}

fn mark_handover_at(path: &Path) -> std::io::Result<()> {
    set_handover_at(path, true)
}

fn withdraw_handover_at(path: &Path) -> std::io::Result<()> {
    set_handover_at(path, false)
}

fn set_handover_at(path: &Path, handover: bool) -> std::io::Result<()> {
    let mut record: Record = read_json_or_default(path);
    record.handover = handover;
    write_json(path, &record)
}

/// The last [`IN_A_ROW`] unplanned starts, if they all fall within
/// [`WINDOW`] and the newest start, the one being judged, is one of them.
///
/// Planned starts are left out rather than breaking the run: a handover in
/// the middle of a crash loop does not make the crashes on either side of
/// it any less of a loop.
fn crashing(starts: &[Start]) -> Option<Crashing> {
    if starts.last()?.planned {
        return None;
    }
    let crashes: Vec<u64> = starts
        .iter()
        .filter(|start| !start.planned)
        .map(|start| start.at)
        .collect();
    let recent = crashes.get(crashes.len().checked_sub(IN_A_ROW)?..)?;
    let (first, last) = (*recent.first()?, *recent.last()?);
    // The clock can move between two starts. A span that reads as negative
    // is no evidence of anything, and saturating it to zero would turn it
    // into evidence of the tightest loop there is.
    let within = last.checked_sub(first)?;
    (within <= WINDOW).then_some(Crashing {
        starts: recent.len(),
        within,
        last,
    })
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

pub fn seconds(count: u64) -> String {
    plural(count, "second")
}

/// How long ago something was, from a span of seconds. Coarser the further
/// back it is, because that is the whole of what the reader needs from it:
/// this daemon is down, and has been for a while.
pub fn ago(seconds: u64) -> String {
    let said = if seconds < 90 {
        plural(seconds, "second")
    } else if seconds < 90 * 60 {
        plural(seconds / 60, "minute")
    } else {
        plural(seconds / 3600, "hour")
    };
    format!("{said} ago")
}

fn plural(count: u64, unit: &str) -> String {
    if count == 1 {
        format!("1 {unit}")
    } else {
        format!("{count} {unit}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crash(at: u64) -> Start {
        Start { at, planned: false }
    }

    fn handover(at: u64) -> Start {
        Start { at, planned: true }
    }

    #[test]
    fn three_starts_within_the_window_are_a_crash_loop() {
        assert_eq!(
            crashing(&[crash(1_000), crash(1_010), crash(1_020)]),
            Some(Crashing {
                starts: 3,
                within: 20,
                last: 1_020,
            })
        );
    }

    #[test]
    fn starts_spread_out_are_not_a_loop() {
        assert_eq!(crashing(&[crash(0), crash(1_000), crash(2_000)]), None);
        assert_eq!(crashing(&[crash(1_000), crash(1_005)]), None);
        assert_eq!(crashing(&[]), None);
        assert!(crashing(&[crash(0), crash(1), crash(WINDOW)]).is_some());
        assert_eq!(crashing(&[crash(0), crash(1), crash(WINDOW + 1)]), None);
    }

    #[test]
    fn only_the_most_recent_starts_are_weighed() {
        assert_eq!(crashing(&[crash(0), crash(5), crash(10), crash(9_000)]), None);
    }

    #[test]
    fn a_deliberate_handover_is_not_a_crash() {
        assert_eq!(
            crashing(&[handover(1_000), handover(1_010), handover(1_020)]),
            None
        );

        let mixed = [crash(1_000), handover(1_005), crash(1_010), crash(1_020)];
        assert_eq!(
            crashing(&mixed).map(|found| found.starts),
            Some(3),
            "the three crashes are still three crashes"
        );
    }

    #[test]
    fn crashes_from_before_a_handover_do_not_stop_the_daemon_it_starts() {
        let hours_ago = [
            crash(0),
            crash(80_000),
            crash(80_005),
            crash(80_010),
            handover(86_400),
        ];
        assert_eq!(
            crashing(&hours_ago),
            None,
            "the upgraded daemon is the start being judged, and it did not crash"
        );

        let just_now = [crash(1_000), crash(1_005), crash(1_010), handover(1_015)];
        assert_eq!(
            crashing(&just_now),
            None,
            "a handover is a start someone asked for, whatever came before it"
        );
    }

    #[test]
    fn a_clock_that_went_backwards_is_not_evidence() {
        assert_eq!(crashing(&[crash(1_000), crash(1_010), crash(900)]), None);
    }

    #[test]
    fn the_record_survives_the_process_that_wrote_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("starts.json");

        assert_eq!(record_at(&path), None);
        assert_eq!(record_at(&path), None);
        let third = record_at(&path).expect("three starts in a row, well inside a minute");
        assert_eq!(third.starts, 3);

        write_json(&path, &Record::default()).unwrap();
        assert_eq!(record_at(&path), None);
    }

    #[test]
    fn a_noted_handover_reaches_the_daemon_that_follows_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("starts.json");

        for _ in 0..=IN_A_ROW {
            mark_handover_at(&path).unwrap();
            assert_eq!(record_at(&path), None, "a handover is not a crash");
        }
        let record: Record = read_json_or_default(&path);
        assert!(!record.handover);
        assert!(record.starts.iter().all(|start| start.planned));
    }

    #[test]
    fn a_withdrawn_handover_leaves_the_next_start_counted_as_a_crash() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("starts.json");

        mark_handover_at(&path).unwrap();
        withdraw_handover_at(&path).unwrap();
        for _ in 1..IN_A_ROW {
            assert_eq!(record_at(&path), None);
        }
        assert!(
            record_at(&path).is_some(),
            "the handover that never happened is not spent by a crash"
        );
        let record: Record = read_json_or_default(&path);
        assert!(record.starts.iter().all(|start| !start.planned));
    }

    #[test]
    fn the_record_does_not_grow_without_bound() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("starts.json");
        for _ in 0..KEEP * 3 {
            record_at(&path);
        }
        let record: Record = read_json_or_default(&path);
        assert_eq!(record.starts.len(), KEEP);
    }

    #[test]
    fn spans_are_said_the_way_a_person_says_them() {
        assert_eq!(seconds(1), "1 second");
        assert_eq!(seconds(24), "24 seconds");
        assert_eq!(ago(0), "0 seconds ago");
        assert_eq!(ago(45), "45 seconds ago");
        assert_eq!(ago(120), "2 minutes ago");
        assert_eq!(ago(60 * 60 * 3), "3 hours ago");
    }
}

#[cfg(test)]
mod file_contract {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_record_of_starts_is_pinned() {
        let record = Record {
            starts: vec![
                Start {
                    at: 1_000,
                    planned: false,
                },
                Start {
                    at: 1_010,
                    planned: true,
                },
            ],
            handover: true,
        };
        assert_eq!(
            serde_json::to_value(&record).unwrap(),
            json!({
                "starts": [{"at": 1_000, "planned": false}, {"at": 1_010, "planned": true}],
                "handover": true
            })
        );
        assert_eq!(
            serde_json::to_value(Record::default()).unwrap(),
            json!({"starts": [], "handover": false})
        );
    }

    #[test]
    fn the_record_written_by_the_daemon_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("starts.json");
        mark_handover_at(&path).unwrap();
        record_at(&path);
        let written: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let at = written["starts"][0]["at"].as_u64().expect("a start has a time");
        assert_eq!(
            written,
            json!({"starts": [{"at": at, "planned": true}], "handover": false})
        );
    }

    #[test]
    fn a_record_without_the_optional_fields_still_reads() {
        let record: Record = serde_json::from_value(json!({"starts": [{"at": 5}]})).unwrap();
        assert_eq!(record.starts.len(), 1);
        assert_eq!(record.starts[0].at, 5);
        assert!(!record.starts[0].planned);
        assert!(!record.handover);
    }
}
