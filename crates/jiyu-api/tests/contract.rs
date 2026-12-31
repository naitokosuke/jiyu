use std::fmt::Debug;
use std::path::PathBuf;

use jiyu_api::{
    AddressChange, Approve, BranchNow, ChoiceChange, CorsReason, CorsRefusal, Event, ExcludedServer,
    HealthStatus, Holder, HostCheck, Log, Network, NotReserved, Place, PortChange, Reapprove, Reserve,
    Reserved, ReservedPort, RunningServer, Servers, Standing, Status, StoppedName, Take, Taking, TiedPort,
    UpgradeRefused, Usage, Whose,
};
use jiyu_core::approval::{Approval, Approvals, Project, Standing as Approved};
use jiyu_core::health::Item;
use jiyu_core::table::Process;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

fn pinned<T>(value: &T, expected: &Value)
where
    T: Serialize + DeserializeOwned + PartialEq + Debug,
{
    let written = serde_json::to_value(value).expect("the value serializes");
    assert_eq!(&written, expected, "the wire form of {value:?}");
    let read: T = serde_json::from_value(expected.clone()).expect("the pinned form reads");
    assert_eq!(&read, value, "the pinned form reads back as the value");
    let text = serde_json::to_string(value).expect("the value serializes to text");
    let again: T = serde_json::from_str(&text).expect("the text reads back");
    assert_eq!(&again, value, "the value survives a round trip through text");
}

fn reads<T: DeserializeOwned>(document: &Value) -> T {
    serde_json::from_value(document.clone())
        .unwrap_or_else(|err| panic!("an older document still reads: {err}\n{document:#}"))
}

fn place() -> Place {
    Place {
        worktree: Some("/src/shop".to_owned()),
        repo: Some("shop".to_owned()),
        branch: Some("main".to_owned()),
        dir: "/src/shop/web".to_owned(),
    }
}

fn place_json() -> Value {
    json!({
        "worktree": "/src/shop",
        "repo": "shop",
        "branch": "main",
        "dir": "/src/shop/web"
    })
}

fn holder() -> Holder {
    Holder {
        pid: 4242,
        process_name: "nginx".to_owned(),
    }
}

fn running() -> RunningServer {
    RunningServer {
        url: "https://main.shop-2.localhost".to_owned(),
        collides_with: Some("https://main.shop.localhost".to_owned()),
        branch_now: Some(BranchNow::Branch {
            name: "fix-cart".to_owned(),
        }),
        rejected: Some(HostCheck {
            framework: "Vite".to_owned(),
            file: "vite.config.ts".to_owned(),
            diff: "+ allowedHosts: ['.localhost']".to_owned(),
        }),
        refused_upgrade: Some(UpgradeRefused { status: 403 }),
        network_url: Some("https://main-shop.local".to_owned()),
        place: place(),
        pid: 100,
        pids: vec![100, 101],
        port: 5173,
        process_name: "node".to_owned(),
    }
}

fn running_json() -> Value {
    json!({
        "url": "https://main.shop-2.localhost",
        "collides_with": "https://main.shop.localhost",
        "branch_now": {"kind": "branch", "name": "fix-cart"},
        "rejected": {
            "framework": "Vite",
            "file": "vite.config.ts",
            "diff": "+ allowedHosts: ['.localhost']"
        },
        "refused_upgrade": {"status": 403},
        "network_url": "https://main-shop.local",
        "place": place_json(),
        "pid": 100,
        "pids": [100, 101],
        "port": 5173,
        "process_name": "node"
    })
}

