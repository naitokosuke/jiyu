//! Request and response types of the control API, shared by the daemon and the CLI.

use serde::{Deserialize, Serialize};

pub const API_VERSION: u32 = 1;

pub const STATUS_PATH: &str = "/v1/status";
pub const SERVERS_PATH: &str = "/v1/servers";
pub const EVENTS_PATH: &str = "/v1/events";
pub const PORTS_PATH: &str = "/v1/ports";
pub const CHOICES_PATH: &str = "/v1/choices";
pub const RESERVE_PATH: &str = "/v1/reserve";
pub const LOG_PATH: &str = "/v1/log";
pub const LOG_FOLLOW_PATH: &str = "/v1/log/follow";

/// On the API rather than read off disk so that a UI on another machine
/// can be swapped in (requirements: UI の分離; #202).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Log {
    /// `None` while the daemon's output goes to the terminal it was
    /// started from, where there is no log to ask for.
    pub path: Option<String>,
    pub lines: Vec<String>,
    /// The one previous log, when rotation left an older one beside a
    /// current one that held fewer lines than were asked for.
    pub previous: Option<String>,
}

/// The name cannot be read off the port, which nothing has opened yet, so
/// it is asked for against the mark the run is about to leave outside its
/// process (ADR 0025).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reserve {
    pub process: jiyu_core::table::Process,
    pub dir: std::path::PathBuf,
    /// Two dev servers in one directory have nothing else to tell them
    /// apart until they have ports (`jiyu_core::table::Entry::run`).
    pub command: String,
}

pub use jiyu_core::view::{
    BranchNow, ChoiceChange, Event, ExcludedServer, HealthStatus, HostCheck, Place, PortChange, Reserved,
    RunningServer, Servers, StoppedName, TiedPort, UpgradeRefused,
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub daemon_version: String,
    pub api_version: u32,
    #[serde(default)]
    pub usage: Option<Usage>,
    /// So that a CLI can reach a daemon launchd does not hold: one started
    /// with `jiyu daemon run` is on this socket and nowhere else (#173).
    #[serde(default)]
    pub pid: Option<u32>,
}

/// macOS does not let one process read another's, so the daemon reports
/// its own.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub uptime_seconds: f64,
    pub cpu_seconds: f64,
    /// What the 50 MB of 常駐時の資源 is about. Zero from a platform that
    /// does not answer.
    #[serde(default)]
    pub resident_memory_bytes: u64,
    /// A high-water mark that never comes back down, so it is reported
    /// beside the resident set rather than instead of it.
    pub peak_memory_bytes: u64,
}

impl Usage {
    #[must_use]
    pub fn cpu_share(&self) -> f64 {
        if self.uptime_seconds <= 0.0 {
            return 0.0;
        }
        self.cpu_seconds / self.uptime_seconds * 100.0
    }
}
