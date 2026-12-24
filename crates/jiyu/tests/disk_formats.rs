use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;
use std::path::{Path, PathBuf};

use jiyu::choices::Choices;
use jiyu::store::{Store, read_json_or_default, write_json};
use jiyu_core::approval::{Approval, Approvals, Project, Standing};
use jiyu_core::cors::Notified;
use jiyu_core::health::{History, Item};
use jiyu_core::ports::{Entry as TiedEntry, Ports};
use jiyu_core::table::{Entry, Key, Place, Process, Record, Slot};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

fn on_disk(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).expect("the file was written")).expect("the file is JSON")
}

fn written_as<T>(value: &T, expected: &Value)
where
    T: Serialize + DeserializeOwned + Default + PartialEq + Debug,
{
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jiyu/file.json");
    write_json(&path, value).unwrap();
    assert_eq!(&on_disk(&path), expected, "the file written for {value:?}");
    let read: T = read_json_or_default(&path);
    assert_eq!(&read, value, "the file reads back as what was written");
    let pinned: T = serde_json::from_value(expected.clone()).expect("the pinned form reads");
    assert_eq!(&pinned, value);
}

fn reads<T: DeserializeOwned>(document: &Value) -> T {
    serde_json::from_value(document.clone())
        .unwrap_or_else(|err| panic!("an older file still reads: {err}\n{document:#}"))
}

fn name(labels: &[&str]) -> jiyu_core::name::Name {
    serde_json::from_value(json!(labels)).unwrap()
}

fn record(slot: Slot) -> Record {
    Record {
        key: Key {
            place: Place {
                worktree: Some(PathBuf::from("/src/shop")),
                branch: Some("main".to_owned()),
                dir: PathBuf::from("/src/shop/web"),
            },
            slot,
        },
        entry: Entry {
            base: name(&["main", "shop"]),
            name: name(&["main-2", "shop"]),
            running: true,
            last_used: 1_700_000_000,
            processes: vec![
                Process {
                    pid: 100,
                    started_at: 1_699_999_000,
                },
                Process {
                    pid: 101,
                    started_at: 1_699_999_001,
                },
            ]
            .into(),
            run: Some("pnpm dev".to_owned()),
            device: Some(16_777_220),
        },
    }
}

fn bare_record() -> Record {
    Record {
        key: Key {
            place: Place {
                worktree: None,
                branch: None,
                dir: PathBuf::from("/tmp/site"),
            },
            slot: Slot::Nth(0),
        },
        entry: Entry {
            base: name(&["site"]),
            name: name(&["site"]),
            running: false,
            last_used: 7,
            processes: Vec::new().into(),
            run: None,
            device: None,
        },
    }
}

#[test]
fn the_assignments_file_is_pinned() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jiyu/assignments.json");
    let store = Store::new(path.clone());
    let mut held = record(Slot::Run(Process {
        pid: 900,
        started_at: 1_699_999_900,
    }));
    held.entry.name = name(&["main-3", "shop"]);
    let records = vec![record(Slot::Port(5173)), bare_record(), held];
    store.save(records.clone()).unwrap();

    let full_entry = json!({
        "base": ["main", "shop"],
        "name": ["main-2", "shop"],
        "running": true,
        "last_used": 1_700_000_000,
        "processes": [
            {"pid": 100, "started_at": 1_699_999_000},
            {"pid": 101, "started_at": 1_699_999_001}
        ],
        "run": "pnpm dev",
        "device": 16_777_220
    });
    let mut held_entry = full_entry.clone();
    held_entry["name"] = json!(["main-3", "shop"]);
    assert_eq!(
        on_disk(&path),
        json!({
            "version": 2,
            "records": [
                {
                    "key": {
                        "worktree": "/src/shop",
                        "branch": "main",
                        "dir": "/src/shop/web",
                        "slot": {"port": 5173}
                    },
                    "entry": full_entry
                },
                {
                    "key": {"worktree": null, "branch": null, "dir": "/tmp/site", "slot": {"nth": 0}},
                    "entry": {"base": ["site"], "name": ["site"], "running": false, "last_used": 7}
                },
                {
                    "key": {
                        "worktree": "/src/shop",
                        "branch": "main",
                        "dir": "/src/shop/web",
                        "slot": {"run": {"pid": 900, "started_at": 1_699_999_900}}
                    },
                    "entry": held_entry
                }
            ]
        })
    );
    assert_eq!(store.load().unwrap().records(), records);
}

#[test]
fn assignments_written_before_the_device_was_recorded_still_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jiyu/assignments.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let document = json!({
        "version": 2,
        "records": [{
            "key": {"worktree": "/src/shop", "branch": "main", "dir": "/src/shop", "slot": {"port": 8932}},
            "entry": {
                "base": ["main", "shop"],
                "name": ["main", "shop"],
                "running": true,
                "last_used": 7,
                "processes": [{"pid": 100, "started_at": 5}],
                "run": "pnpm dev"
            }
        }]
    });
    std::fs::write(&path, document.to_string()).unwrap();

    let table = Store::new(path.clone()).load().unwrap();
    let (key, entry) = table.iter().next().expect("the name survived");
    assert_eq!(key.slot, Slot::Port(8932));
    assert_eq!(entry.name.host("localhost"), "main.shop.localhost");
    assert_eq!(
        entry.processes.iter().collect::<Vec<_>>(),
        [Process {
            pid: 100,
            started_at: 5
        }]
    );
    assert_eq!(entry.run.as_deref(), Some("pnpm dev"));
    assert_eq!(entry.device, None);
    assert!(!path.with_extension("json.unreadable").exists());
}

