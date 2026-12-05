//! Every order the core's messages can arrive in, within a small bound,
//! driven through the real `State::step` (ADR 0044).
//!
//! The bound:
//!
//! * two places, the same repository and branch at two worktree paths (a
//!   moved worktree), and the second can be deleted
//! * two ports
//! * three processes, the third wearing the first one's pid after it ended
//! * two `jiyu run` marks, one command
//! * messages: `Up` with and without a mark, `Down`, `Excluded`, `Reserve`,
//!   `Reclaim`, `Health` for ports 80 and 443 failing and recovering, and a
//!   daemon restart (`forget_ended`, then `stop_all`)
//! * the world changing beside them: a process ends, the reused pid starts,
//!   the second place is deleted
//! * depth 4 here, 6 behind `--ignored`
//!
//! The breadth-first search skips states it has already seen and, when an
//! invariant breaks, prints the steps that led there from the start.

use std::cell::RefCell;
use std::collections::HashSet;
use std::fmt::Write as _;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;

use jiyu_core::approval::Approvals;
use jiyu_core::health::{Check, Health, Item};
use jiyu_core::name::Origin;
use jiyu_core::ports::Ports;
use jiyu_core::registry::{Presence, Registry};
use jiyu_core::server::{Placement, Scheme, ServerId, Upstream};
use jiyu_core::state::{Answer, Msg, NO_STANDARD_PORTS, Seen, State};
use jiyu_core::table::{Entry, Key, Place, Process, Slot, Table};

const WORKTREES: [&str; 2] = ["/src/shop", "/work/shop"];
const PORTS: [u16; 2] = [5173, 5174];
/// The third is the first one's pid, started again after it ended.
const PROCESSES: [Process; 3] = [
    Process {
        pid: 1,
        started_at: 10,
    },
    Process {
        pid: 2,
        started_at: 20,
    },
    Process {
        pid: 1,
        started_at: 30,
    },
];
const MARKS: [Process; 2] = [
    Process {
        pid: 7,
        started_at: 70,
    },
    Process {
        pid: 8,
        started_at: 80,
    },
];
const COMMAND: &str = "npm run dev";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Life {
    NotStarted,
    Alive,
    Ended,
}

/// What is true outside the core: which processes live, where each runs,
/// whether the second place is there, and what the core has been told.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct World {
    processes: [Life; 3],
    marks: [Life; 2],
    /// Where each process and mark runs, fixed the first time it is used.
    place_of: [Option<usize>; 5],
    gone: bool,
    /// Whether ports 80 and 443 are someone else's, which the health check
    /// tells the core.
    ports_lost: bool,
    /// (process, port, mark): what the detector has reported listening,
    /// excluded listeners among them.
    listening: Vec<(usize, usize, Option<usize>)>,
    /// The host each run was told it would answer on.
    told: [Option<String>; 2],
}

#[derive(Clone, Debug)]
enum Action {
    Up {
        process: usize,
        port: usize,
        place: usize,
        mark: Option<usize>,
    },
    Down {
        process: usize,
        port: usize,
    },
    Reserve {
        mark: usize,
        place: usize,
    },
    /// Judged not to be a dev server (a database, a non-HTTP service).
    Exclude {
        process: usize,
        port: usize,
    },
    Reclaim,
    LosePorts,
    RegainPorts,
    Restart,
    End {
        process: usize,
    },
    EndMark {
        mark: usize,
    },
    StartReused,
    Delete,
}

thread_local! {
    /// What `presence` and `alive` answer, which are plain functions in
    /// the core and so read the world of the step being taken from here.
    static NOW: RefCell<World> = RefCell::new(World::start());
}

fn presence(key: &Key, _: &Entry) -> Presence {
    let gone = NOW.with(|w| w.borrow().gone);
    if gone && key.place.worktree == Some(PathBuf::from(WORKTREES[1])) {
        Presence::Gone
    } else {
        Presence::Present
    }
}

fn alive(process: Process) -> bool {
    NOW.with(|w| {
        let w = w.borrow();
        let by = |all: &[Process], lives: &[Life]| {
            all.iter()
                .zip(lives)
                .any(|(p, life)| *p == process && *life == Life::Alive)
        };
        by(&PROCESSES, &w.processes) || by(&MARKS, &w.marks)
    })
}

