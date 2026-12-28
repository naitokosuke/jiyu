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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotReserved {
    NoStandardPorts,
    TableFull,
}

impl std::fmt::Display for NotReserved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoStandardPorts => f.write_str("jiyu does not have ports 80 and 443"),
            Self::TableFull => crate::table::Full.fmt(f),
        }
    }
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
    Assigned {
        url: String,
        first: bool,
    },
    Stopped {
        url: String,
    },
    Reclaimed {
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        why: Option<Reclaim>,
    },
    Problem {
        item: String,
        cause: String,
    },
    Recovered {
        item: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reclaim {
    PlaceGone,
    OverTheLimit,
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
    Taken {
        by: Option<Holder>,
    },
    /// Was taken, and nothing listens on it now. jiyu still does not hold
    /// it by itself: `jiyu port --take` does.
    Free,
    Lost {
        to: String,
    },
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
    #[serde(default)]
    pub whose: Whose,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Whose {
    #[default]
    User,
    Jiyu,
    System,
}

#[cfg(kani)]
mod verification {
    use super::*;

    fn place(worktree: Option<String>, dir: String) -> Place {
        Place {
            worktree,
            repo: None,
            branch: None,
            dir,
        }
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
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::health::Item;

    fn place(worktree: Option<&str>) -> Place {
        Place {
            worktree: worktree.map(str::to_owned),
            repo: Some("shop".to_owned()),
            branch: Some("main".to_owned()),
            dir: "/src/shop/web".to_owned(),
        }
    }

    #[test]
    fn a_servers_body_from_an_older_daemon_reads_with_the_later_fields_empty() {
        let body = json!({
            "running": [{
                "url": "https://main.shop.localhost",
                "place": { "worktree": "/src/shop", "repo": "shop", "branch": "main", "dir": "/src/shop" },
                "pid": 42,
                "port": 5173,
                "process_name": "node"
            }],
            "stopped": [],
            "excluded": []
        });
        let servers: Servers = serde_json::from_value(body).unwrap();
        assert!(servers.health.is_empty());
        assert!(servers.reserved.is_empty());
        assert!(servers.reapprove.is_empty());
        assert!(servers.unapproved.is_empty());
        assert_eq!(servers.network, None);
        let running = &servers.running[0];
        assert_eq!(running.collides_with, None);
        assert_eq!(running.branch_now, None);
        assert_eq!(running.rejected, None);
        assert_eq!(running.refused_upgrade, None);
        assert_eq!(running.network_url, None);
        assert!(running.pids.is_empty());

        let network: Network = serde_json::from_value(json!({ "addresses": ["192.168.1.5"] })).unwrap();
        assert_eq!(network.changed, None);
    }

    #[test]
    fn a_health_row_is_found_by_the_items_name() {
        let row = HealthStatus {
            item: Item::Network.name().to_owned(),
            ok: true,
            cause: None,
            fix: None,
            declined: false,
            lost: false,
        };
        let servers = Servers {
            health: vec![row.clone()],
            ..Servers::default()
        };
        assert_eq!(servers.health_of(Item::Network), Some(&row));
        assert_eq!(servers.health_of(Item::Trust), None);
    }

    #[test]
    fn a_projects_root_is_its_worktree_and_otherwise_its_directory() {
        assert_eq!(place(Some("/src/shop")).root(), "/src/shop");
        assert_eq!(place(None).root(), "/src/shop/web");
    }

    #[test]
    fn a_host_is_the_url_without_its_https_scheme_only() {
        let running = |url: &str| RunningServer {
            url: url.to_owned(),
            collides_with: None,
            branch_now: None,
            rejected: None,
            refused_upgrade: None,
            network_url: None,
            place: place(None),
            pid: 1,
            pids: Vec::new(),
            port: 5173,
            process_name: "node".to_owned(),
        };
        assert_eq!(
            running("https://main.shop.localhost").host(),
            "main.shop.localhost"
        );
        assert_eq!(
            running("http://main.shop.localhost").host(),
            "http://main.shop.localhost"
        );
        let stopped = |url: &str| StoppedName {
            url: url.to_owned(),
            place: place(None),
            last_used: 0,
        };
        assert_eq!(stopped("https://old.shop.localhost").host(), "old.shop.localhost");
        assert_eq!(stopped("old.shop.localhost").host(), "old.shop.localhost");
    }

    #[test]
    fn the_wire_tags_are_snake_case() {
        assert_eq!(
            serde_json::to_value(Standing::Taken { by: None }).unwrap(),
            json!({ "kind": "taken", "by": null })
        );
        assert_eq!(
            serde_json::to_value(Standing::Held).unwrap(),
            json!({ "kind": "held" })
        );
        assert_eq!(
            serde_json::to_value(Event::Assigned {
                url: "https://a.localhost".to_owned(),
                first: true
            })
            .unwrap(),
            json!({ "kind": "assigned", "url": "https://a.localhost", "first": true })
        );
        assert_eq!(
            serde_json::to_value(BranchNow::Detached).unwrap(),
            json!({ "kind": "detached" })
        );
        assert_eq!(
            serde_json::to_value(PortChange::UntieAll {
                dir: "/src/shop".into()
            })
            .unwrap(),
            json!({ "do": "untie_all", "dir": "/src/shop" })
        );
        let read: PortChange = serde_json::from_value(json!({ "do": "untie", "port": 3000 })).unwrap();
        assert_eq!(read, PortChange::Untie { port: 3000 });
    }
}