fn full_servers() -> Servers {
    Servers {
        running: vec![running()],
        stopped: vec![StoppedName {
            url: "https://blog.localhost".to_owned(),
            place: Place {
                worktree: None,
                repo: None,
                branch: None,
                dir: "/tmp/blog".to_owned(),
            },
            last_used: 1_700_000_000,
        }],
        excluded: vec![
            ExcludedServer {
                pid: 7,
                port: 9229,
                process_name: "node".to_owned(),
                reason: "port 9229".to_owned(),
                whose: Whose::User,
            },
            ExcludedServer {
                pid: 8,
                port: 8481,
                process_name: "jiyu".to_owned(),
                reason: "the jiyu daemon itself".to_owned(),
                whose: Whose::Jiyu,
            },
            ExcludedServer {
                pid: 9,
                port: 5000,
                process_name: "ControlCenter".to_owned(),
                reason: "not started by a dev command".to_owned(),
                whose: Whose::System,
            },
        ],
        health: vec![HealthStatus {
            item: "trust".to_owned(),
            ok: false,
            cause: Some("the root CA is not trusted".to_owned()),
            fix: Some("jiyu trust".to_owned()),
            declined: false,
            lost: true,
        }],
        reserved: vec![
            ReservedPort {
                port: 3000,
                project: "shop".to_owned(),
                standing: Standing::Held,
            },
            ReservedPort {
                port: 3001,
                project: "blog".to_owned(),
                standing: Standing::Taken { by: Some(holder()) },
            },
            ReservedPort {
                port: 3002,
                project: "docs".to_owned(),
                standing: Standing::Taken { by: None },
            },
            ReservedPort {
                port: 3003,
                project: "wiki".to_owned(),
                standing: Standing::Free,
            },
            ReservedPort {
                port: 3000,
                project: "cart".to_owned(),
                standing: Standing::Lost {
                    to: "shop".to_owned(),
                },
            },
        ],
        reapprove: vec![Reapprove {
            root: "/src/shop".to_owned(),
            file: "/src/shop/jiyu.toml".to_owned(),
        }],
        unapproved: vec![Reapprove {
            root: "/src/blog".to_owned(),
            file: "/src/blog/jiyu.json".to_owned(),
        }],
        network: Some(Network {
            addresses: vec!["192.168.1.20".to_owned()],
            changed: Some(AddressChange {
                from: vec!["10.0.0.5".to_owned()],
                at: 1_700_000_100,
            }),
        }),
    }
}

fn full_servers_json() -> Value {
    json!({
        "running": [running_json()],
        "stopped": [{
            "url": "https://blog.localhost",
            "place": {"worktree": null, "repo": null, "branch": null, "dir": "/tmp/blog"},
            "last_used": 1_700_000_000
        }],
        "excluded": [
            {"pid": 7, "port": 9229, "process_name": "node", "reason": "port 9229", "whose": "user"},
            {"pid": 8, "port": 8481, "process_name": "jiyu", "reason": "the jiyu daemon itself", "whose": "jiyu"},
            {
                "pid": 9,
                "port": 5000,
                "process_name": "ControlCenter",
                "reason": "not started by a dev command",
                "whose": "system"
            }
        ],
        "health": [{
            "item": "trust",
            "ok": false,
            "cause": "the root CA is not trusted",
            "fix": "jiyu trust",
            "declined": false,
            "lost": true
        }],
        "reserved": [
            {"port": 3000, "project": "shop", "standing": {"kind": "held"}},
            {"port": 3001, "project": "blog",
             "standing": {"kind": "taken", "by": {"pid": 4242, "process_name": "nginx"}}},
            {"port": 3002, "project": "docs", "standing": {"kind": "taken", "by": null}},
            {"port": 3003, "project": "wiki", "standing": {"kind": "free"}},
            {"port": 3000, "project": "cart", "standing": {"kind": "lost", "to": "shop"}}
        ],
        "reapprove": [{"root": "/src/shop", "file": "/src/shop/jiyu.toml"}],
        "unapproved": [{"root": "/src/blog", "file": "/src/blog/jiyu.json"}],
        "network": {
            "addresses": ["192.168.1.20"],
            "changed": {"from": ["10.0.0.5"], "at": 1_700_000_100}
        }
    })
}

#[test]
fn the_paths_and_version_are_pinned() {
    assert_eq!(jiyu_api::API_VERSION, 1);
    let paths = [
        jiyu_api::STATUS_PATH,
        jiyu_api::SERVERS_PATH,
        jiyu_api::EVENTS_PATH,
        jiyu_api::PORTS_PATH,
        jiyu_api::CHOICES_PATH,
        jiyu_api::RESERVE_PATH,
        jiyu_api::APPROVALS_PATH,
        jiyu_api::LOG_PATH,
        jiyu_api::LOG_FOLLOW_PATH,
        jiyu_api::TAKE_PATH,
        jiyu_api::CORS_PATH,
    ];
    assert_eq!(
        paths,
        [
            "/v1/status",
            "/v1/servers",
            "/v1/events",
            "/v1/ports",
            "/v1/choices",
            "/v1/reserve",
            "/v1/approvals",
            "/v1/log",
            "/v1/log/follow",
            "/v1/reserved/take",
            "/v1/cors",
        ]
    );
}