impl World {
    fn start() -> Self {
        Self {
            processes: [Life::Alive, Life::Alive, Life::NotStarted],
            marks: [Life::Alive; 2],
            place_of: [None; 5],
            gone: false,
            ports_lost: false,
            listening: Vec::new(),
            told: [None, None],
        }
    }

    fn present(&self, place: usize) -> bool {
        place == 0 || !self.gone
    }

    /// The places one can run in: where it already runs, or any that is there.
    fn places(&self, who: usize) -> Vec<usize> {
        match self.place_of[who] {
            Some(place) => vec![place],
            None => (0..2).filter(|&p| self.present(p)).collect(),
        }
    }

    fn actions(&self, state: &State) -> Vec<Action> {
        let mut actions = Vec::new();
        for process in 0..3 {
            if self.processes[process] != Life::Alive {
                continue;
            }
            for port in 0..2 {
                if self.listening.iter().any(|l| (l.0, l.1) == (process, port)) {
                    continue;
                }
                // An excluded server gets no name, so one of them, on one
                // port, is as good as any: more would only cost time.
                if (process, port) == (2, 1) {
                    actions.push(Action::Exclude { process, port });
                }
                for place in self.places(process) {
                    actions.push(Action::Up {
                        process,
                        port,
                        place,
                        mark: None,
                    });
                    for mark in 0..2 {
                        // `jiyu run` asks for its name before it starts the
                        // command, so a server under a mark comes after the
                        // mark's `Reserve`, in the place it was made in.
                        let with = self.place_of[3 + mark] == Some(place);
                        if self.marks[mark] == Life::Alive && with {
                            actions.push(Action::Up {
                                process,
                                port,
                                place,
                                mark: Some(mark),
                            });
                        }
                    }
                }
            }
        }
        for &(process, port, _) in &self.listening {
            actions.push(Action::Down { process, port });
        }
        for mark in 0..2 {
            if self.marks[mark] == Life::Alive && self.told[mark].is_none() {
                for place in self.places(3 + mark) {
                    actions.push(Action::Reserve { mark, place });
                }
            }
        }
        if !gone_keys(self, state).is_empty() {
            actions.push(Action::Reclaim);
        }
        actions.push(if self.ports_lost {
            Action::RegainPorts
        } else {
            Action::LosePorts
        });
        actions.push(Action::Restart);
        for (process, life) in self.processes.iter().enumerate() {
            if *life == Life::Alive {
                actions.push(Action::End { process });
            }
        }
        for (mark, life) in self.marks.iter().enumerate() {
            if *life == Life::Alive {
                actions.push(Action::EndMark { mark });
            }
        }
        // A server is known by its pid and port, so a new process wearing
        // an old pid on the old port before the detector saw the old one
        // go would be taken for it. The OS hands a pid out again only
        // after it has gone round every other one, far longer than the
        // detector's 2.5 seconds, so the bound leaves that order out.
        let reported = self.listening.iter().any(|l| l.0 == 0);
        if self.processes[0] == Life::Ended && self.processes[2] == Life::NotStarted && !reported {
            actions.push(Action::StartReused);
        }
        if !self.gone {
            actions.push(Action::Delete);
        }
        actions
    }
}

/// What `jiyu::daemon::records` sends: the rows whose place is gone.
fn gone_keys(world: &World, state: &State) -> Vec<Key> {
    if !world.gone {
        return Vec::new();
    }
    state
        .registry()
        .table()
        .iter()
        .filter(|(key, _)| key.place.worktree == Some(PathBuf::from(WORKTREES[1])))
        .map(|(key, _)| key.clone())
        .collect()
}

fn placement(place: usize) -> Placement {
    Placement {
        worktree: Some(PathBuf::from(WORKTREES[place])),
        branch: Some("main".into()),
        dir: PathBuf::from(WORKTREES[place]),
        origin: Origin::Git {
            repo: "shop".into(),
            branch: Some("main".into()),
            worktree_dir: "shop".into(),
            subdir: None,
        },
        device: None,
    }
}

fn fresh(table: Table) -> State {
    State::new(
        Registry::asking(table, presence),
        Health::default(),
        Ports::default(),
        Approvals::default(),
        alive,
    )
}

