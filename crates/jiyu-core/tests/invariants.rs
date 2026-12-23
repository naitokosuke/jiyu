//! Rules the core relies on without stating them, each written down as a
//! test (docs/design/README.md, 検証の方針).
//!
//! The ones that hold are properties over generated input. The ones that do
//! not are `counterexample_*` tests: each asserts what the code does today
//! on its counterexample, says what fixing it means, and fails once it is
//! fixed, which is the moment to turn it into the property it names. They
//! are not `#[ignore]`d, because `cargo xtask measure` runs every ignored
//! test as a measurement.

use std::collections::BTreeMap;
use std::path::PathBuf;

use jiyu_core::forward::{self, Forward};
use jiyu_core::label::{self, MAX_LABEL_LEN};
use jiyu_core::name::{Name, Origin};
use jiyu_core::registry::{Behind, Registry};
use jiyu_core::server::{Placement, Scheme, ServerId, Upstream};
use jiyu_core::table::{Base, Entry, Key, Place, Process, Record, Slot, Table};
use jiyu_core::tld::Tld;
use proptest::prelude::*;
use proptest::test_runner::TestCaseError;

/// What a DNS label is (RFC 1035, as the hosts jiyu hands out need it):
/// 1 to 63 bytes of lowercase letters, digits and hyphens, neither starting
/// nor ending with a hyphen. jiyu's labels also never hold two hyphens in a
/// row, which keeps them out of the `xn--` form IDNA reserves.
fn is_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= MAX_LABEL_LEN
        && label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !label.starts_with('-')
        && !label.ends_with('-')
        && !label.contains("--")
}

/// Anything a branch, a repository or a directory may be called: any text,
/// and long runs of the characters a label keeps, so that the 63-byte cut
/// is reached.
fn raw() -> impl Strategy<Value = String> {
    prop_oneof![
        any::<String>(),
        "[a-zA-Z0-9 /._-]{0,90}",
        "[a-z]{55,70}(-[0-9]{1,3})?"
    ]
}

// ---------------------------------------------------------------------------
// Labels and names (label.rs, name.rs)

proptest! {
    /// `label.rs`'s proofs cover inputs of up to 8 bytes and the cut; this
    /// covers any text. Normalizing twice is normalizing once, which is what
    /// lets a label read back from a file be compared with one built now.
    #[test]
    fn normalize_makes_a_label_and_leaves_a_label_as_it_is(raw in raw()) {
        let once = label::normalize(&raw);
        prop_assert!(is_label(&once), "{:?} became {:?}", raw, once);
        prop_assert_eq!(label::normalize(&once), once);
    }

    /// The suffix is what keeps two rows' names apart (`Table::unique`), so
    /// a suffixed label is a label, ends in its own suffix, and two suffixes
    /// on one label never make one label.
    #[test]
    fn a_suffixed_label_is_a_label_and_two_suffixes_are_two_labels(
        raw in raw(),
        n in 2u32..,
        m in 2u32..,
    ) {
        let base = label::normalize(&raw);
        let suffixed = label::with_suffix(&base, n);
        prop_assert!(is_label(&suffixed), "{:?}", suffixed);
        let ending = format!("-{n}");
        prop_assert!(suffixed.ends_with(&ending), "{:?}", suffixed);
        if n != m {
            prop_assert_ne!(suffixed, label::with_suffix(&base, m));
        }
    }

    /// Whatever a worktree is called, its URL is a host name: every label is
    /// a label, and the host under the longest TLD jiyu allows fits the 253
    /// bytes DNS allows.
    #[test]
    fn every_name_is_a_host_name(
        repo in raw(),
        branch in proptest::option::of(raw()),
        worktree_dir in raw(),
        subdir in proptest::option::of(raw()),
        suffix in 1u32..,
    ) {
        let origin = Origin::Git { repo, branch, worktree_dir, subdir };
        let name = Base::host(&origin.base_name(), suffix);
        prop_assert!(name.labels().iter().all(|l| is_label(l)), "{:?}", name);
        prop_assert!(name.host(Tld::LOCALHOST.as_str()).len() <= 253, "{:?}", name);
    }
}

/// A label of exactly 63 bytes that already ends in `-2`.
fn full_label_ending_in_2() -> Name {
    let dir = format!("{}-2", "a".repeat(MAX_LABEL_LEN - 2));
    let name = Origin::Plain { dir }.base_name();
    assert_eq!(name.labels()[0].len(), MAX_LABEL_LEN);
    name
}

