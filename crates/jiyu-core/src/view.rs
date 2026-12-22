//! What the daemon shows and reports, as the core decides it.
//!
//! Here rather than in `jiyu-api` because the core's step produces them,
//! and `jiyu-api` depends on `jiyu-core` (docs/design/README.md, コアの一歩).
//! `jiyu-api` re-exports every one, so the wire format is unchanged.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reserved {
    pub url: String,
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
    Assigned { url: String, first: bool },
    Stopped { url: String },
    Reclaimed { url: String },
    Problem { item: String, cause: String },
    Recovered { item: String },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Servers {
    pub running: Vec<RunningServer>,
    pub stopped: Vec<StoppedName>,
    pub excluded: Vec<ExcludedServer>,
    #[serde(default)]
    pub health: Vec<HealthStatus>,
    /// Here rather than in `health` for the same reason as
    /// [`RunningServer::rejected`]: a unified origin is one project's own
    /// setting, and what is wrong with it is fixed by editing that
    /// project's entry (ADR 0008).
    #[serde(default)]
    pub reserved: Vec<ReservedPort>,
    /// Projects with a dev server running whose config changed since it
    /// was approved, so what needs approval is off there (ADR 0016).
    #[serde(default)]
    pub reapprove: Vec<Reapprove>,
    /// Projects with a dev server running whose config was never approved
    /// and sets something approving it would turn on (ADR 0031).
    #[serde(default)]
    pub unapproved: Vec<Reapprove>,
    /// `None` while the URLs are not shared on the local network (ADR 0012).
    #[serde(default)]
    pub network: Option<Network>,
}

impl Servers {
    /// The health row for `item`, if the daemon reports one.
    pub fn health_of(&self, item: crate::health::Item) -> Option<&HealthStatus> {
        self.health.iter().find(|h| h.item == item.name())
    }
}

/// Where the shared names point, so that every UI can say the URLs are
/// shared and what changed under them (requirements: 同一ネットワークへの公開).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Network {
    /// This machine's addresses on the local network the names are
    /// announced with; empty while it is on none.
    pub addresses: Vec<String>,
    #[serde(default)]
    pub changed: Option<AddressChange>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddressChange {
    pub from: Vec<String>,
    /// Seconds since the Unix epoch.
    pub at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reapprove {
    pub root: String,
    pub file: String,
}

/// A port a project declared its unified origin on, and what jiyu could do
/// about it (ADR 0008; requirements: 予約ポート).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReservedPort {
    pub port: u16,
    pub project: String,
    pub standing: Standing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Standing {
    /// jiyu answers on it, on both loopbacks, until it stops.
    Held,
    /// Something else was already listening. jiyu does not take it: that
    /// would carry off the traffic of whatever is running there, which the
    /// requirements leave to an explicit `jiyu port --take`. The holder is
    /// `None` where it belongs to another user, whose sockets macOS says
    /// nothing about without privilege.
    Taken { by: Option<Holder> },
    /// Was taken, and nothing listens on it now. jiyu still does not hold
    /// it by itself: `jiyu port --take` does.
    Free,
    /// Another project declared the same number and holds it.
    Lost { to: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Holder {
    pub pid: u32,
    pub process_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthStatus {
    pub item: String,
    pub ok: bool,
    pub cause: Option<String>,
    pub fix: Option<String>,
    pub declined: bool,
    pub lost: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    pub worktree: Option<String>,
    pub repo: Option<String>,
    pub branch: Option<String>,
    pub dir: String,
}

impl Place {
    /// The directory the project's files are read from: the worktree, or
    /// the directory the server runs in outside one.
    pub fn root(&self) -> &str {
        self.worktree.as_deref().unwrap_or(&self.dir)
    }
}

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
    /// The URL another device on the local network opens this server at,
    /// while the URLs are shared (ADR 0012).
    #[serde(default)]
    pub network_url: Option<String>,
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

impl RunningServer {
    /// The name in `url`, without its scheme.
    pub fn host(&self) -> &str {
        self.url.strip_prefix("https://").unwrap_or(&self.url)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoppedName {
    pub url: String,
    pub place: Place,
    pub last_used: u64,
}

impl StoppedName {
    /// The name in `url`, without its scheme.
    pub fn host(&self) -> &str {
        self.url.strip_prefix("https://").unwrap_or(&self.url)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExcludedServer {
    pub pid: u32,
    pub port: u16,
    pub process_name: String,
    pub reason: String,
}

#[cfg(kani)]
mod verification {
    use super::*;
    use crate::health::Item;

    const URL: usize = 10;
    const ROWS: usize = 3;

    fn any_text() -> String {
        let bytes: [u8; URL] = kani::any();
        let len: usize = kani::any();
        kani::assume(len <= URL);
        let mut out = Vec::with_capacity(URL);
        for b in &bytes[..len] {
            kani::assume(b.is_ascii());
            out.push(*b);
        }
        String::from_utf8(out).unwrap()
    }

    fn any_url() -> String {
        let text = any_text();
        if kani::any() {
            let mut url = String::from("https://");
            url.push_str(&text);
            url
        } else {
            text
        }
    }

    fn place(worktree: Option<String>, dir: String) -> Place {
        Place {
            worktree,
            repo: None,
            branch: None,
            dir,
        }
    }

    fn stripped(url: &str, host: &str) {
        match url.strip_prefix("https://") {
            Some(rest) => assert!(host == rest),
            None => assert!(host == url),
        }
        assert!(url.ends_with(host));
        assert!(!url.starts_with("https://") || host.len() + "https://".len() == url.len());
    }

    #[kani::proof]
    #[kani::unwind(20)]
    fn host_strips_only_the_scheme() {
        let url = any_url();
        let running = RunningServer {
            url: url.clone(),
            collides_with: None,
            branch_now: None,
            rejected: None,
            refused_upgrade: None,
            network_url: None,
            place: place(None, String::new()),
            pid: 0,
            pids: Vec::new(),
            port: 0,
            process_name: String::new(),
        };
        stripped(&url, running.host());
        let stopped = StoppedName {
            url: url.clone(),
            place: place(None, String::new()),
            last_used: 0,
        };
        stripped(&url, stopped.host());
    }

    #[kani::proof]
    #[kani::unwind(3)]
    fn root_is_the_worktree_or_else_the_dir() {
        let worktree = if kani::any() {
            Some(String::from("w"))
        } else {
            None
        };
        let dir = String::from("d");
        let p = place(worktree.clone(), dir.clone());
        assert_eq!(p.root(), worktree.as_deref().unwrap_or(&dir));
    }

    fn any_item() -> Item {
        let i: usize = kani::any();
        kani::assume(i < Item::ALL.len());
        Item::ALL[i]
    }

    #[kani::proof]
    #[kani::unwind(17)]
    fn health_of_finds_the_first_row_of_the_item() {
        let len: usize = kani::any();
        kani::assume(len <= ROWS);
        let mut health = Vec::with_capacity(ROWS);
        for _ in 0..len {
            health.push(HealthStatus {
                item: any_item().name().to_owned(),
                ok: kani::any(),
                cause: None,
                fix: None,
                declined: kani::any(),
                lost: kani::any(),
            });
        }
        let mut servers = Servers::default();
        servers.health = health;
        let item = any_item();

        let found = servers.health_of(item);

        let first = servers.health.iter().position(|h| h.item == item.name());
        match (found, first) {
            (Some(row), Some(i)) => assert!(core::ptr::eq(row, &servers.health[i])),
            (None, None) => {}
            _ => panic!(),
        }
    }
}