/// Takes one action. A broken invariant comes back as what broke.
fn take(state: &mut State, world: &mut World, action: &Action, now: u64) -> Result<(), String> {
    NOW.with(|w| *w.borrow_mut() = world.clone());
    match *action {
        Action::Up {
            process,
            port,
            place,
            mark,
        } => {
            let id = ServerId {
                pid: PROCESSES[process].pid,
                port: PORTS[port],
            };
            // Without ports 80 and 443 a URL reaches nothing, so none is
            // given (ADR 0006): the server waits for the ports instead, and
            // what it is told is checked when they come back.
            let withheld = state.health().is_ok(Item::StandardPorts) == Some(false);
            let promised = mark.filter(|&m| !withheld && takes_promise(state, m, process, port, place));
            let seen = Seen {
                placement: placement(place),
                upstream: Upstream {
                    addr: ([127, 0, 0, 1], PORTS[port]).into(),
                    scheme: Scheme::Http,
                },
                process_name: "node".into(),
                process: Some(PROCESSES[process]),
                run: mark.map(|m| MARKS[m]),
            };
            step(
                state,
                Msg::Up {
                    id,
                    seen: Box::new(seen),
                    announce: true,
                },
                now,
            )?;
            world.place_of[process] = Some(place);
            if let Some(m) = mark {
                world.place_of[3 + m] = Some(place);
            }
            world.listening.push((process, port, mark));
            if withheld && state.registry().running().any(|(running, _)| *running == id) {
                return Err(format!(
                    "{id:?} was given a URL while jiyu has no ports 80 and 443"
                ));
            }
            // ADR 0017: the name a run was told is the name its server
            // answers on, unless the port already had a row of its own.
            if let Some(m) = promised {
                let host = state
                    .registry()
                    .running()
                    .find(|(running, _)| **running == id)
                    .map(|(_, running)| running.name.host("localhost"));
                if host != world.told[m] {
                    return Err(format!(
                        "the run was told {:?} but its server answers on {host:?}",
                        world.told[m]
                    ));
                }
            }
        }
        Action::Down { process, port } => {
            let id = ServerId {
                pid: PROCESSES[process].pid,
                port: PORTS[port],
            };
            step(state, Msg::Down { id }, now)?;
            world.listening.retain(|l| (l.0, l.1) != (process, port));
        }
        Action::Reserve { mark, place } => {
            let effects = step(
                state,
                Msg::Reserve {
                    mark: MARKS[mark],
                    command: COMMAND.into(),
                    placement: Box::new(placement(place)),
                },
                now,
            )?;
            world.place_of[3 + mark] = Some(place);
            if let Some(Answer::Reserved(Some(reserved))) = effects.answer {
                world.told[mark] = Some(reserved.host);
            }
        }
        Action::Exclude { process, port } => {
            let id = ServerId {
                pid: PROCESSES[process].pid,
                port: PORTS[port],
            };
            step(
                state,
                Msg::Excluded {
                    id,
                    process_name: "postgres".into(),
                    reason: "known non-HTTP service".into(),
                },
                now,
            )?;
            world.listening.push((process, port, None));
        }
        Action::Reclaim => {
            let keys = gone_keys(world, state);
            step(state, Msg::Reclaim { keys }, now)?;
        }
        Action::LosePorts | Action::RegainPorts => {
            let lost = matches!(action, Action::LosePorts);
            // The runs whose servers waited for the ports while their
            // promise stood untaken: one of those servers is to answer on
            // the name the run was told, as it would have on listening. Not
            // when another waiting server on the same port and place comes
            // first and makes the port's own row, which the run's server
            // then joins, as it would had the ports never gone (#322).
            let waited: Vec<usize> = (0..2)
                .filter(|&m| {
                    !lost
                        && world.listening.iter().any(|&(process, port, mark)| {
                            let place = world.place_of[process];
                            let shared = world.listening.iter().any(|&(other, at, _)| {
                                other != process && at == port && world.place_of[other] == place
                            });
                            mark == Some(m)
                                && !shared
                                && place.is_some_and(|place| takes_promise(state, m, process, port, place))
                        })
                })
                .collect();
            let check = if lost {
                Check::Failing {
                    cause: "another process has port 443".into(),
                }
            } else {
                Check::Ok
            };
            step(
                state,
                Msg::Health {
                    item: Item::StandardPorts,
                    check,
                },
                now,
            )?;
            world.ports_lost = lost;
            for m in waited {
                let hosts: Vec<String> = world
                    .listening
                    .iter()
                    .filter(|l| l.2 == Some(m))
                    .filter_map(|&(process, port, _)| {
                        let id = ServerId {
                            pid: PROCESSES[process].pid,
                            port: PORTS[port],
                        };
                        state
                            .registry()
                            .running()
                            .find(|(running, _)| **running == id)
                            .map(|(_, running)| running.name.host("localhost"))
                    })
                    .collect();
                if !hosts.iter().any(|host| Some(host) == world.told[m].as_ref()) {
                    return Err(format!(
                        "the run was told {:?} but once the ports came back its servers answer on {hosts:?}",
                        world.told[m]
                    ));
                }
            }
        }
        Action::Restart => {
            let mut table = state.registry().table().clone();
            table.forget_ended(alive);
            *state = fresh(table);
            // The new daemon is told again about whatever still listens.
            world.listening.clear();
        }
        Action::End { process } => world.processes[process] = Life::Ended,
        Action::EndMark { mark } => world.marks[mark] = Life::Ended,
        Action::StartReused => world.processes[2] = Life::Alive,
        Action::Delete => world.gone = true,
    }
    NOW.with(|w| *w.borrow_mut() = world.clone());
    check(state, world)
}