/// `Table::unique` tries the suffixes `1..=N` and expects one of them to
/// be free because at most `N - 1` names are taken. That holds only if the
/// `N` names it tries are `N` different names, which the proofs in
/// `table.rs` assume (their `Colliding` base is one-to-one in the suffix)
/// and `Name` does not give.
///
/// Counterexample: a 63-byte label ending in `-2`. Suffix 2 cuts the label
/// to make room for `-2` and puts back exactly the `-2` it cut, so suffix 1
/// and suffix 2 are one name. Fixing it means making `Base::host`
/// one-to-one in the suffix for `Name` (for example, by never leaving a cut
/// label ending in `-<digits>`), or having `unique` try more than `N`.
#[test]
fn counterexample_two_suffixes_of_one_base_make_one_name() {
    let base = full_label_ending_in_2();
    assert_eq!(
        Base::host(&base, 1),
        Base::host(&base, 2),
        "suffix 1 and suffix 2"
    );
}

/// What the counterexample above does: in a table of two rows, the second
/// server of that name finds both names it may try taken by the first, and
/// the table panics on `expect("an unused suffix exists")` instead of
/// naming it. In the daemon's 500-row table the same takes 499 rows of that
/// one base, which is the bound `unique` was written against.
#[test]
fn counterexample_a_table_with_a_free_row_finds_no_name() {
    let base = full_label_ending_in_2();
    let key = |dir: &str| Key {
        place: Place {
            worktree: None,
            branch: None,
            dir: PathBuf::from(dir),
        },
        slot: Slot::Port(3000),
    };
    let mut table: Table<Place, Name, String, 2> = Table::new();
    table.assign(key("/one"), &base, None, 1).expect("room");
    let second = std::panic::catch_unwind(move || table.assign(key("/two"), &base, None, 2).map(|a| a.name));
    assert!(
        second.is_err(),
        "the second row was given a name: fixed, so assert it is"
    );
}

// ---------------------------------------------------------------------------
// The table read back from a file (table.rs)

fn record(dir: &str, name: &Name) -> Record {
    Record {
        key: Key {
            place: Place {
                worktree: None,
                branch: None,
                dir: PathBuf::from(dir),
            },
            slot: Slot::Port(3000),
        },
        entry: Entry {
            base: name.clone(),
            name: name.clone(),
            running: false,
            last_used: 1,
            processes: Vec::new().into(),
            run: None,
            device: None,
        },
    }
}

#[test]
fn a_table_read_back_keeps_the_invariant() {
    let name = Origin::Plain {
        dir: "shop".to_owned(),
    }
    .base_name();
    let mut older = record("/src/shop", &name);
    older.entry.last_used = 1;
    let mut newer = record("/work/shop", &name);
    newer.entry.last_used = 2;
    let mut repeated = record(
        "/work/shop",
        &Origin::Plain {
            dir: "cart".to_owned(),
        }
        .base_name(),
    );
    repeated.entry.last_used = 3;
    let table: Table = Table::from_records([older, newer.clone(), repeated]);
    assert!(table.invariant());
    let kept: Vec<(String, u64)> = table
        .records()
        .into_iter()
        .map(|r| (r.key.place.dir.display().to_string(), r.entry.last_used))
        .collect();
    assert_eq!(
        kept,
        [("/src/shop".to_owned(), 1), ("/work/shop".to_owned(), 3)],
        "of the records repeating a key or a name, the one used last wins, and the rest keep their order"
    );

    let mut running = record("/src/shop", &name);
    running.entry.running = true;
    running.entry.last_used = 0;
    let table: Table = Table::from_records([newer, running]);
    assert!(table.invariant());
    let kept: Vec<bool> = table.records().into_iter().map(|r| r.entry.running).collect();
    assert_eq!(kept, [true], "a running record wins over a stopped one");
}