#[test]
fn status_is_pinned() {
    let status = Status {
        daemon_version: "0.1.0".to_owned(),
        api_version: 1,
        usage: Some(Usage {
            uptime_seconds: 120.5,
            cpu_seconds: 1.25,
            resident_memory_bytes: 10_485_760,
            peak_memory_bytes: 20_971_520,
        }),
        pid: Some(321),
        browser_proxy: Some("127.0.0.1:8444".to_owned()),
    };
    pinned(
        &status,
        &json!({
            "daemon_version": "0.1.0",
            "api_version": 1,
            "usage": {
                "uptime_seconds": 120.5,
                "cpu_seconds": 1.25,
                "resident_memory_bytes": 10_485_760,
                "peak_memory_bytes": 20_971_520
            },
            "pid": 321,
            "browser_proxy": "127.0.0.1:8444"
        }),
    );
    pinned(
        &Status {
            daemon_version: "0.1.0".to_owned(),
            api_version: 1,
            usage: None,
            pid: None,
            browser_proxy: None,
        },
        &json!({
            "daemon_version": "0.1.0",
            "api_version": 1,
            "usage": null,
            "pid": null,
            "browser_proxy": null
        }),
    );
}

#[test]
fn a_status_from_an_older_daemon_still_reads() {
    let status: Status = reads(&json!({"daemon_version": "0.0.1", "api_version": 1}));
    assert_eq!(status.api_version, 1);
    assert_eq!(status.usage, None);
    assert_eq!(status.pid, None);
    assert_eq!(status.browser_proxy, None);

    let status: Status = reads(&json!({
        "daemon_version": "0.0.1",
        "api_version": 1,
        "usage": {"uptime_seconds": 1.0, "cpu_seconds": 0.5, "peak_memory_bytes": 9},
        "pid": 5
    }));
    let usage = status.usage.expect("the usage is read");
    assert_eq!(usage.resident_memory_bytes, 0);
    assert_eq!(usage.peak_memory_bytes, 9);
}

#[test]
fn a_status_from_a_newer_daemon_with_more_fields_still_reads() {
    let status: Status = reads(&json!({
        "daemon_version": "9.0.0",
        "api_version": 1,
        "binary_digest": "abc"
    }));
    assert_eq!(status.daemon_version, "9.0.0");
}

#[test]
fn servers_are_pinned_field_by_field() {
    pinned(&full_servers(), &full_servers_json());
}

#[test]
fn empty_servers_are_pinned() {
    pinned(
        &Servers::default(),
        &json!({
            "running": [],
            "stopped": [],
            "excluded": [],
            "health": [],
            "reserved": [],
            "reapprove": [],
            "unapproved": [],
            "network": null
        }),
    );
}

#[test]
fn a_running_server_with_nothing_optional_is_pinned() {
    let server = RunningServer {
        url: "https://shop.localhost".to_owned(),
        collides_with: None,
        branch_now: Some(BranchNow::Detached),
        rejected: None,
        refused_upgrade: None,
        network_url: None,
        place: place(),
        pid: 1,
        pids: Vec::new(),
        port: 3000,
        process_name: "ruby".to_owned(),
    };
    pinned(
        &server,
        &json!({
            "url": "https://shop.localhost",
            "collides_with": null,
            "branch_now": {"kind": "detached"},
            "rejected": null,
            "refused_upgrade": null,
            "network_url": null,
            "place": place_json(),
            "pid": 1,
            "pids": [],
            "port": 3000,
            "process_name": "ruby"
        }),
    );
}

#[test]
fn servers_from_an_older_daemon_still_read() {
    let servers: Servers = reads(&json!({
        "running": [{
            "url": "https://main.shop.localhost",
            "place": place_json(),
            "pid": 100,
            "port": 5173,
            "process_name": "node"
        }],
        "stopped": [],
        "excluded": [{"pid": 7, "port": 9229, "process_name": "node", "reason": "port 9229"}]
    }));
    assert_eq!(servers.excluded[0].whose, Whose::User);
    let server = &servers.running[0];
    assert_eq!(server.url, "https://main.shop.localhost");
    assert_eq!(server.collides_with, None);
    assert_eq!(server.branch_now, None);
    assert_eq!(server.rejected, None);
    assert_eq!(server.refused_upgrade, None);
    assert_eq!(server.network_url, None);
    assert!(server.pids.is_empty());
    assert!(servers.health.is_empty());
    assert!(servers.reserved.is_empty());
    assert!(servers.reapprove.is_empty());
    assert!(servers.unapproved.is_empty());
    assert_eq!(servers.network, None);

    let network: Network = reads(&json!({"addresses": []}));
    assert_eq!(network.changed, None);
}