fn step(state: &mut State, msg: Msg, now: u64) -> Result<jiyu_core::state::Effects, String> {
    catch_unwind(AssertUnwindSafe(|| state.step(msg, now)))
        .map_err(|panic| format!("the step panicked: {}", said(&*panic)))
}

fn said(panic: &(dyn std::any::Any + Send)) -> String {
    panic
        .downcast_ref::<&str>()
        .map(ToString::to_string)
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_default()
}

fn check(state: &State, world: &World) -> Result<(), String> {
    let registry = state.registry();
    let table = registry.table();
    if !table.invariant() {
        return Err("the name table's invariant broke".into());
    }
    let running: Vec<_> = registry.running().collect();
    for (id, server) in &running {
        if table.get(&server.key).is_none() {
            return Err(format!("{id:?} runs on a key that is not in the table"));
        }
    }
    for (a, x) in &running {
        for (b, y) in &running {
            if x.key != y.key && x.name == y.name {
                return Err(format!("{a:?} and {b:?} answer on one name from two rows"));
            }
        }
    }
    for (mark, key) in registry.promised() {
        // The server of the row's own port coming back to it takes it
        // back: the promise was made over a row nobody was running (#322).
        let other = |(id, server): &&(&ServerId, &_)| {
            let server: &jiyu_core::registry::Running = server;
            &server.key == key && key.slot != Slot::Port(id.port)
        };
        if running.iter().any(|r| other(&r)) {
            return Err(format!("the row promised to {mark:?} is running another server"));
        }
        let m = MARKS
            .iter()
            .position(|p| *p == mark)
            .expect("a mark of the bound");
        // A run whose own directory was deleted under it has nowhere to
        // listen that the name could follow, so its row may go with it.
        let here = world.place_of[3 + m].is_some_and(|p| world.present(p));
        if world.marks[m] == Life::Alive && here && table.get(key).is_none() {
            return Err(format!(
                "the row promised to {mark:?} was reclaimed while it runs"
            ));
        }
    }
    let view = catch_unwind(AssertUnwindSafe(|| state.view()))
        .map_err(|panic| format!("the view panicked: {}", said(&*panic)))?;
    // Once the ports are back, every server that waited for them has its
    // URL: none is left listed as waiting.
    let ports_fine = state.health().is_ok(Item::StandardPorts) != Some(false);
    if ports_fine && let Some(waiting) = view.excluded.iter().find(|e| e.reason == NO_STANDARD_PORTS) {
        return Err(format!(
            "pid {} on port {} still waits for ports jiyu has",
            waiting.pid, waiting.port
        ));
    }
    Ok(())
}

