//! The name table's promise, tried over sequences of operations on the
//! real types (docs/design/README.md, 検証の方針): paths for places, labels
//! for names, and command lines for runs. The proofs in `table.rs` cover
//! every three-row table of bytes; this covers the string collisions and
//! the registry above the table, which the proofs do not reach.
//!
//! Every property here is one of ADR 0017's 不変条件, checked after each
//! step of a generated sequence, and the sequences always include the
//! empty operation and the repeated one.

use std::collections::BTreeMap;
use std::path::PathBuf;

use jiyu_core::devcmd;
use jiyu_core::name::{Name, Origin};
use jiyu_core::registry::{Behind, Registry};
use jiyu_core::server::{Placement, Scheme, ServerId, Upstream};
use jiyu_core::table::{Key, Place, Process, Slot, Table};
use proptest::prelude::*;

/// Branches chosen so that some bases collide as names: `release-2` with
/// no suffix is `release` with the suffix `2`.
const BRANCHES: [&str; 4] = ["main", "fix/cart", "release", "release-2"];
const WORKTREES: [&str; 2] = ["/src/shop", "/work/shop"];
const SUBDIRS: [Option<&str>; 2] = [None, Some("api")];
const PORTS: [u16; 3] = [3000, 5173, 8001];
const COMMANDS: [&str; 4] = [
    "pnpm dev",
    "pnpm dev --port=8001",
    "php artisan serve",
    "python -m http.server 8000",
];

fn place(worktree: usize, branch: usize, subdir: usize) -> Place {
    let root = PathBuf::from(WORKTREES[worktree]);
    Place {
        worktree: Some(root.clone()),
        branch: Some(BRANCHES[branch].to_owned()),
        dir: match SUBDIRS[subdir] {
            Some(sub) => root.join("apps").join(sub),
            None => root,
        },
    }
}

fn origin(branch: usize, subdir: usize) -> Origin {
    Origin::Git {
        repo: "shop".to_owned(),
        branch: Some(BRANCHES[branch].to_owned()),
        worktree_dir: "shop".to_owned(),
        subdir: SUBDIRS[subdir].map(str::to_owned),
    }
}

fn placement(worktree: usize, branch: usize, subdir: usize) -> Placement {
    let place = place(worktree, branch, subdir);
    Placement {
        worktree: place.worktree,
        branch: place.branch,
        dir: place.dir,
        origin: origin(branch, subdir),
        device: None,
    }
}

fn process(n: u8) -> Process {
    Process {
        pid: u32::from(n) + 100,
        started_at: u64::from(n) * 1000,
    }
}

fn upstream(port: u16) -> Upstream {
    Upstream {
        addr: ([127, 0, 0, 1], port).into(),
        scheme: Scheme::Http,
    }
}

#[derive(Clone, Debug)]
enum TableOp {
    Assign {
        worktree: usize,
        branch: usize,
        subdir: usize,
        port: usize,
        process: Option<u8>,
    },
    Reserve {
        worktree: usize,
        branch: usize,
        subdir: usize,
        mark: u8,
        command: usize,
    },
    Stop(usize),
    Release(usize, u8),
    Rekey(usize, usize),
    ReclaimBranch(usize),
    ForgetEnded(u8),
    StopAll,
    RoundTrip,
    Nothing,
}

fn table_op() -> impl Strategy<Value = TableOp> {
    prop_oneof![
        (
            0..2usize,
            0..4usize,
            0..2usize,
            0..3usize,
            proptest::option::of(0..6u8)
        )
            .prop_map(|(worktree, branch, subdir, port, process)| TableOp::Assign {
                worktree,
                branch,
                subdir,
                port,
                process,
            }),
        (0..2usize, 0..4usize, 0..2usize, 0..6u8, 0..4usize).prop_map(
            |(worktree, branch, subdir, mark, command)| TableOp::Reserve {
                worktree,
                branch,
                subdir,
                mark,
                command,
            }
        ),
        (0..8usize).prop_map(TableOp::Stop),
        (0..8usize, 0..6u8).prop_map(|(row, p)| TableOp::Release(row, p)),
        (0..8usize, 0..3usize).prop_map(|(row, port)| TableOp::Rekey(row, port)),
        (0..4usize).prop_map(TableOp::ReclaimBranch),
        (0..6u8).prop_map(TableOp::ForgetEnded),
        Just(TableOp::StopAll),
        Just(TableOp::RoundTrip),
        Just(TableOp::Nothing),
    ]
}

/// The key of the `n`th row, in the order the table lists them, so that an
/// operation can name a row that exists.
fn nth_key(table: &Table, n: usize) -> Option<Key> {
    table.iter().map(|(key, _)| key.clone()).nth(n)
}