#[test]
fn the_choices_file_is_pinned() {
    let choices = Choices {
        declined: BTreeSet::from([Item::Notifications, Item::Trust, Item::ShellHook]),
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jiyu/choices.json");
    write_json(&path, &choices).unwrap();
    assert_eq!(
        on_disk(&path),
        json!({"declined": ["trust", "notifications", "shell-hook"]})
    );
    let read: Choices = read_json_or_default(&path);
    assert_eq!(read.declined, choices.declined);
    let empty: Choices = reads(&json!({"declined": []}));
    assert!(empty.declined.is_empty());
}

#[test]
fn the_choices_written_by_the_first_jiyu_still_read() {
    let first: Choices = reads(&json!({"declined": ["trust", "standard-ports", "autostart"]}));
    assert_eq!(
        first.declined,
        BTreeSet::from([Item::Trust, Item::StandardPorts, Item::Autostart])
    );
}

#[test]
fn the_health_history_file_is_pinned() {
    let history = BTreeMap::from([
        (
            Item::Trust,
            History {
                was_ok: true,
                notified: false,
            },
        ),
        (
            Item::Interception,
            History {
                was_ok: false,
                notified: true,
            },
        ),
        (
            Item::NameResolution,
            History {
                was_ok: true,
                notified: true,
            },
        ),
    ]);
    written_as(
        &history,
        &json!({
            "trust": {"was_ok": true, "notified": false},
            "name-resolution": {"was_ok": true, "notified": true},
            "interception": {"was_ok": false, "notified": true}
        }),
    );
    let first: BTreeMap<Item, History> = reads(&json!({
        "trust": {"was_ok": true, "notified": false},
        "standard-ports": {"was_ok": false, "notified": false},
        "autostart": {"was_ok": true, "notified": true}
    }));
    assert_eq!(first.len(), 3);
}

fn project() -> Project {
    Project {
        root: PathBuf::from("/src/shop"),
        repository: Some(PathBuf::from("/src/shop/.git")),
        digest: "ab12".to_owned(),
    }
}

#[test]
fn the_approvals_file_is_pinned() {
    written_as(
        &Approvals {
            approvals: vec![
                Approval {
                    project: project(),
                    at: 1_700_000_000,
                },
                Approval {
                    project: Project {
                        root: PathBuf::from("/tmp/site"),
                        repository: None,
                        digest: "cd34".to_owned(),
                    },
                    at: 1_700_000_001,
                },
            ],
        },
        &json!({
            "approvals": [
                {
                    "project": {"root": "/src/shop", "repository": "/src/shop/.git", "digest": "ab12"},
                    "at": 1_700_000_000
                },
                {
                    "project": {"root": "/tmp/site", "repository": null, "digest": "cd34"},
                    "at": 1_700_000_001
                }
            ]
        }),
    );
    written_as(&Approvals::default(), &json!({"approvals": []}));
    let empty: Approvals = reads(&json!({}));
    assert!(empty.approvals.is_empty());
}

#[tokio::test]
async fn the_approvals_the_cli_writes_without_a_daemon_are_pinned() {
    let dir = tempfile::tempdir().unwrap();
    let record = dir.path().join("data/approvals.json");
    let change = jiyu_api::Approve {
        project: project(),
        rewritten_from: None,
    };
    let standing = jiyu::approval::approve_at(&dir.path().join("no-daemon.sock"), &record, &change)
        .await
        .unwrap();
    assert_eq!(standing, Standing::Approved);
    let written = on_disk(&record);
    let at = written["approvals"][0]["at"]
        .as_u64()
        .expect("an approval has a time");
    assert_eq!(
        written,
        json!({
            "approvals": [{
                "project": {"root": "/src/shop", "repository": "/src/shop/.git", "digest": "ab12"},
                "at": at
            }]
        })
    );
    assert!(jiyu::approval::load_from(&record).approves(&project()));
}

#[test]
fn the_tied_ports_file_is_pinned() {
    written_as(
        &Ports {
            ports: vec![
                TiedEntry {
                    port: 3000,
                    dir: PathBuf::from("/src/api"),
                },
                TiedEntry {
                    port: 8080,
                    dir: PathBuf::from("/src/docker"),
                },
            ],
        },
        &json!({"ports": [{"port": 3000, "dir": "/src/api"}, {"port": 8080, "dir": "/src/docker"}]}),
    );
    written_as(&Ports::default(), &json!({"ports": []}));
    let empty: Ports = reads(&json!({}));
    assert!(empty.ports.is_empty());
}

#[test]
fn the_cors_notified_file_is_pinned() {
    written_as(
        &Notified {
            told: vec![
                ("shop".to_owned(), "api.example.com".to_owned()),
                ("shop".to_owned(), "/api".to_owned()),
            ],
        },
        &json!({"told": [["shop", "api.example.com"], ["shop", "/api"]]}),
    );
    written_as(&Notified::default(), &json!({"told": []}));
    let empty: Notified = reads(&json!({}));
    assert!(empty.told.is_empty());
}