#[test]
fn events_are_pinned() {
    let cases = [
        (
            Event::Assigned {
                url: "https://shop.localhost".to_owned(),
                first: true,
            },
            json!({"kind": "assigned", "url": "https://shop.localhost", "first": true}),
        ),
        (
            Event::Stopped {
                url: "https://shop.localhost".to_owned(),
            },
            json!({"kind": "stopped", "url": "https://shop.localhost"}),
        ),
        (
            Event::Reclaimed {
                url: "https://shop.localhost".to_owned(),
                why: None,
            },
            json!({"kind": "reclaimed", "url": "https://shop.localhost"}),
        ),
        (
            Event::Reclaimed {
                url: "https://shop.localhost".to_owned(),
                why: Some(jiyu_api::Reclaim::OverTheLimit),
            },
            json!({"kind": "reclaimed", "url": "https://shop.localhost", "why": "over_the_limit"}),
        ),
        (
            Event::Reclaimed {
                url: "https://shop.localhost".to_owned(),
                why: Some(jiyu_api::Reclaim::PlaceGone),
            },
            json!({"kind": "reclaimed", "url": "https://shop.localhost", "why": "place_gone"}),
        ),
        (
            Event::Problem {
                item: "trust".to_owned(),
                cause: "lost".to_owned(),
            },
            json!({"kind": "problem", "item": "trust", "cause": "lost"}),
        ),
        (
            Event::Recovered {
                item: "trust".to_owned(),
            },
            json!({"kind": "recovered", "item": "trust"}),
        ),
    ];
    for (event, expected) in &cases {
        pinned(event, expected);
    }
}

#[test]
fn port_changes_and_tied_ports_are_pinned() {
    pinned(
        &PortChange::Tie {
            port: 8080,
            dir: PathBuf::from("/src/api"),
        },
        &json!({"do": "tie", "port": 8080, "dir": "/src/api"}),
    );
    pinned(
        &PortChange::Untie { port: 8080 },
        &json!({"do": "untie", "port": 8080}),
    );
    pinned(
        &PortChange::UntieAll {
            dir: PathBuf::from("/src/api"),
        },
        &json!({"do": "untie_all", "dir": "/src/api"}),
    );
    pinned(
        &vec![TiedPort {
            port: 8080,
            dir: PathBuf::from("/src/api"),
        }],
        &json!([{"port": 8080, "dir": "/src/api"}]),
    );
}

#[test]
fn a_choice_change_is_pinned_with_every_item_spelled() {
    pinned(
        &ChoiceChange {
            items: Item::ALL.to_vec(),
            declined: true,
        },
        &json!({
            "items": [
                "trust",
                "standard-ports",
                "autostart",
                "notifications",
                "shell-hook",
                "name-resolution",
                "network",
                "interception"
            ],
            "declined": true
        }),
    );
}

#[test]
fn reserving_a_name_is_pinned() {
    pinned(
        &Reserve {
            process: Process {
                pid: 900,
                started_at: 1_700_000_000_123,
            },
            dir: PathBuf::from("/src/shop"),
            command: "pnpm dev".to_owned(),
        },
        &json!({
            "process": {"pid": 900, "started_at": 1_700_000_000_123_u64},
            "dir": "/src/shop",
            "command": "pnpm dev"
        }),
    );
    pinned(
        &Reserved {
            url: "https://main.shop.localhost".to_owned(),
            host: "main.shop.localhost".to_owned(),
        },
        &json!({"url": "https://main.shop.localhost", "host": "main.shop.localhost"}),
    );
    pinned(&NotReserved::NoStandardPorts, &json!("no_standard_ports"));
    pinned(&NotReserved::TableFull, &json!("table_full"));
}

fn project() -> Project {
    Project {
        root: PathBuf::from("/src/shop"),
        repository: Some(PathBuf::from("/src/shop/.git")),
        digest: "ab12".to_owned(),
    }
}

fn project_json() -> Value {
    json!({"root": "/src/shop", "repository": "/src/shop/.git", "digest": "ab12"})
}

