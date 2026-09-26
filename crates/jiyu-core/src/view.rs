//! What the daemon shows and reports, as the core decides it.
//!
//! These live here, under the core rather than beside the control API's
//! own paths and request types, because the core's step produces them:
//! `jiyu-api` depends on `jiyu-core`, so a step that returned
//! `jiyu_api::Event` could not itself be part of the core
//! (docs/design/README.md, コアの一歩). `jiyu-api` re-exports every one of
//! them, so the wire format and the names on it are unchanged.

use serde::{Deserialize, Serialize};

/// The name held for a run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reserved {
    /// The whole origin, as `JIYU_URL`: `https://laravel.main.shop.localhost`.
    pub url: String,
    /// The host alone, as `JIYU_NAME`.
    pub host: String,
}

/// A change to the ports tied by hand.
///
/// The daemon owns the file these live in, so that two `jiyu register`
/// commands at once cannot each write what the other wrote over.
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

/// Items the user accepted or turned down in `jiyu init` or `jiyu doctor`.
///
/// The daemon keeps these too: a part it was told to leave alone must stop
/// being announced at once, not after the next restart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChoiceChange {
    pub items: Vec<crate::health::Item>,
    pub declined: bool,
}

/// Something that happened, in the order it happened (`jiyu watch`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Event {
    /// A dev server got its URL. `first` is true the first time this URL exists.
    Assigned {
        url: String,
        first: bool,
    },
    Stopped {
        url: String,
    },
    /// A kept URL was removed because its worktree, branch, or directory is gone.
    Reclaimed {
        url: String,
    },
    /// A part of jiyu stopped working.
    Problem {
        item: String,
        cause: String,
    },
    /// A part of jiyu works again.
    Recovered {
        item: String,
    },
}

/// Everything `jiyu ls` shows.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Servers {
    pub running: Vec<RunningServer>,
    /// Names kept for servers that are not running.
    pub stopped: Vec<StoppedName>,
    /// Listening processes that got no URL, with the reason.
    pub excluded: Vec<ExcludedServer>,
    /// Every checked part of jiyu, working or not.
    #[serde(default)]
    pub health: Vec<HealthStatus>,
}

/// A part of jiyu that can degrade, and its state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthStatus {
    pub item: String,
    pub ok: bool,
    pub cause: Option<String>,
    /// The command that fixes it; absent when it works or was turned down.
    pub fix: Option<String>,
    /// The user turned it down in `jiyu init`.
    pub declined: bool,
    /// It used to work and stopped.
    pub lost: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    /// Worktree root; absent outside Git.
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
    Branch {
        name: String,
    },
    /// A commit rather than a branch, so there is no name to compare.
    Detached,
}

/// A dev server's host check that turned jiyu's name away, with the change
/// that lets it through (ADR 0014).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostCheck {
    pub framework: String,
    /// Where the setting lives.
    pub file: String,
    /// The change, as a diff to apply.
    pub diff: String,
}

/// A dev server that answered a WebSocket handshake for jiyu's name with a
/// refusal rather than a `101` (ADR 0014).
///
/// It names no framework, no file and no diff, unlike [`HostCheck`],
/// because a handshake that fails has no body to recognize one from. All
/// there is to report is the shape: which name, and what came back. The
/// advice that goes with it is about origins in general — the check that
/// does this is an origin allowlist in every framework that has one — with
/// the setting jiyu has actually verified named as the example.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpgradeRefused {
    /// The status the dev server answered the handshake with.
    pub status: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunningServer {
    pub url: String,
    /// The URL another name here is using, which is why `url` carries a
    /// numbered suffix (requirements: URL の割り当て).
    ///
    /// It says what is true of this URL now, not what happened to it: a
    /// suffixed name has carried its suffix since the moment it was given,
    /// and no name in the table ever changes (ADR 0017). It was reported as
    /// `renamed_from` until #163, which read as a history — every suffixed
    /// URL was listed as renamed from a name it had never held.
    ///
    /// Nothing when the plain name is free again, which it is once the row
    /// holding it is reclaimed: the suffix stays, because the URL a user
    /// has stays, but there is no longer anything to point at.
    #[serde(default)]
    pub collides_with: Option<String>,
    /// What the worktree has checked out now, when that is no longer the
    /// branch in `place` the URL was named for (requirements: URL の割り
    /// 当て).
    ///
    /// The daemon fills it in as it answers, by reading `HEAD` in each
    /// running server's worktree, so every client of the control API gets
    /// the warning and not only `jiyu ls` (#185). Nothing is polled: the
    /// daemon reads on request, at the same freshness the CLI had when it
    /// did the reading itself.
    ///
    /// Nothing when the branches agree — which a client cannot tell from a
    /// daemon too old to have read them, and does not need to: both mean
    /// there is nothing to show on the row.
    #[serde(default)]
    pub branch_now: Option<BranchNow>,
    /// This dev server's host check turned jiyu's name away, and nothing
    /// has got through since (requirements: フレームワーク互換).
    ///
    /// It belongs here rather than in `health`, which is the degradation
    /// table: that table is about parts of the machine jiyu set up, while
    /// this is one project's own setting, and it is fixed by editing that
    /// project rather than by any command jiyu can run. The daemon fills
    /// it in from what the proxy saw, so every client of the control API
    /// gets it, not only `jiyu ls` and `jiyu doctor`.
    #[serde(default)]
    pub rejected: Option<HostCheck>,
    /// This dev server refused a WebSocket handshake for jiyu's name, and
    /// none has succeeded since (requirements: フレームワーク互換).
    ///
    /// Beside `rejected` rather than inside it: the two are turned away by
    /// different settings and end on different events, and this one cannot
    /// say which framework did it. A daemon from before this field reports
    /// nothing.
    #[serde(default)]
    pub refused_upgrade: Option<UpgradeRefused>,
    pub place: Place,
    /// The process that has held the port longest, which for a dev server
    /// that reloads by forking is the reloader rather than the worker
    /// (#130).
    pub pid: u32,
    /// Every process listening on `port` for this server, `pid` among them,
    /// in numerical order.
    ///
    /// One server is one entry here however many processes hold its port —
    /// `uvicorn --reload` has two, gunicorn as many as it has workers — so
    /// a person reading the list sees one line. A client that acts on the
    /// processes themselves, rather than on the URL, reads them all from
    /// here. A daemon from before this field reports none.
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