/// Whether a server of run `m` listening now takes the row the run was
/// promised: the promise stands and no server runs on it yet. Not when the
/// port already has a row of its own at that place, or one held for this
/// process: the row is that server's then (#322).
fn takes_promise(state: &State, m: usize, process: usize, port: usize, place: usize) -> bool {
    let registry = state.registry();
    let own_row = Key {
        place: Place {
            worktree: Some(PathBuf::from(WORKTREES[place])),
            branch: Some("main".into()),
            dir: PathBuf::from(WORKTREES[place]),
        },
        slot: Slot::Port(PORTS[port]),
    };
    registry
        .promised()
        .any(|(held, key)| held == MARKS[m] && registry.running().all(|(_, running)| &running.key != key))
        && registry.table().get(&own_row).is_none()
        && registry
            .table()
            .held_by(PROCESSES[process], PORTS[port])
            .is_none()
}

/// What tells two states apart: the rows, what runs on them, what is
/// promised, and the world. The table's empty slots and the fixed parts of
/// the state say nothing.
fn fingerprint(state: &State, world: &World) -> u64 {
    let registry = state.registry();
    let mut text = String::new();
    for row in registry.table().iter() {
        let _ = write!(text, "{row:?}");
    }
    for running in registry.running() {
        let _ = write!(text, "{running:?}");
    }
    for promised in registry.promised() {
        let _ = write!(text, "{promised:?}");
    }
    // Waiting for the ports and excluded, which live outside the registry.
    let _ = write!(
        text,
        "{:?}{:?}",
        state.health().is_ok(Item::StandardPorts),
        state.view().excluded
    );
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    world.hash(&mut hasher);
    hasher.finish()
}

/// Each node is the node it came from and the action that made it; node 0
/// is the start.
type Path = Vec<(usize, Option<Action>)>;

/// Breadth first, one level at a time, the level's nodes shared out over
/// the cores. A state holds the whole name table, five hundred rows wide,
/// so only the way to each state is kept, and a state is rebuilt by taking
/// its actions again when its turn comes.
fn explore(depth: usize) {
    let start = (fresh(Table::new()), World::start());
    let mut path: Path = vec![(usize::MAX, None)];
    let mut seen = HashSet::from([fingerprint(&start.0, &start.1)]);
    let mut level = vec![0];
    let cores = std::thread::available_parallelism().map_or(1, usize::from);
    for at in 0..depth {
        let chunk = level.len().div_ceil(cores).max(1);
        let found: Vec<_> = std::thread::scope(|scope| {
            let workers: Vec<_> = level
                .chunks(chunk)
                .map(|nodes| scope.spawn(|| expand(nodes, &path, at as u64 + 1)))
                .collect();
            workers
                .into_iter()
                .flat_map(|worker| worker.join().expect("a worker finished"))
                .collect()
        });
        let mut next = Vec::new();
        for (parent, action, result) in found {
            match result {
                Err(broke) => {
                    path.push((parent, Some(action)));
                    panic!("{broke}, after:\n{}", trace(&path, path.len() - 1));
                }
                Ok(print) if seen.insert(print) => {
                    path.push((parent, Some(action)));
                    next.push(path.len() - 1);
                }
                Ok(_) => {}
            }
        }
        level = next;
    }
}

fn expand(nodes: &[usize], path: &Path, now: u64) -> Vec<(usize, Action, Result<u64, String>)> {
    let mut found = Vec::new();
    for &node in nodes {
        let (state, world) = replay(path, node);
        for action in world.actions(&state) {
            let (mut next, mut after) = (state.clone(), world.clone());
            let result = take(&mut next, &mut after, &action, now).map(|()| fingerprint(&next, &after));
            found.push((node, action, result));
        }
    }
    found
}

fn replay(path: &Path, node: usize) -> (State, World) {
    let mut actions = Vec::new();
    let mut at = node;
    while let Some(action) = &path[at].1 {
        actions.push(action);
        at = path[at].0;
    }
    let (mut state, mut world) = (fresh(Table::new()), World::start());
    for (i, action) in actions.into_iter().rev().enumerate() {
        take(&mut state, &mut world, action, i as u64 + 1).expect("a state already checked");
    }
    (state, world)
}

fn trace(path: &Path, mut at: usize) -> String {
    let mut steps = Vec::new();
    while let Some(action) = &path[at].1 {
        steps.push(format!("  {action:?}"));
        at = path[at].0;
    }
    steps.reverse();
    steps.join("\n")
}

#[test]
fn every_order_within_depth_4_keeps_the_invariants() {
    explore(4);
}

#[test]
#[ignore = "about 40 seconds in a release build: run with --ignored"]
fn every_order_within_depth_6_keeps_the_invariants() {
    explore(6);
}
