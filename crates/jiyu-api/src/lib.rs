//! Request and response types of the control API, shared by the daemon and the CLI.

use serde::{Deserialize, Serialize};

/// Version of the control API. It appears in every path as `/v{API_VERSION}/`.
pub const API_VERSION: u32 = 1;

pub const STATUS_PATH: &str = "/v1/status";
pub const SERVERS_PATH: &str = "/v1/servers";
/// Server-Sent Events, one JSON [`Event`] per `data:` line.
pub const EVENTS_PATH: &str = "/v1/events";
/// Ports tied to a directory by hand (ADR 0024). `POST` a [`PortChange`];
/// the answer is every tie that remains.
pub const PORTS_PATH: &str = "/v1/ports";
/// What the user turned down. `POST` a [`ChoiceChange`].
pub const CHOICES_PATH: &str = "/v1/choices";
/// A name held for a run that has not started its dev server yet (#148).
/// `POST` a [`Reserve`]; the answer is a [`Reserved`].
pub const RESERVE_PATH: &str = "/v1/reserve";
/// The end of the daemon's own log: `GET /v1/log?lines=N` answers a
/// [`Log`] (#202).
pub const LOG_PATH: &str = "/v1/log";
/// What the daemon writes to its log from now on, as Server-Sent Events:
/// one JSON string per `data:` line.
pub const LOG_FOLLOW_PATH: &str = "/v1/log/follow";

/// The end of the daemon's own log, as far back as was asked for.
///
/// This is on the API so that `jiyu logs` reads nothing off disk: the log
/// is the daemon's state as much as its assignments are, and a UI that had
/// to know where the file is could not be swapped for one on another
/// machine (requirements: UI の分離; #202).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Log {
    /// Where the daemon's output goes, or `None` while it goes to the
    /// terminal it was started from: then there is no log to ask for, and
    /// the lines are on that terminal.
    pub path: Option<String>,
    /// The last lines, oldest first, no more than were asked for.
    pub lines: Vec<String>,
    /// The one previous log, when the current one held fewer lines than
    /// were asked for and rotation left an older one beside it. The daemon
    /// does not read into it: rotation replaces it, and a follower has one
    /// file to go on with.
    pub previous: Option<String>,
}

/// `jiyu run` asking for the name of the dev server it is about to start,
/// so that it can hand it to that server in its environment.
///
/// The name cannot be read off the port, which nothing has opened yet, so
/// it is asked for against the mark the run is about to leave outside its
/// process (ADR 0025): the daemon gives it to whichever port later turns up
/// wearing that mark.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reserve {
    /// The process `jiyu run` is about to become, as its mark names it.
    pub process: jiyu_core::table::Process,
    /// Where the command runs, which is what names it (ADR 0017).
    pub dir: std::path::PathBuf,
    /// The command itself, as the mark records it. Two dev servers in one
    /// directory have nothing else to tell them apart until they have
    /// ports, and the name held for one of them must not be the name the
    /// other answers on (`jiyu_core::table::Entry::run`).
    pub command: String,
}

/// What the core decides and the daemon shows, defined in `jiyu-core` so
/// that the core's step can return it, and re-exported here so that the
/// control API's types are all named in one place
/// (docs/design/README.md, コアの一歩).
pub use jiyu_core::view::{
    BranchNow, ChoiceChange, Event, ExcludedServer, HealthStatus, HostCheck, Place, PortChange, Reserved,
    RunningServer, Servers, StoppedName, TiedPort, UpgradeRefused,
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Status {
    /// Version of the jiyu binary the daemon runs.
    pub daemon_version: String,
    pub api_version: u32,
    /// What the daemon has used since it started (requirements: 常駐時の資源).
    /// A daemon from before this field reports nothing.
    #[serde(default)]
    pub usage: Option<Usage>,
    /// Which process the daemon is, so that a CLI can reach one launchd
    /// does not hold: a daemon the user started with `jiyu daemon run` is
    /// on this socket and nowhere else (#173). A daemon from before this
    /// field reports nothing, and can then only be named.
    #[serde(default)]
    pub pid: Option<u32>,
}

/// What the daemon has used since it started. macOS does not let one
/// process read another's, so the daemon reports its own.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    /// How long the daemon has run.
    pub uptime_seconds: f64,
    /// Processor time it used in that span, in user space and in the kernel.
    pub cpu_seconds: f64,
    /// The resident set it holds now, in bytes, which is what the 50 MB of
    /// 常駐時の資源 is about. Zero from a daemon from before this field,
    /// and from a platform that does not answer.
    #[serde(default)]
    pub resident_memory_bytes: u64,
    /// The largest resident set it has held, in bytes. A high-water mark
    /// that never comes back down, so it is reported beside the resident
    /// set rather than instead of it.
    pub peak_memory_bytes: u64,
}

impl Usage {
    /// The share of one core the daemon has used since it started, as a
    /// percentage.
    #[must_use]
    pub fn cpu_share(&self) -> f64 {
        if self.uptime_seconds <= 0.0 {
            return 0.0;
        }
        self.cpu_seconds / self.uptime_seconds * 100.0
    }
}