#[test]
fn a_name_read_from_a_file_is_one_or_more_labels() {
    let read = |json: &str| serde_json::from_str::<Name>(json);
    assert!(read("[]").is_err());
    assert!(read(r#"[""]"#).is_err());
    assert!(read(r#"["Shop"]"#).is_err());
    assert!(read(r#"["a.b"]"#).is_err());
    assert!(read(r#"["-a"]"#).is_err());
    assert!(read(r#"["a-"]"#).is_err());
    assert!(read(&format!(r#"["{}"]"#, "a".repeat(MAX_LABEL_LEN + 1))).is_err());
    let name = read(&format!(
        r#"["{}", "fix--cart-2", "shop"]"#,
        "a".repeat(MAX_LABEL_LEN)
    ))
    .unwrap();
    assert_eq!(name.labels().len(), 3);
    assert_eq!(
        read(r#"["main","shop"]"#).unwrap(),
        Origin::Git {
            repo: "shop".into(),
            branch: Some("main".into()),
            worktree_dir: "shop".into(),
            subdir: None,
        }
        .base_name()
    );
}

// ---------------------------------------------------------------------------
// The registry above the table (registry.rs)

fn placement(dir: &str) -> Placement {
    Placement {
        worktree: None,
        branch: None,
        dir: PathBuf::from(dir),
        origin: Origin::Plain {
            dir: dir.rsplit('/').next().unwrap_or(dir).to_owned(),
        },
        device: None,
    }
}

fn process(pid: u32) -> Process {
    Process {
        pid,
        started_at: u64::from(pid),
    }
}

fn up(registry: &mut Registry, pid: u32, port: u16, run: Option<Process>, dir: &str, now: u64) -> Name {
    registry
        .up(
            ServerId { pid, port },
            Behind {
                process: Some(process(pid)),
                run,
            },
            placement(dir),
            Upstream {
                addr: ([127, 0, 0, 1], port).into(),
                scheme: Scheme::Http,
            },
            "node".to_owned(),
            now,
        )
        .expect("room")
        .assigned
        .name
}

const DIRS: [&str; 3] = ["/src/shop", "/src/shop/api", "/work/blog"];
const PORTS: [u16; 2] = [3000, 5173];
const COMMANDS: [&str; 2] = ["pnpm dev", "pnpm dev:api"];

#[derive(Clone, Debug)]
enum Op {
    /// A `jiyu run` starts: each one is a process of its own, so each
    /// reserves under a mark no run before it had.
    Reserve {
        command: usize,
        dir: usize,
    },
    /// A server listens, under the `n`th run started so far (counted back
    /// from the latest) or under none.
    Up {
        run: Option<u8>,
        dir: usize,
        port: usize,
    },
    Down(usize),
    /// The runs whose bit is clear have ended.
    Sweep(u8),
    Reclaim(usize),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        (0..COMMANDS.len(), 0..DIRS.len()).prop_map(|(command, dir)| Op::Reserve { command, dir }),
        (proptest::option::of(0..4u8), 0..DIRS.len(), 0..PORTS.len()).prop_map(|(run, dir, port)| Op::Up {
            run,
            dir,
            port
        }),
        (0..4usize).prop_map(Op::Down),
        any::<u8>().prop_map(Op::Sweep),
        (0..DIRS.len()).prop_map(Op::Reclaim),
    ]
}

fn mark(n: u8) -> Process {
    process(u32::from(n) + 1)
}

/// What the registry keeps true between messages, beyond the table's own
/// invariant: the row of every running server is in the table and says it
/// is running, which is what keeps `make_room` from taking it; and the row
/// of every promise is in the table, which `reserve` (`expect("a row this
/// command used is in the table")`) and the URL told to the run rely on.
fn registry_holds(registry: &Registry, ops: &[Op]) -> Result<(), TestCaseError> {
    prop_assert!(registry.table().invariant(), "after {:?}", ops);
    for (id, running) in registry.running() {
        let row = registry.table().get(&running.key);
        prop_assert!(
            row.is_some_and(|row| row.running),
            "{:?}'s row is gone or stopped, after {:?}",
            id,
            ops
        );
        prop_assert_eq!(
            row.map(|row| &row.name),
            Some(&running.name),
            "{:?} answers on its row's name",
            id
        );
    }
    for (mark, key) in registry.promised() {
        prop_assert!(
            registry.table().get(key).is_some(),
            "{:?}'s promised row is gone, after {:?}",
            mark,
            ops
        );
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, ..ProptestConfig::default() })]

    #[test]
    fn the_registry_keeps_its_rows_for_what_runs_and_what_was_promised(
        ops in proptest::collection::vec(op(), 0..24),
    ) {
        let mut registry = Registry::new(Table::new());
        let mut pid = 1000u32;
        let mut runs = 0u8;
        for (now, op) in (1u64..).zip(&ops) {
            match *op {
                Op::Reserve { command, dir } => {
                    runs += 1;
                    registry
                        .reserve(mark(runs), COMMANDS[command].to_owned(), placement(DIRS[dir]), now)
                        .expect("room");
                }
                Op::Up { run, dir, port } => {
                    pid += 1;
                    let run = run.filter(|_| runs > 0).map(|back| mark(runs - back % runs));
                    up(&mut registry, pid, PORTS[port], run, DIRS[dir], now);
                }
                Op::Down(n) => {
                    let id = registry.running().map(|(id, _)| *id).nth(n);
                    if let Some(id) = id {
                        registry.down(id, now);
                    }
                }
                Op::Sweep(alive) => {
                    registry.sweep_reserved(|mark| alive & (1 << (mark.pid % 8)) != 0);
                }
                Op::Reclaim(dir) => {
                    registry.reclaim(|key| key.place.dir == std::path::Path::new(DIRS[dir]));
                }
            }
            registry_holds(&registry, &ops)?;
        }
    }
}

/// The property above, at the table's limit. Making room takes the stopped
/// row used longest ago (`Table::make_room`), and a row held for a run that
/// has not listened yet is stopped: it is taken like any other, though the
/// run was told its URL. The next server under that name is then given the
/// URL the run is carrying in its environment, and the run, when it
/// listens, gets another.
///
/// Counterexample: 500 stopped rows, a run reserved, then 500 more servers
/// started and stopped elsewhere before it listens. Fixing it means
/// `make_room` passing over the rows the registry has promised, as
/// `Registry::reclaim` already does.
#[test]
fn counterexample_a_full_table_takes_the_row_promised_to_a_run() {
    fn started(registry: &mut Registry, i: usize, now: &mut u64) {
        *now += 1;
        let pid = u32::try_from(i).expect("a pid") + 10_000;
        up(registry, pid, 3000, None, &format!("/elsewhere/{i}"), *now);
        *now += 1;
        registry.down(ServerId { pid, port: 3000 }, *now);
    }
    let mut registry = Registry::new(Table::new());
    let limit = registry.table().capacity();
    let mut now = 0;
    for i in 0..limit {
        started(&mut registry, i, &mut now);
    }
    now += 1;
    let told = registry
        .reserve(mark(1), "pnpm dev".to_owned(), placement("/src/shop"), now)
        .expect("room")
        .name;
    for i in limit..2 * limit {
        started(&mut registry, i, &mut now);
    }
    let promised = registry
        .promised()
        .all(|(_, key)| registry.table().get(key).is_some());
    now += 1;
    let other = up(&mut registry, 20_001, 3000, None, "/work/shop", now);
    now += 1;
    let run = up(&mut registry, 20_002, 5173, Some(mark(1)), "/src/shop", now);
    assert!(
        !promised && other == told && run != told,
        "fixed, so assert it is: the run was told {told:?}; another server got {other:?}, and the run got {run:?}"
    );
}

// ---------------------------------------------------------------------------
// Forwards (forward.rs)

fn prefix() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("/".to_owned()),
        Just("/api".to_owned()),
        Just("/api/".to_owned()),
        "[/a-z]{0,6}"
    ]
}

fn request_target() -> impl Strategy<Value = String> {
    prop_oneof![
        "/[a-z/]{0,10}(\\?[a-z=@/]{0,6})?",
        "[@*a-z./:]{0,12}",
        Just("*".to_owned()),
        Just(String::new()),
        Just("@evil.example/".to_owned()),
        Just("//evil.example/".to_owned()),
    ]
}

proptest! {
    /// `forward.rs`'s properties ask with paths that start with `/` under
    /// one prefix. Whatever the request target is, and whichever of several
    /// prefixes covers it, a request is only ever sent to the origin of the
    /// upstream the config names: the path after the prefix cannot move it
    /// to another host.
    #[test]
    fn a_forward_never_leaves_the_upstreams_origin(
        forwards in proptest::collection::btree_map(
            prefix(),
            prop_oneof![
                Just("https://dev-api.example.com".to_owned()),
                Just("http://localhost:8000/v1/".to_owned()),
                Just("https://auth.example.com/".to_owned()),
            ],
            0..4,
        ),
        asked in request_target(),
    ) {
        let forwards: BTreeMap<String, String> = forwards;
        if let Some(Forward::To(url)) = forward::target(&forwards, &asked) {
            let named = forwards.values().find(|upstream| url.starts_with(upstream.trim_end_matches('/')));
            prop_assert!(named.is_some(), "{} is under no upstream", url);
            let upstream = named.map_or_default(String::as_str);
            prop_assert_eq!(forward::origin(&url), forward::origin(upstream), "{} for {:?}", url, asked);
        }
    }
}
