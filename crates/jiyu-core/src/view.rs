//! What the daemon shows and reports, as the core decides it.
//!
//! Here rather than in `jiyu-api` because the core's step produces them,
//! and `jiyu-api` depends on `jiyu-core` (docs/design/README.md, コアの一歩).
//! `jiyu-api` re-exports every one, so the wire format is unchanged.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reserved {
    /// `JIYU_URL`: `https://laravel.main.shop.localhost`.
    pub url: String,
    /// `JIYU_NAME`.
    pub host: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
pub enum PortChange {
    Tie { port: u16, dir: std::path::PathBuf },
    Untie { port: u16 },
    UntieAll { dir: std::path::PathBuf },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TiedPort {
    pub port: u16,
    pub dir: std::path::PathBuf,
}

/// The daemon keeps these too: a part it was told to leave alone stops
/// being announced at once, not after the next restart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChoiceChange {
    pub items: Vec<crate::health::Item>,
    pub declined: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Event {
    /// `first` is true the first time this URL exists.
    Assigned {
        url: String,
        first: bool,
    },
    Stopped {
        url: String,
    },
    Reclaimed {
        url: String,
    },
    Problem {
        item: String,
        cause: String,
    },
    Recovered {
        item: String,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Servers {
    pub running: Vec<RunningServer>,
    pub stopped: Vec<StoppedName>,
    /// Listening processes that got no URL, with the reason.
    pub excluded: Vec<ExcludedServer>,
    #[serde(default)]
    pub health: Vec<HealthStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthStatus {
    pub item: String,
    pub ok: bool,
    pub cause: Option<String>,
    /// Absent when it works or was turned down.
    pub fix: Option<String>,
    pub declined: bool,
    /// It used to work and stopped.
    pub lost: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    /// Absent outside Git.
    pub worktree: Option<String>,
    pub repo: Option<String>,
    pub branch: Option<String>,
    /// Working directory of the process.
    pub dir: String,
}

/// What a worktree has checked out, when that is no longer the branch its
/// URL was named for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BranchNow {
    Branch { name: String },
    Detached,
}

/// A host check that turned jiyu's name away, with the change that lets it
/// through (ADR 0014).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostCheck {
    pub framework: String,
    pub file: String,
    /// The change, as a diff to apply.
    pub diff: String,
}

/// A refused WebSocket handshake for jiyu's name (ADR 0014). It names no
/// framework, unlike [`HostCheck`], because a handshake that fails has no
/// body to recognize one from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpgradeRefused {
    pub status: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunningServer {
    pub url: String,
    /// The URL another name here is using, which is why `url` carries a
    /// suffix. What is true of this URL now, not what happened to it: no
    /// name in the table ever changes (ADR 0017, #163). Nothing once the
    /// row holding the plain name is reclaimed.
    #[serde(default)]
    pub collides_with: Option<String>,
    /// What the worktree has checked out now, when that is no longer the
    /// branch in `place`. Read on request rather than polled, so every
    /// client of the control API gets the warning and not only `jiyu ls`
    /// (#185).
    #[serde(default)]
    pub branch_now: Option<BranchNow>,
    /// Here rather than in `health`: that table is about parts of the
    /// machine jiyu set up, while this is one project's own setting, fixed
    /// by editing that project.
    #[serde(default)]
    pub rejected: Option<HostCheck>,
    /// Beside `rejected` rather than inside it: the two are turned away by
    /// different settings and end on different events.
    #[serde(default)]
    pub refused_upgrade: Option<UpgradeRefused>,
    pub place: Place,
    /// The process that has held the port longest, which for a server that
    /// reloads by forking is the reloader rather than the worker (#130).
    pub pid: u32,
    /// Every process listening on `port`, in numerical order. One server is
    /// one entry however many processes hold its port.
    #[serde(default)]
    pub pids: Vec<u32>,
    pub port: u16,
    pub process_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoppedName {
    pub url: String,
    pub place: Place,
    /// Seconds since the Unix epoch.
    pub last_used: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExcludedServer {
    pub pid: u32,
    pub port: u16,
    pub process_name: String,
    pub reason: String,
}