fn key_with_port(place: Place, port: u16) -> Key {
    Key {
        place,
        slot: Slot::Port(port),
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

    /// Every operation keeps the invariant and the names of the rows it
    /// leaves in place; a key that had a name gets it again; a reserved
    /// name is never one another row has.
    #[test]
    fn the_table_keeps_its_promise(ops in proptest::collection::vec(table_op(), 0..40)) {
        let mut table: Table = Table::new();
        let mut now = 0u64;
        for op in ops {
            now += 1;
            let before = table.clone();
            match op {
                TableOp::Assign { worktree, branch, subdir, port, process } => {
                    let key = key_with_port(place(worktree, branch, subdir), PORTS[port]);
                    let had = before.get(&key).map(|entry| entry.name.clone());
                    let assigned = table
                        .assign(key.clone(), &origin(branch, subdir).base_name(), process.map(self::process), now)
                        .expect("five hundred rows do not fill in forty steps");
                    match had {
                        Some(name) => {
                            prop_assert!(!assigned.first, "再現: a key that had a name is not new");
                            prop_assert_eq!(&assigned.name, &name, "再現: it gets the name it had");
                        }
                        None => prop_assert!(assigned.first),
                    }
                    prop_assert!(table.get(&key).is_some_and(|entry| entry.running));
                }
                TableOp::Reserve { worktree, branch, subdir, mark, command } => {
                    let key = Key { place: place(worktree, branch, subdir), slot: Slot::Run(self::process(mark)) };
                    let reserved = table
                        .reserve(&key, &origin(branch, subdir).base_name(), COMMANDS[command].to_owned(), now)
                        .expect("room");
                    prop_assert!(
                        before.iter().all(|(other, entry)| other == &key || entry.name != reserved.name),
                        "予約は既存の名前を奪わない"
                    );
                }
                TableOp::Stop(n) => {
                    if let Some(key) = nth_key(&table, n) {
                        table.stop(&key, now);
                        prop_assert!(!table.get(&key).unwrap().running);
                    }
                }
                TableOp::Release(n, p) => {
                    if let Some(key) = nth_key(&table, n) {
                        table.release(&key, self::process(p));
                        prop_assert!(!table.get(&key).unwrap().processes.contains(self::process(p)));
                    }
                }
                TableOp::Rekey(n, port) => {
                    if let Some(from) = nth_key(&table, n) {
                        let to = key_with_port(from.place.clone(), PORTS[port]);
                        let name = table.get(&from).unwrap().name.clone();
                        let taken = table.get(&to).is_some();
                        table.rekey(&from, to.clone());
                        if !taken {
                            prop_assert_eq!(&table.get(&to).unwrap().name, &name, "行の名前は変わらない");
                        }
                    }
                }
                TableOp::ReclaimBranch(branch) => {
                    let reclaimed = table.reclaim(|key| key.place.branch.as_deref() == Some(BRANCHES[branch]));
                    prop_assert!(reclaimed.iter().all(|r| r.key.place.branch.as_deref() == Some(BRANCHES[branch])));
                    prop_assert!(table.iter().all(|(key, _)| key.place.branch.as_deref() != Some(BRANCHES[branch])));
                }
                TableOp::ForgetEnded(p) => {
                    table.forget_ended(|process| process != self::process(p));
                    prop_assert!(table.iter().all(|(_, entry)| !entry.processes.contains(self::process(p))));
                }
                TableOp::StopAll => {
                    table.stop_all();
                    prop_assert!(table.iter().all(|(_, entry)| !entry.running));
                }
                TableOp::RoundTrip => {
                    let restored: Table = Table::from_records(table.records());
                    prop_assert_eq!(restored.records(), table.records(), "永続化の往復");
                }
                TableOp::Nothing => {}
            }
            prop_assert!(table.invariant(), "不変条件 after {:?}", op);
            for (key, entry) in before.iter() {
                if let Some(now_entry) = table.get(key) {
                    prop_assert_eq!(&now_entry.name, &entry.name, "行の名前は変わらない: {:?}", key);
                }
            }
            prop_assert!(table.len() <= table.capacity(), "上限");
        }
    }
}

#[derive(Clone, Debug)]
enum RegistryOp {
    Up {
        pid: u8,
        port: usize,
        worktree: usize,
        branch: usize,
        subdir: usize,
        mark: Option<u8>,
    },
    Down(u8, usize),
    Reserve {
        mark: u8,
        command: usize,
        worktree: usize,
        branch: usize,
        subdir: usize,
    },
    SweepReserved,
    Restart,
    Nothing,
}

fn registry_op() -> impl Strategy<Value = RegistryOp> {
    prop_oneof![
        3 => (0..6u8, 0..3usize, 0..2usize, 0..4usize, 0..2usize, proptest::option::of(0..6u8)).prop_map(
            |(pid, port, worktree, branch, subdir, mark)| RegistryOp::Up {
                pid,
                port,
                worktree,
                branch,
                subdir,
                mark,
            }
        ),
        2 => (0..6u8, 0..3usize).prop_map(|(pid, port)| RegistryOp::Down(pid, port)),
        2 => (0..6u8, 0..4usize, 0..2usize, 0..4usize, 0..2usize).prop_map(
            |(mark, command, worktree, branch, subdir)| RegistryOp::Reserve {
                mark,
                command,
                worktree,
                branch,
                subdir,
            }
        ),
        1 => Just(RegistryOp::SweepReserved),
        1 => Just(RegistryOp::Restart),
        1 => Just(RegistryOp::Nothing),
    ]
}

/// What the test remembers about each running server: enough to bring it
/// back after a daemon restart exactly as it was.
#[derive(Clone, Debug)]
struct Live {
    process: Process,
    placement: (usize, usize, usize),
    name: Name,
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

    /// Over the registry: a server that comes back to its place and port is
    /// not renamed; a daemon restart renames nothing that is still running
    /// and announces nothing; a run is never told a name another row is
    /// answering on unless that row ran this very command here.
    #[test]
    fn the_registry_keeps_its_promise(ops in proptest::collection::vec(registry_op(), 0..40)) {
        let mut registry = Registry::new(Table::new());
        let mut live: BTreeMap<ServerId, Live> = BTreeMap::new();
        let mut now = 0u64;
        for op in ops {
            now += 1;
            let before = registry.table().clone();
            match op {
                RegistryOp::Up { pid, port, worktree, branch, subdir, mark } => {
                    let id = ServerId { pid: u32::from(pid) + 100, port: PORTS[port] };
                    let process = self::process(pid);
                    let key = key_with_port(place(worktree, branch, subdir), PORTS[port]);
                    let had = before.get(&key).map(|entry| entry.name.clone());
                    let up = registry
                        .up(
                            id,
                            Behind { process: Some(process), run: mark.map(self::process) },
                            placement(worktree, branch, subdir),
                            upstream(PORTS[port]),
                            "node".to_owned(),
                            now,
                        )
                        .expect("room");
                    if let Some(name) = had
                        && !live.contains_key(&id)
                    {
                        prop_assert_eq!(&up.assigned.name, &name, "再現: the place and port had this name");
                        prop_assert!(!up.assigned.first);
                    }
                    live.entry(id).or_insert(Live {
                        process,
                        placement: (worktree, branch, subdir),
                        name: up.assigned.name.clone(),
                    });
                }
                RegistryOp::Down(pid, port) => {
                    let id = ServerId { pid: u32::from(pid) + 100, port: PORTS[port] };
                    let stopped = registry.down(id, now);
                    prop_assert_eq!(stopped.is_some(), live.remove(&id).is_some());
                }
                RegistryOp::Reserve { mark, command, worktree, branch, subdir } => {
                    let command = COMMANDS[command];
                    let here = place(worktree, branch, subdir);
                    let told = registry
                        .reserve(self::process(mark), command.to_owned(), placement(worktree, branch, subdir), now)
                        .expect("room");
                    let id = devcmd::identity(command);
                    // The name is this run's own row, made by an earlier
                    // reservation under the same mark; or a row this place's
                    // same command answered on before; or new.
                    prop_assert!(
                        before.iter().all(|(key, entry)| {
                            entry.name != told.name
                                || key.slot == Slot::Run(self::process(mark))
                                || (key.place == here
                                    && entry.run.as_deref().is_some_and(|last| devcmd::identity(last) == id))
                        }),
                        "予約は既存の名前を奪わない: {:?}",
                        told.name
                    );
                }
                RegistryOp::SweepReserved => {
                    registry.sweep_reserved(|_| false);
                }
                RegistryOp::Restart => {
                    // The daemon is replaced: the table is read back from what
                    // was written, and every server still running is seen
                    // again, on whatever branch its worktree is on now.
                    let mut next = Registry::new(Table::from_records(registry.table().kept_records()));
                    for (id, server) in &live {
                        let (worktree, _, subdir) = server.placement;
                        let up = next
                            .up(
                                *id,
                                Behind { process: Some(server.process), run: None },
                                placement(worktree, usize::try_from(now % 4).expect("under four"), subdir),
                                upstream(id.port),
                                "node".to_owned(),
                                now,
                            )
                            .expect("room");
                        prop_assert_eq!(&up.assigned.name, &server.name, "デーモンの再起動で名前は変わらない");
                        prop_assert!(!up.assigned.first, "and nothing is announced");
                    }
                    registry = next;
                }
                RegistryOp::Nothing => {}
            }
            prop_assert!(registry.table().invariant(), "不変条件 after {:?}", op);
            prop_assert!(
                registry.running().all(|(_, running)| registry.table().get(&running.key).is_some()),
                "every running server has its row"
            );
        }
    }
}