#[test]
fn approving_is_pinned() {
    pinned(
        &Approve {
            project: project(),
            rewritten_from: Some("cd34".to_owned()),
        },
        &json!({"project": project_json(), "rewritten_from": "cd34"}),
    );
    pinned(
        &Approve {
            project: Project {
                repository: None,
                ..project()
            },
            rewritten_from: None,
        },
        &json!({
            "project": {"root": "/src/shop", "repository": null, "digest": "ab12"},
            "rewritten_from": null
        }),
    );
    let older: Approve = reads(&json!({"project": project_json()}));
    assert_eq!(older.rewritten_from, None);

    pinned(&Approved::Approved, &json!("approved"));
    pinned(&Approved::Changed, &json!("changed"));
    pinned(&Approved::Unapproved, &json!("unapproved"));
}

#[test]
fn the_approvals_answer_is_pinned() {
    pinned(
        &Approvals {
            approvals: vec![Approval {
                project: project(),
                at: 1_700_000_000,
            }],
        },
        &json!({"approvals": [{"project": project_json(), "at": 1_700_000_000}]}),
    );
}

#[test]
fn taking_a_port_is_pinned() {
    pinned(
        &Take {
            port: 3000,
            stop: Some(4242),
        },
        &json!({"port": 3000, "stop": 4242}),
    );
    pinned(
        &Take {
            port: 3000,
            stop: None,
        },
        &json!({"port": 3000, "stop": null}),
    );
    pinned(&Taking::Held, &json!({"kind": "held"}));
    pinned(
        &Taking::InUse { by: Some(holder()) },
        &json!({"kind": "in_use", "by": {"pid": 4242, "process_name": "nginx"}}),
    );
    pinned(
        &Taking::InUse { by: None },
        &json!({"kind": "in_use", "by": null}),
    );
    pinned(&Taking::Undeclared, &json!({"kind": "undeclared"}));
}

#[test]
fn the_log_is_pinned() {
    pinned(
        &Log {
            path: Some("/state/jiyu/daemon.log".to_owned()),
            lines: vec!["one".to_owned(), "two".to_owned()],
            previous: Some("/state/jiyu/daemon.log.1".to_owned()),
            end: Some(8),
        },
        &json!({
            "path": "/state/jiyu/daemon.log",
            "lines": ["one", "two"],
            "previous": "/state/jiyu/daemon.log.1",
            "end": 8
        }),
    );
    pinned(
        &Log {
            path: None,
            lines: Vec::new(),
            previous: None,
            end: None,
        },
        &json!({"path": null, "lines": [], "previous": null, "end": null}),
    );
}

#[test]
fn cors_refusals_are_pinned() {
    let reasons = [
        (CorsReason::PreflightStatus, "preflight_status"),
        (CorsReason::NoAllowedOrigin, "no_allowed_origin"),
        (CorsReason::OtherOrigin, "other_origin"),
        (CorsReason::Wildcard, "wildcard"),
        (CorsReason::NoCredentials, "no_credentials"),
        (CorsReason::SeveralOrigins, "several_origins"),
    ];
    for (reason, spelled) in reasons {
        pinned(&reason, &json!(spelled));
    }
    let refusal = CorsRefusal {
        project: "shop".to_owned(),
        api: "api.example.com".to_owned(),
        host: "main.shop.localhost".to_owned(),
        path: "/cart".to_owned(),
        method: "POST".to_owned(),
        origin: "https://main.shop.localhost".to_owned(),
        status: 200,
        preflight: true,
        reason: CorsReason::OtherOrigin,
        allowed: vec!["http://localhost:3000".to_owned()],
        intercepted: true,
    };
    pinned(
        &vec![refusal],
        &json!([{
            "project": "shop",
            "api": "api.example.com",
            "host": "main.shop.localhost",
            "path": "/cart",
            "method": "POST",
            "origin": "https://main.shop.localhost",
            "status": 200,
            "preflight": true,
            "reason": "other_origin",
            "allowed": ["http://localhost:3000"],
            "intercepted": true
        }]),
    );
    let older: CorsRefusal = reads(&json!({
        "project": "shop",
        "api": "/api",
        "host": "main.shop.localhost",
        "path": "/api/cart",
        "method": "GET",
        "origin": "https://main.shop.localhost",
        "status": 500,
        "preflight": false,
        "reason": "preflight_status",
        "allowed": []
    }));
    assert!(!older.intercepted);
}
