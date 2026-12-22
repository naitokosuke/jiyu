//! Running dev servers tied to their names in the assignment table.

use std::collections::BTreeMap;

use crate::devcmd;
use crate::name::{Name, Origin};
use crate::server::{Placement, ServerId, Upstream};
use crate::table::{Assigned, Base, DEFAULT_LIMIT, Entry, Full, Key, Place, Process, Record, Slot, Table};

pub trait Command: Clone {
    type Id: PartialEq;

    fn identity(&self) -> Self::Id;
}

impl Command for String {
    type Id = Vec<String>;

    fn identity(&self) -> Vec<String> {
        devcmd::identity(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Running<P = Place, H = Name> {
    pub key: Key<P>,
    pub name: H,
    pub origin: Origin,
    pub upstream: Upstream,
    pub process_name: String,
    pub process: Option<Process>,
    /// Several processes can hold one port — a reloader and the worker it
    /// forked — and this is what tells the supervisor from its workers:
    /// the supervisor was there first and is still there after a reload
    /// (#130).
    pub since: u64,
}

pub struct Up<P = Place, B: Base = Name, C = String> {
    pub assigned: Assigned<P, B, C>,
    pub joined: bool,
    pub changed: bool,
}

pub struct Stopped<P = Place, H = Name> {
    pub running: Running<P, H>,
    pub last: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Reservation<P, C> {
    key: Key<P>,
    first: bool,
    command: C,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Behind {
    pub process: Option<Process>,
    pub run: Option<Process>,
}

pub struct Reserved<P = Place, B: Base = Name, C = String> {
    pub name: B::Host,
    pub reclaimed: Vec<Record<P, B, C>>,
}

/// An unmounted drive, a network volume that dropped, a container's bind
/// reclaims and nothing takes over; a place that is gone gives them up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presence {
    Present,
    Unreachable,
    Gone,
}

pub type Ask<P = Place, B = Name, C = String> = fn(&Key<P>, &Entry<B, C>) -> Presence;

#[derive(Clone, Debug)]
pub struct Registry<P = Place, B: Base = Name, C = String, const N: usize = DEFAULT_LIMIT> {
    table: Table<P, B, C, N>,
    running: BTreeMap<ServerId, Running<P, B::Host>>,
    reserved: BTreeMap<Process, Reservation<P, C>>,
    presence: Ask<P, B, C>,
}

impl Registry {
    pub fn new(table: Table) -> Self {
        Self::asking(table, |_, _| Presence::Present)
    }

    pub fn asking(table: Table, presence: Ask) -> Self {
        Self::over(table, presence)
    }

    pub fn up(
        &mut self,
        id: ServerId,
        behind: Behind,
        placement: Placement,
        upstream: Upstream,
        process_name: String,
        now: u64,
    ) -> Result<Up, Full> {
        let base = placement.origin.base_name();
        let place = Place {
            worktree: placement.worktree,
            branch: placement.branch,
            dir: placement.dir,
        };
        let arrival = Arrival {
            place,
            device: placement.device,
            origin: placement.origin,
            upstream,
            process_name,
        };
        self.up_at(id, behind, arrival, &base, now)
    }

    pub fn reserve(
        &mut self,
        mark: Process,
        command: String,
        placement: Placement,
        now: u64,
    ) -> Result<Reserved, Full> {
        let base = placement.origin.base_name();
        let place = Place {
            worktree: placement.worktree,
            branch: placement.branch,
            dir: placement.dir,
        };
        self.reserve_at(mark, command, place, &base, now)
    }
}

struct Arrival<P> {
    place: P,
    device: Option<u64>,
    origin: Origin,
    upstream: Upstream,
    process_name: String,
}

impl<P: Clone + Ord, B: Base, C: Command, const N: usize> Registry<P, B, C, N> {
    fn over(mut table: Table<P, B, C, N>, presence: Ask<P, B, C>) -> Self {
        table.stop_all();
        Self {
            table,
            running: BTreeMap::new(),
            reserved: BTreeMap::new(),
            presence,
        }
    }

    pub fn table(&self) -> &Table<P, B, C, N> {
        &self.table
    }

    pub fn running(&self) -> impl Iterator<Item = (&ServerId, &Running<P, B::Host>)> {
        self.running.iter()
    }

    /// The rows held for runs that have not listened yet, by their marks.
    pub fn promised(&self) -> impl Iterator<Item = (Process, &Key<P>)> {
        self.reserved.iter().map(|(mark, held)| (*mark, &held.key))
    }

    fn up_at(
        &mut self,
        id: ServerId,
        behind: Behind,
        arrival: Arrival<P>,
        base: &B,
        now: u64,
    ) -> Result<Up<P, B, C>, Full> {
        let Behind { process, run } = behind;
        if let Some(running) = self.running.get(&id) {
            return Ok(Up {
                assigned: Assigned {
                    name: running.name.clone(),
                    first: false,
                    reclaimed: Vec::new(),
                },
                joined: true,
                changed: false,
            });
        }

        let Arrival {
            place,
            device,
            origin,
            upstream,
            process_name,
        } = arrival;
        let here = Key {
            place,
            slot: Slot::Port(id.port),
        };
        let key = match process.and_then(|process| self.table.held_by(process, id.port)) {
            Some(known) => known.clone(),
            None => here,
        };
        let joined = self.holders(&key).next().is_some();
        let held = run.and_then(|mark| self.reserved.remove(&mark));
        // A row borrowed for the run is the row of a port, and the server of
        // that port may have come back on it before the run listened: then
        // the row is that server's, and moving it here would leave it
        // running on a row that is gone, under the name this one answers on.
        let promised = held
            .as_ref()
            .filter(|held| self.table.get(&key).is_none() && self.holders(&held.key).next().is_none());
        if self.table.get(&key).is_none()
            && let Some(old) = promised
                .map(|held| held.key.clone())
                .or_else(|| self.free_row_here(&key, base))
        {
            self.table.rekey(&old, key.clone());
        }
        let reserved = &self.reserved;
        let mut assigned = self
            .table
            .assign_sparing(key.clone(), base, process, now, |row| {
                reserved.values().any(|held| &held.key == row)
            })?;
        // Read now, while the place is there: it is what the question
        // "deleted, or unmounted?" is answered against later.
        self.table.set_device(&key, device);
        assigned.first |= promised.is_some_and(|held| held.first);
        if let Some(held) = held {
            self.table.remember_run(&key, held.command.clone());
            self.drop_unused(&held.key, &key);
        }
        let running = Running {
            key,
            name: assigned.name.clone(),
            origin,
            upstream,
            process_name,
            process,
            since: now,
        };
        self.running.insert(id, running);
        Ok(Up {
            assigned,
            joined,
            changed: true,
        })
    }

    /// The name is the one this command answered on the last time it was
    /// run here, and a new name when it has not been run here before. What
    /// it is never is a name some other row is answering on: the port is
    /// what tells two dev servers in one directory apart, and there is no
    /// port yet, so a name taken on a guess would be a URL in a bookmark
    /// moved to the other application (ADR 0017, [`Entry::run`]).
    fn reserve_at(
        &mut self,
        mark: Process,
        command: C,
        place: P,
        base: &B,
        now: u64,
    ) -> Result<Reserved<P, B, C>, Full> {
        let here = Key {
            place,
            slot: Slot::Run(mark),
        };
        if let Some(old) = self.row_for_run(&here, base, &command) {
            let name = self
                .table
                .get(&old)
                .expect("a row this command used is in the table")
                .name
                .clone();
            self.reserved.insert(
                mark,
                Reservation {
                    key: old,
                    first: false,
                    command,
                },
            );
            return Ok(Reserved {
                name,
                reclaimed: Vec::new(),
            });
        }
        let reserved = &self.reserved;
        let assigned = self
            .table
            .reserve_sparing(&here, base, command.clone(), now, |row| {
                reserved.values().any(|held| &held.key == row)
            })?;
        self.reserved.insert(
            mark,
            Reservation {
                key: here,
                first: assigned.first,
                command,
            },
        );
        Ok(Reserved {
            name: assigned.name,
            reclaimed: assigned.reclaimed,
        })
    }

    fn drop_unused(&mut self, held: &Key<P>, used: &Key<P>) {
        if held != used && matches!(held.slot, Slot::Run(_)) {
            self.table.reclaim(|key| key == held);
        }
    }

    /// A promise lives exactly as long as the mark it was made against. The
    /// marks are swept by the next `jiyu run` (ADR 0025) and so is this, at
    /// the next reservation: a command that dies while building leaves a
    /// name behind for as long as it leaves a mark behind, and no longer.
    pub fn sweep_reserved(&mut self, mut alive: impl FnMut(Process) -> bool) -> Vec<Record<P, B, C>> {
        let ended: Vec<Process> = self
            .reserved
            .keys()
            .copied()
            .filter(|mark| !alive(*mark))
            .collect();
        let mut dropped = Vec::new();
        for mark in ended {
            let Some(held) = self.reserved.remove(&mark) else {
                continue;
            };
            if matches!(held.key.slot, Slot::Run(_)) {
                dropped.extend(self.table.reclaim(|key| key == &held.key));
            }
        }
        dropped
    }

    /// A dev server that reloads by forking loses a process at every reload
    /// while its port never stops being held, so the name it answers on is
    /// only stopped when nothing is left listening on it (#130).
    pub fn down(&mut self, id: ServerId, now: u64) -> Option<Stopped<P, B::Host>> {
        let running = self.running.remove(&id)?;
        // This process holds nothing now, so the row stops saying it does;
        // what is left is the processes a later daemon would still find
        // listening (#135).
        if let Some(process) = running.process {
            self.table.release(&running.key, process);
        }
        let last = self.holders(&running.key).next().is_none();
        if last {
            self.table.stop(&running.key, now);
        }
        Some(Stopped { running, last })
    }

    fn holders(&self, key: &Key<P>) -> impl Iterator<Item = (&ServerId, &Running<P, B::Host>)> {
        self.running.iter().filter(move |(_, r)| &r.key == key)
    }

    /// A row promised to a run is in use like a running one: a run started
    /// in a moved worktree is promised the row its old place left behind,
    /// and that place is the one that is gone (ADR 0044).
    pub fn reclaim(&mut self, mut gone: impl FnMut(&Key<P>) -> bool) -> Vec<Record<P, B, C>> {
        let in_use: Vec<Key<P>> = self
            .running
            .values()
            .map(|r| r.key.clone())
            .chain(self.reserved.values().map(|held| held.key.clone()))
            .collect();
        self.table.reclaim(|key| !in_use.contains(key) && gone(key))
    }

    fn free_row_here(&self, key: &Key<P>, base: &B) -> Option<Key<P>> {
        let free = self.free_rows(key, base);
        if let Some(here) = latest(free.here.into_iter()) {
            return Some(here);
        }
        let left = self.left_behind(free.elsewhere);
        latest(left.iter().copied().filter(|(old, _)| old.slot == key.slot))
            .or_else(|| latest(left.into_iter()))
    }

    /// The command is the one thing that says, before any port exists, which
    /// of the dev servers in a directory a run is about to be: the user
    /// starts each of them with a command of its own, and starts it again
    /// with the same one. A row of this place that no run has been recorded
    /// for is not this run's — it may be the other server's, waiting for the
    /// port it has always had ([`Entry::run`], #148).
    fn row_for_run(&self, key: &Key<P>, base: &B, command: &C) -> Option<Key<P>> {
        let id = command.identity();
        let ran =
            |(_, entry): &Row<'_, P, B, C>| entry.run.as_ref().is_some_and(|last| last.identity() == id);
        let free = self.free_rows(key, base);
        if let Some(here) = latest(free.here.iter().copied().filter(&ran)) {
            return Some(here);
        }
        let left = self.left_behind(free.elsewhere);
        latest(left.iter().copied().filter(&ran)).or_else(|| latest(left.into_iter()))
    }

    /// Both come out of one pass. The table holds five hundred names and
    /// every first assignment reads it, so a second pass for the rows
    /// elsewhere took filling one from 81 ms to 111 ms — the same quadratic
    /// [`Table::held_by`] was given an index to stay out of
    /// (`jiyu/tests/scale.rs`, requirements: 規模).
    ///
    /// A row a run has been promised counts as in use, or the second of two
    /// runs started before either listens would be handed the name the first
    /// is already carrying in its environment (#148).
    fn free_rows(&self, key: &Key<P>, base: &B) -> Free<'_, P, B, C> {
        let running: Vec<&Key<P>> = self.running.values().map(|r| &r.key).collect();
        let promised: Vec<&Key<P>> = self.reserved.values().map(|held| &held.key).collect();
        let mut free = Free {
            here: Vec::new(),
            elsewhere: Vec::new(),
        };
        for (old, entry) in self.table.iter() {
            if &entry.base != base
                || matches!(old.slot, Slot::Run(_))
                || running.contains(&old)
                || promised.contains(&old)
            {
                continue;
            }
            if old.place == key.place {
                free.here.push((old, entry));
            } else {
                free.elsewhere.push((old, entry));
            }
        }
        free
    }

    /// Of the rows elsewhere under one name, the ones whose place is no
    /// longer there.
    ///
    /// A worktree that moved, one deleted and re-made elsewhere on the same
    /// branch, one rename of a `ghq` root: the place is the same place, and
    /// the absolute paths in the key are the only thing that says it is a new
    /// one. The name says it is the same, because it is built from the
    /// `origin` remote's repository and the branch, which are what they were
    /// wherever the worktree sits (ADR 0017). So a row under this very name
    /// whose place is gone is this row from before the move, and it moves
    /// here rather than blocking the name and leaving a suffix that never
    /// comes off (#190).
    ///
    /// The row is taken over and not reclaimed. Reclaiming a stopped name
    /// frees it for whatever asks next, and a stopped name is a URL in a
    /// bookmark that still answers the guide page — the one thing ADR 0017
    /// is against. Moving it keeps the URL on the server that earned it, and
    /// says nothing to the user, because nothing about the URL changed. That
    /// is also why the uniquing still counts every row: it runs after this,
    /// and by then the row that moved is here.
    ///
    /// This is the only place the question is asked, because asking it is a
    /// look at the file system and at Git ([`Registry::asking`]). It reaches
    /// only rows wearing the exact name this place wants, in another place,
    /// and only where this place has no row of its own: on a machine where
    /// nothing has moved, no rows and no syscalls.
    fn left_behind<'a>(&self, elsewhere: Vec<Row<'a, P, B, C>>) -> Vec<Row<'a, P, B, C>> {
        let presence = self.presence;
        elsewhere
            .into_iter()
            .filter(|(old, entry)| presence(old, entry) == Presence::Gone)
            .collect()
    }
}

type Row<'a, P, B, C> = (&'a Key<P>, &'a Entry<B, C>);

struct Free<'a, P, B: Base, C> {
    here: Vec<Row<'a, P, B, C>>,
    elsewhere: Vec<Row<'a, P, B, C>>,
}

fn latest<'a, P: Clone + 'a, B: Base + 'a, C: 'a>(
    rows: impl Iterator<Item = Row<'a, P, B, C>>,
) -> Option<Key<P>> {
    rows.max_by_key(|(_, entry)| entry.last_used)
        .map(|(old, _)| old.clone())
}

#[cfg(kani)]
mod verification {
    use std::array;

    use super::*;
    use crate::server::Scheme;

    const ROWS: usize = 2;
    const SERVERS: usize = 1;

    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, kani::Arbitrary)]
    struct Colliding(u8);

    impl Base for Colliding {
        type Host = u8;

        fn host(&self, suffix: u32) -> u8 {
            self.0.wrapping_add((suffix - 1) as u8)
        }
    }

    impl Command for u8 {
        type Id = u8;

        fn identity(&self) -> u8 {
            *self
        }
    }

    type Proved = Registry<u8, Colliding, u8, ROWS>;

    fn any_record() -> Record<u8, Colliding, u8> {
        Record {
            key: kani::any(),
            entry: Entry {
                base: kani::any(),
                name: kani::any(),
                running: kani::any(),
                last_used: kani::any(),
                processes: kani::any(),
                run: kani::any(),
                device: None,
            },
        }
    }

    fn origin() -> Origin {
        Origin::Plain { dir: String::new() }
    }

    fn upstream() -> Upstream {
        Upstream {
            addr: ([127, 0, 0, 1], 80).into(),
            scheme: Scheme::Http,
        }
    }

    fn any_id() -> ServerId {
        ServerId {
            pid: kani::any(),
            port: kani::any(),
        }
    }

    fn presence(key: &Key<u8>, _: &Entry<Colliding, u8>) -> Presence {
        match key.place % 3 {
            0 => Presence::Gone,
            1 => Presence::Unreachable,
            _ => Presence::Present,
        }
    }

    fn any_registry() -> Proved {
        let mut registry = Proved {
            table: crate::table::verification::from_rows(array::from_fn(|_| {
                kani::any::<bool>().then(any_record)
            })),
            running: BTreeMap::new(),
            reserved: BTreeMap::new(),
            presence,
        };
        for _ in 0..SERVERS {
            if kani::any() {
                registry.running.insert(
                    any_id(),
                    Running {
                        key: kani::any(),
                        name: kani::any(),
                        origin: origin(),
                        upstream: upstream(),
                        process_name: String::new(),
                        process: kani::any(),
                        since: kani::any(),
                    },
                );
            }
            if kani::any() {
                registry.reserved.insert(
                    kani::any(),
                    Reservation {
                        key: kani::any(),
                        first: kani::any(),
                        command: kani::any(),
                    },
                );
            }
        }
        kani::assume(invariant(&registry));
        registry
    }

    fn invariant(registry: &Proved) -> bool {
        let table = &registry.table;
        table.invariant()
            && registry.running.iter().all(|(id, running)| {
                running.key.slot == Slot::Port(id.port)
                    && table
                        .get(&running.key)
                        .is_some_and(|entry| entry.running && entry.name == running.name)
            })
            && registry.reserved.iter().all(|(mark, held)| {
                table.get(&held.key).is_some()
                    && (!matches!(held.key.slot, Slot::Run(_)) || held.key.slot == Slot::Run(*mark))
                    && registry
                        .reserved
                        .iter()
                        .all(|(other, theirs)| other == mark || theirs.key != held.key)
            })
    }

    fn same_rows_same_names(before: &Proved, after: &Proved) -> bool {
        before.table.len() == after.table.len()
            && before
                .table
                .iter()
                .all(|(key, entry)| after.table.get(key).is_some_and(|now| now.name == entry.name))
    }

    #[kani::proof]
    #[kani::unwind(4)]
    #[kani::solver(minisat)]
    fn up_keeps_the_invariant() {
        let mut registry = any_registry();
        let id = any_id();
        let behind = Behind {
            process: kani::any(),
            run: kani::any(),
        };
        let base: Colliding = kani::any();
        let arrival = Arrival {
            place: kani::any(),
            device: None,
            origin: origin(),
            upstream: upstream(),
            process_name: String::new(),
        };

        let outcome = registry.up_at(id, behind, arrival, &base, kani::any());

        assert!(invariant(&registry));
        if let Ok(up) = outcome {
            assert!(
                registry
                    .running
                    .get(&id)
                    .is_some_and(|running| running.name == up.assigned.name)
            );
        }
    }

    #[kani::proof]
    #[kani::unwind(4)]
    #[kani::solver(minisat)]
    fn reserve_keeps_the_invariant() {
        let mut registry = any_registry();
        let mark: Process = kani::any();
        let command: u8 = kani::any();
        let base: Colliding = kani::any();

        let outcome = registry.reserve_at(mark, command, kani::any(), &base, kani::any());

        assert!(invariant(&registry));
        if let Ok(reserved) = outcome {
            assert!(
                registry
                    .reserved
                    .get(&mark)
                    .and_then(|held| registry.table.get(&held.key))
                    .is_some_and(|entry| entry.name == reserved.name)
            );
        }
    }

    #[kani::proof]
    #[kani::unwind(4)]
    #[kani::solver(minisat)]
    fn down_keeps_the_invariant_and_frees_what_it_held() {
        let mut registry = any_registry();
        let before = registry.clone();
        let id = any_id();

        let stopped = registry.down(id, kani::any());

        assert!(invariant(&registry));
        assert!(same_rows_same_names(&before, &registry));
        assert!(registry.reserved == before.reserved);
        assert!(!registry.running.contains_key(&id));
        assert!(registry.running.len() + usize::from(stopped.is_some()) == before.running.len());
        assert!(
            registry
                .running
                .iter()
                .all(|(other, running)| before.running.get(other) == Some(running))
        );
        if let Some(Stopped { running, last }) = stopped {
            assert!(before.running.get(&id) == Some(&running));
            assert!(last == registry.running.values().all(|other| other.key != running.key));
            let row = registry.table.get(&running.key);
            assert!(
                running
                    .process
                    .is_none_or(|p| row.is_none_or(|entry| !entry.processes.contains(p)))
            );
            assert!(!last || row.is_none_or(|entry| !entry.running));
        }
    }

    #[kani::proof]
    #[kani::unwind(4)]
    #[kani::solver(minisat)]
    fn sweep_keeps_the_invariant_and_frees_what_it_held() {
        let mut registry = any_registry();
        let before = registry.clone();
        let ended: Process = kani::any();

        let dropped = registry.sweep_reserved(|mark| mark != ended);

        assert!(invariant(&registry));
        assert!(!registry.reserved.contains_key(&ended));
        assert!(registry.running == before.running);
        assert!(
            before
                .reserved
                .iter()
                .all(|(mark, held)| *mark == ended || registry.reserved.get(mark) == Some(held))
        );
        assert!(
            registry.reserved.len() + usize::from(before.reserved.contains_key(&ended))
                == before.reserved.len()
        );
        assert!(dropped.len() <= 1);
        assert!(dropped.iter().all(|record| {
            before
                .reserved
                .get(&ended)
                .is_some_and(|held| held.key == record.key)
                && matches!(record.key.slot, Slot::Run(_))
        }));
        assert!(registry.table.len() + dropped.len() == before.table.len());
    }

    #[kani::proof]
    #[kani::unwind(4)]
    #[kani::solver(minisat)]
    fn reclaim_keeps_the_invariant_and_spares_what_is_in_use() {
        let mut registry = any_registry();
        let before = registry.clone();
        let mask: u8 = kani::any();

        let reclaimed = registry.reclaim(|key| key.place & mask != 0);

        assert!(invariant(&registry));
        assert!(registry.running == before.running);
        assert!(registry.reserved == before.reserved);
        assert!(reclaimed.iter().all(|record| record.key.place & mask != 0));
        assert!(registry.table.len() + reclaimed.len() == before.table.len());
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::server::Scheme;

    fn placement(dir: &str) -> Placement {
        on_branch(dir, "main")
    }

    fn moved(dir: &str) -> Placement {
        Placement {
            worktree: Some(PathBuf::from("/work/shop")),
            branch: Some("main".into()),
            dir: PathBuf::from(dir),
            origin: Origin::Git {
                repo: "shop".into(),
                branch: Some("main".into()),
                worktree_dir: "shop".into(),
                subdir: (dir != "/work/shop").then(|| dir.rsplit('/').next().unwrap().into()),
            },
            device: None,
        }
    }

    fn the_old_place_is_gone(key: &Key, _: &Entry) -> Presence {
        if key.place.worktree.as_deref() == Some(Path::new("/src/shop")) {
            Presence::Gone
        } else {
            Presence::Present
        }
    }

    fn the_old_place_is_unreachable(key: &Key, _: &Entry) -> Presence {
        if key.place.worktree.as_deref() == Some(Path::new("/src/shop")) {
            Presence::Unreachable
        } else {
            Presence::Present
        }
    }

    fn on_branch(dir: &str, branch: &str) -> Placement {
        Placement {
            worktree: Some(PathBuf::from("/src/shop")),
            branch: Some(branch.into()),
            dir: PathBuf::from(dir),
            origin: Origin::Git {
                repo: "shop".into(),
                branch: Some(branch.into()),
                worktree_dir: "shop".into(),
                subdir: (dir != "/src/shop").then(|| dir.rsplit('/').next().unwrap().into()),
            },
            device: None,
        }
    }

    fn process(pid: u32, started_at: u64) -> Process {
        Process { pid, started_at }
    }

    fn upstream(port: u16) -> Upstream {
        Upstream {
            addr: ([127, 0, 0, 1], port).into(),
            scheme: Scheme::Http,
        }
    }

    fn id(pid: u32, port: u16) -> ServerId {
        ServerId { pid, port }
    }

    fn alone(process: Option<Process>) -> Behind {
        Behind { process, run: None }
    }

    fn under(mark: Process, process: Process) -> Behind {
        Behind {
            process: Some(process),
            run: Some(mark),
        }
    }

    fn up(registry: &mut Registry, id: ServerId, dir: &str, now: u64) -> Assigned {
        registry
            .up(
                id,
                alone(Some(process(id.pid, u64::from(id.pid)))),
                placement(dir),
                upstream(id.port),
                "node".into(),
                now,
            )
            .unwrap()
            .assigned
    }

    fn at(registry: &mut Registry, id: ServerId, placement: Placement, now: u64) -> Assigned {
        registry
            .up(
                id,
                alone(Some(process(id.pid, u64::from(id.pid)))),
                placement,
                upstream(id.port),
                "node".into(),
                now,
            )
            .unwrap()
            .assigned
    }

    fn reserve(registry: &mut Registry, mark: Process, command: &str, dir: &str, now: u64) -> Reserved {
        registry
            .reserve(mark, command.to_owned(), placement(dir), now)
            .unwrap()
    }

    fn up_under(registry: &mut Registry, id: ServerId, mark: Process, dir: &str, now: u64) -> Up {
        registry
            .up(
                id,
                under(mark, process(id.pid, u64::from(id.pid))),
                placement(dir),
                upstream(id.port),
                "node".into(),
                now,
            )
            .unwrap()
    }

    fn host(name: &Name) -> String {
        name.host("localhost")
    }

    #[test]
    fn a_restarted_server_gets_its_name_back_quietly() {
        let mut registry = Registry::new(Table::new());
        let first = up(&mut registry, id(1, 5173), "/src/shop", 1);
        assert!(first.first);

        registry.down(id(1, 5173), 2);
        let again = up(&mut registry, id(2, 5174), "/src/shop", 3);
        assert!(!again.first);
        assert_eq!(again.name, first.name);
    }

    #[test]
    fn two_servers_in_one_directory_get_two_names() {
        let mut registry = Registry::new(Table::new());
        let a = up(&mut registry, id(1, 3000), "/src/shop/apps/api", 1);
        let b = up(&mut registry, id(2, 3001), "/src/shop/apps/api", 1);
        assert_eq!(host(&a.name), "api.main.shop.localhost");
        assert_eq!(host(&b.name), "api-2.main.shop.localhost");
    }

    #[test]
    fn two_servers_in_one_directory_keep_their_own_names_whatever_the_order() {
        let mut registry = Registry::new(Table::new());
        let web = up(&mut registry, id(1, 5173), "/src/shop", 1);
        let api = up(&mut registry, id(2, 3000), "/src/shop", 1);
        assert_ne!(web.name, api.name);

        registry.down(id(1, 5173), 2);
        registry.down(id(2, 3000), 2);

        let api_again = up(&mut registry, id(3, 3000), "/src/shop", 3);
        let web_again = up(&mut registry, id(4, 5173), "/src/shop", 3);
        assert_eq!(api_again.name, api.name, "the API kept its own URL");
        assert_eq!(web_again.name, web.name, "and so did the web app");
        assert!(!api_again.first && !web_again.first);
    }

    #[test]
    fn a_server_that_comes_back_on_another_port_keeps_its_name() {
        let mut registry = Registry::new(Table::new());
        let first = up(&mut registry, id(1, 5173), "/src/shop", 1);
        registry.down(id(1, 5173), 2);

        let moved = up(&mut registry, id(2, 5174), "/src/shop", 3);
        assert_eq!(moved.name, first.name);
        assert!(!moved.first);
        assert_eq!(
            registry.table().len(),
            1,
            "the old row moved, it was not left behind"
        );
    }

    #[test]
    fn a_forking_dev_server_is_one_server_until_its_last_process_stops() {
        let mut registry = Registry::new(Table::new());
        let reloader = registry
            .up(
                id(1, 8100),
                alone(Some(process(1, 1))),
                placement("/src/shop"),
                upstream(8100),
                "python".into(),
                1,
            )
            .unwrap();
        assert!(reloader.assigned.first && !reloader.joined);
        let worker = registry
            .up(
                id(2, 8100),
                alone(Some(process(2, 2))),
                placement("/src/shop"),
                upstream(8100),
                "python".into(),
                1,
            )
            .unwrap();
        assert!(worker.joined, "the worker joins the server that is already there");
        assert_eq!(worker.assigned.name, reloader.assigned.name);
        assert_eq!(registry.table().len(), 1);

        let gone = registry.down(id(2, 8100), 2).expect("the worker was running");
        assert!(!gone.last);
        assert!(registry.table().iter().all(|(_, entry)| entry.running));

        let again = registry
            .up(
                id(3, 8100),
                alone(Some(process(3, 3))),
                placement("/src/shop"),
                upstream(8100),
                "python".into(),
                3,
            )
            .unwrap();
        assert!(again.joined && !again.assigned.first);

        registry.down(id(3, 8100), 4);
        let last = registry.down(id(1, 8100), 4).expect("the reloader was running");
        assert!(last.last);
        assert!(registry.table().iter().all(|(_, entry)| !entry.running));
    }

    #[test]
    fn a_server_that_never_stopped_keeps_its_url_across_a_daemon_restart() {
        let mut registry = Registry::new(Table::new());
        let first = registry
            .up(
                id(87372, 8932),
                alone(Some(process(87372, 1_789_000_000_000_000))),
                on_branch("/src/shop", "main"),
                upstream(8932),
                "python".into(),
                1,
            )
            .unwrap()
            .assigned;
        assert_eq!(host(&first.name), "main.shop.localhost");

        let mut next = Registry::new(Table::from_records(registry.table().records()));
        let again = next
            .up(
                id(87372, 8932),
                alone(Some(process(87372, 1_789_000_000_000_000))),
                on_branch("/src/shop", "fix/one-row-per-server"),
                upstream(8932),
                "python".into(),
                2,
            )
            .unwrap()
            .assigned;
        assert_eq!(host(&again.name), "main.shop.localhost", "the URL is the promise");
        assert!(!again.first, "nothing was assigned, so nothing is announced");
        assert_eq!(next.table().len(), 1, "no second row was left behind");
    }

    #[test]
    fn a_server_started_again_on_another_branch_gets_that_branch() {
        let mut registry = Registry::new(Table::new());
        registry
            .up(
                id(87372, 8932),
                alone(Some(process(87372, 1_789_000_000_000_000))),
                on_branch("/src/shop", "main"),
                upstream(8932),
                "python".into(),
                1,
            )
            .unwrap();
        registry.down(id(87372, 8932), 2);

        // The user switches branch and starts it again. The new process
        // happens to wear the pid the old one had.
        let mut next = Registry::new(Table::from_records(registry.table().records()));
        let started = next
            .up(
                id(87372, 8932),
                alone(Some(process(87372, 1_789_000_009_000_000))),
                on_branch("/src/shop", "fix/title-rewrite"),
                upstream(8932),
                "python".into(),
                3,
            )
            .unwrap()
            .assigned;
        assert_eq!(host(&started.name), "fix-title-rewrite.shop.localhost");
        assert!(started.first, "a name of its own, so it is announced");
        assert_eq!(next.table().len(), 2, "the old name is kept as stopped");
    }

    #[test]
    fn a_forking_server_keeps_one_url_across_a_daemon_restart_whichever_process_is_seen_first() {
        let mut registry = Registry::new(Table::new());
        for (pid, started_at) in [(1, 10), (2, 20)] {
            registry
                .up(
                    id(pid, 8100),
                    alone(Some(process(pid, started_at))),
                    on_branch("/src/shop", "main"),
                    upstream(8100),
                    "python".into(),
                    1,
                )
                .unwrap();
        }

        let mut next = Registry::new(Table::from_records(registry.table().records()));
        let mut names = Vec::new();
        for (pid, started_at) in [(2, 20), (1, 10)] {
            let up = next
                .up(
                    id(pid, 8100),
                    alone(Some(process(pid, started_at))),
                    on_branch("/src/shop", "fix/cart"),
                    upstream(8100),
                    "python".into(),
                    2,
                )
                .unwrap();
            names.push(host(&up.assigned.name));
        }
        assert_eq!(names, ["main.shop.localhost", "main.shop.localhost"]);
        assert_eq!(next.table().len(), 1);
    }

    #[test]
    fn a_stopped_servers_name_is_not_handed_to_the_next_server_on_its_port() {
        let mut registry = Registry::new(Table::new());
        registry
            .up(
                id(1, 3000),
                alone(Some(process(1, 10))),
                on_branch("/src/shop", "main"),
                upstream(3000),
                "node".into(),
                1,
            )
            .unwrap();
        registry.down(id(1, 3000), 2);
        registry
            .up(
                id(2, 3000),
                alone(Some(process(2, 20))),
                on_branch("/src/shop", "fix/cart"),
                upstream(3000),
                "node".into(),
                3,
            )
            .unwrap();

        let mut next = Registry::new(Table::from_records(registry.table().records()));
        let again = next
            .up(
                id(2, 3000),
                alone(Some(process(2, 20))),
                on_branch("/src/shop", "main"),
                upstream(3000),
                "node".into(),
                4,
            )
            .unwrap()
            .assigned;
        assert_eq!(
            host(&again.name),
            "fix-cart.shop.localhost",
            "its own name, not the one the first server left on this port"
        );
    }

    #[test]
    fn without_a_start_time_nothing_is_recorded_beside_the_name() {
        let mut registry = Registry::new(Table::new());
        registry
            .up(
                id(1, 3000),
                alone(None),
                on_branch("/src/shop", "main"),
                upstream(3000),
                "node".into(),
                1,
            )
            .unwrap();
        assert!(
            registry
                .table()
                .iter()
                .all(|(_, entry)| entry.processes.is_empty()),
            "no process to record"
        );
    }

    #[test]
    fn repeated_up_is_ignored() {
        let mut registry = Registry::new(Table::new());
        up(&mut registry, id(1, 3000), "/src/shop", 1);
        let again = up(&mut registry, id(1, 3000), "/src/shop", 2);
        assert!(!again.first);
        assert_eq!(registry.running().count(), 1);
    }

    #[test]
    fn a_loaded_table_starts_with_nothing_running() {
        let mut before = Registry::new(Table::new());
        up(&mut before, id(1, 3000), "/src/shop", 1);
        let loaded = Registry::new(Table::from_records(before.table().records()));
        assert!(loaded.table().iter().all(|(_, entry)| !entry.running));
    }

    #[test]
    fn running_names_survive_a_reclaim() {
        let mut registry = Registry::new(Table::new());
        up(&mut registry, id(1, 3000), "/src/shop", 1);
        up(&mut registry, id(2, 3001), "/src/shop/apps/api", 1);
        registry.down(id(2, 3001), 2);

        let reclaimed = registry.reclaim(|_| true);
        assert_eq!(reclaimed.len(), 1);
        assert_eq!(reclaimed[0].key.place.dir, PathBuf::from("/src/shop/apps/api"));
        assert_eq!(registry.table().len(), 1);
    }

    #[test]
    fn the_name_a_run_is_told_is_the_one_its_dev_server_gets() {
        let mut registry = Registry::new(Table::new());
        let mark = process(8100, 1_789_000_000_000_000);
        let told = reserve(&mut registry, mark, "pnpm dev", "/src/shop/laravel", 1);
        assert_eq!(host(&told.name), "laravel.main.shop.localhost");

        let up = up_under(&mut registry, id(9001, 5174), mark, "/src/shop/laravel", 9);
        assert_eq!(up.assigned.name, told.name);
        assert!(up.assigned.first, "the URL is new, so it is announced");
        assert_eq!(registry.table().len(), 1, "the held row moved to its port");
    }

    #[test]
    fn two_runs_in_one_directory_are_told_two_names() {
        let mut registry = Registry::new(Table::new());
        let first = process(1, 10);
        let second = process(2, 20);
        let one = reserve(&mut registry, first, "pnpm dev", "/src/shop/laravel", 1);
        let two = reserve(
            &mut registry,
            second,
            "php artisan serve --port=8001",
            "/src/shop/laravel",
            1,
        );
        assert_eq!(host(&one.name), "laravel.main.shop.localhost");
        assert_eq!(host(&two.name), "laravel-2.main.shop.localhost");

        // Whichever opens a socket first, each wears the name it was told.
        let later = up_under(&mut registry, id(22, 5175), second, "/src/shop/laravel", 5);
        let earlier = up_under(&mut registry, id(11, 5174), first, "/src/shop/laravel", 6);
        assert_eq!(later.assigned.name, two.name);
        assert_eq!(earlier.assigned.name, one.name);
        assert_eq!(registry.table().len(), 2);
    }

    #[test]
    fn a_run_that_starts_two_servers_gives_its_name_to_the_first() {
        let mut registry = Registry::new(Table::new());
        let mark = process(1, 10);
        let told = reserve(&mut registry, mark, "composer dev", "/src/shop", 1);

        let first = up_under(&mut registry, id(11, 8001), mark, "/src/shop", 2);
        let second = up_under(&mut registry, id(12, 5174), mark, "/src/shop", 3);
        assert_eq!(first.assigned.name, told.name);
        assert_ne!(second.assigned.name, told.name);
        assert_eq!(host(&second.assigned.name), "main-2.shop.localhost");
    }

    #[test]
    fn the_next_run_of_a_command_is_told_the_name_the_last_one_answered_on() {
        let mut registry = Registry::new(Table::new());
        let first = process(1, 10);
        let before = reserve(&mut registry, first, "pnpm dev", "/src/shop/laravel", 1);
        up_under(&mut registry, id(2, 5174), first, "/src/shop/laravel", 2);
        registry.down(id(2, 5174), 3);

        let again = process(4, 40);
        let told = reserve(&mut registry, again, "pnpm dev", "/src/shop/laravel", 4);
        assert_eq!(told.name, before.name);

        let up = up_under(&mut registry, id(5, 5175), again, "/src/shop/laravel", 5);
        assert_eq!(up.assigned.name, before.name);
        assert!(!up.assigned.first, "the URL existed, so nothing is announced");
        assert_eq!(registry.table().len(), 1, "one row, moved to the new port");
    }

    #[test]
    fn a_held_name_leaves_the_url_another_port_answers_on_where_it_is() {
        let mut registry = Registry::new(Table::new());
        let kept = up(&mut registry, id(1, 8001), "/src/shop/laravel", 1);
        registry.down(id(1, 8001), 2);
        assert_eq!(host(&kept.name), "laravel.main.shop.localhost");

        // Vite's run asks first. Nothing decides which of two terminals the
        // user starts first, so nothing may turn on it.
        let vite = process(2, 20);
        let php = process(3, 30);
        let vite_told = reserve(&mut registry, vite, "pnpm dev", "/src/shop/laravel", 3);
        reserve(
            &mut registry,
            php,
            "php artisan serve --port=8001",
            "/src/shop/laravel",
            3,
        );
        assert_ne!(
            vite_told.name, kept.name,
            "a kept URL is not handed to whichever run happens to ask first"
        );

        let vite_up = up_under(&mut registry, id(4, 5174), vite, "/src/shop/laravel", 4);
        let php_up = up_under(&mut registry, id(5, 8001), php, "/src/shop/laravel", 5);
        assert_eq!(
            vite_up.assigned.name, vite_told.name,
            "the run was told the truth"
        );
        assert_eq!(
            php_up.assigned.name, kept.name,
            "port 8001 keeps the URL it has been answering on"
        );

        registry.down(id(4, 5174), 6);
        registry.down(id(5, 8001), 6);
        let php_next = reserve(
            &mut registry,
            process(6, 60),
            "php artisan serve --port=8001",
            "/src/shop/laravel",
            7,
        );
        let vite_next = reserve(&mut registry, process(7, 70), "pnpm dev", "/src/shop/laravel", 7);
        assert_eq!(php_next.name, kept.name);
        assert_eq!(vite_next.name, vite_told.name);
        assert_eq!(registry.table().len(), 2, "no name was made for either");
    }

    #[test]
    fn a_borrowed_row_is_left_where_it_is_when_the_run_lands_somewhere_else() {
        let mut registry = Registry::new(Table::new());
        let first = process(1, 10);
        let second = process(2, 20);
        reserve(&mut registry, first, "pnpm dev", "/src/shop/laravel", 1);
        reserve(&mut registry, second, "php artisan serve", "/src/shop/laravel", 1);
        let vite = up_under(&mut registry, id(3, 5174), first, "/src/shop/laravel", 2).assigned;
        let php = up_under(&mut registry, id(4, 8001), second, "/src/shop/laravel", 2).assigned;
        registry.down(id(3, 5174), 3);
        registry.down(id(4, 8001), 3);
        assert_ne!(vite.name, php.name, "two servers here, two names");
        assert_eq!(registry.table().len(), 2);

        let again = process(5, 50);
        let told = reserve(&mut registry, again, "pnpm dev", "/src/shop/laravel", 4);
        assert_eq!(told.name, vite.name, "borrowed, not made");
        assert_eq!(registry.table().len(), 2, "nothing was made to hold it");

        let landed = up_under(&mut registry, id(6, 8001), again, "/src/shop/laravel", 5);
        assert_eq!(landed.assigned.name, php.name, "the port's own row wins");

        let names: Vec<_> = registry
            .table()
            .kept_records()
            .into_iter()
            .map(|record| host(&record.entry.name))
            .collect();
        assert_eq!(registry.table().len(), 2, "the borrowed row is still there");
        assert!(
            names.contains(&host(&told.name)),
            "the URL the run was told is still in the table: {names:?}"
        );
    }

    #[test]
    fn a_name_held_for_a_run_that_never_listened_goes_with_the_run() {
        let mut registry = Registry::new(Table::new());
        let started = process(1, 10);
        let kept = reserve(&mut registry, started, "ruby server.rb", "/src/shop", 1);
        up_under(&mut registry, id(2, 8001), started, "/src/shop", 1);
        registry.down(id(2, 8001), 2);

        let borrowed = process(3, 30);
        let made = process(4, 40);
        assert_eq!(
            reserve(&mut registry, borrowed, "ruby server.rb", "/src/shop", 3).name,
            kept.name
        );
        reserve(&mut registry, made, "pnpm dev", "/src/shop/laravel", 3);
        assert_eq!(registry.table().len(), 2);

        let dropped = registry.sweep_reserved(|_| false);
        assert_eq!(dropped.len(), 1, "only the row the promise made");
        assert_eq!(dropped[0].key.place.dir, PathBuf::from("/src/shop/laravel"));
        assert_eq!(registry.table().len(), 1);
        assert_eq!(
            registry.table().iter().next().unwrap().1.name,
            kept.name,
            "the name that was already the user's is left alone"
        );
    }

    #[test]
    fn a_server_started_outside_a_run_does_not_take_a_held_name() {
        let mut registry = Registry::new(Table::new());
        let started = process(1, 10);
        let kept = reserve(&mut registry, started, "ruby server.rb", "/src/shop", 1);
        up_under(&mut registry, id(2, 8001), started, "/src/shop", 1);
        registry.down(id(2, 8001), 2);

        let mark = process(3, 30);
        assert_eq!(
            reserve(&mut registry, mark, "ruby server.rb", "/src/shop", 3).name,
            kept.name
        );

        let other = up(&mut registry, id(4, 9000), "/src/shop", 4);
        assert_ne!(other.name, kept.name);

        let promised = up_under(&mut registry, id(5, 8001), mark, "/src/shop", 5);
        assert_eq!(promised.assigned.name, kept.name);
    }

    #[test]
    fn a_borrowed_row_a_server_outside_the_run_came_back_on_stays_with_that_server() {
        let mut registry = Registry::new(Table::new());
        let first = process(1, 10);
        reserve(&mut registry, first, "pnpm dev", "/src/shop", 1);
        let vite = up_under(&mut registry, id(2, 5174), first, "/src/shop", 2).assigned;
        registry.down(id(2, 5174), 3);

        let again = process(3, 30);
        let told = reserve(&mut registry, again, "pnpm dev", "/src/shop", 4);
        assert_eq!(told.name, vite.name, "the run borrows the stopped row");

        // Started by hand before the run listens, on the port the row is for.
        let by_hand = up(&mut registry, id(4, 5174), "/src/shop", 5);
        assert_eq!(by_hand.name, vite.name, "the port's own row wins");
        let run = up_under(&mut registry, id(5, 5175), again, "/src/shop", 6).assigned;

        assert_ne!(run.name, by_hand.name, "one name, one dev server");
        for (id, running) in registry.running() {
            assert!(
                registry.table().get(&running.key).is_some(),
                "{id:?} runs on a row that is not in the table"
            );
        }
    }

    #[test]
    fn a_held_name_is_never_one_a_kept_row_already_has() {
        let mut registry = Registry::new(Table::new());
        let kept = up(&mut registry, id(1, 8001), "/src/shop", 1);
        registry.down(id(1, 8001), 2);

        let told = reserve(&mut registry, process(2, 20), "pnpm dev", "/src/shop", 3);
        assert_eq!(host(&kept.name), "main.shop.localhost");
        assert_eq!(host(&told.name), "main-2.shop.localhost");
        assert_eq!(
            registry.table().get(&key_at(8001)).expect("still there").name,
            kept.name,
            "the kept row was not renamed"
        );
    }

    #[test]
    fn a_flag_added_to_a_command_does_not_make_it_another_dev_server() {
        let mut registry = Registry::new(Table::new());
        let first = process(1, 10);
        let before = reserve(&mut registry, first, "php artisan serve", "/src/shop/laravel", 1);
        up_under(&mut registry, id(2, 8000), first, "/src/shop/laravel", 2);
        registry.down(id(2, 8000), 3);

        let again = process(4, 40);
        let told = reserve(
            &mut registry,
            again,
            "php artisan serve --port=8001",
            "/src/shop/laravel",
            4,
        );
        assert_eq!(told.name, before.name, "one flag is not another dev server");

        let up = up_under(&mut registry, id(5, 8001), again, "/src/shop/laravel", 5);
        assert_eq!(up.assigned.name, before.name);
        assert!(!up.assigned.first, "the URL existed, so nothing is announced");
        assert_eq!(registry.table().len(), 1, "no second name was made");
    }

    #[test]
    fn a_port_given_as_a_plain_argument_does_not_make_another_dev_server() {
        for (before, after) in [
            ("ruby serve.rb 4599", "ruby serve.rb 4601 --quiet --other"),
            ("python -m http.server 8000", "python -m http.server 8001"),
            ("manage.py runserver 8200", "manage.py runserver 8300"),
        ] {
            let mut registry = Registry::new(Table::new());
            let first = process(1, 10);
            let had = reserve(&mut registry, first, before, "/src/shop", 1);
            up_under(&mut registry, id(2, 4599), first, "/src/shop", 2);
            registry.down(id(2, 4599), 3);

            let again = process(4, 40);
            let told = reserve(&mut registry, again, after, "/src/shop", 4);
            assert_eq!(told.name, had.name, "{before} / {after}");

            let up = up_under(&mut registry, id(5, 4601), again, "/src/shop", 5);
            assert_eq!(up.assigned.name, had.name, "{before} / {after}");
            assert!(!up.assigned.first, "the URL existed, so nothing is announced");
            assert_eq!(registry.table().len(), 1, "no second name was made");
        }
    }

    #[test]
    fn two_dev_servers_in_one_directory_each_keep_their_own_name_when_their_flags_change() {
        let mut registry = Registry::new(Table::new());
        let php = process(1, 10);
        let vite = process(2, 20);
        let one = reserve(
            &mut registry,
            php,
            "php artisan serve --port=8001",
            "/src/shop/laravel",
            1,
        );
        let two = reserve(&mut registry, vite, "pnpm dev --host", "/src/shop/laravel", 1);
        assert_eq!(host(&one.name), "laravel.main.shop.localhost");
        assert_eq!(host(&two.name), "laravel-2.main.shop.localhost");
        up_under(&mut registry, id(11, 8001), php, "/src/shop/laravel", 2);
        up_under(&mut registry, id(12, 5174), vite, "/src/shop/laravel", 2);
        registry.down(id(11, 8001), 3);
        registry.down(id(12, 5174), 3);

        let php_again = reserve(
            &mut registry,
            process(3, 30),
            "php artisan serve --port=8002",
            "/src/shop/laravel",
            4,
        );
        let vite_again = reserve(
            &mut registry,
            process(4, 40),
            "pnpm dev --host --open",
            "/src/shop/laravel",
            4,
        );
        assert_eq!(php_again.name, one.name, "the PHP application kept its own URL");
        assert_eq!(vite_again.name, two.name, "and so did Vite");
        assert_eq!(registry.table().len(), 2, "no third name was made");
    }

    #[test]
    fn a_worktree_that_moved_keeps_the_url_it_had() {
        let mut registry = Registry::asking(Table::new(), the_old_place_is_gone);
        let before = up(&mut registry, id(1, 5173), "/src/shop", 1);
        assert_eq!(host(&before.name), "main.shop.localhost");
        registry.down(id(1, 5173), 2);

        let after = at(&mut registry, id(2, 5174), moved("/work/shop"), 3);
        assert_eq!(host(&after.name), "main.shop.localhost", "the URL is the promise");
        assert!(
            !after.first,
            "nothing about the URL changed, so nothing is announced"
        );
        assert_eq!(registry.table().len(), 1, "the row moved, it was not left behind");
    }

    #[test]
    fn rows_a_move_left_behind_do_not_make_a_name_a_suffixed_one() {
        let mut registry = Registry::asking(Table::new(), the_old_place_is_gone);
        let web = up(&mut registry, id(1, 5173), "/src/shop", 1);
        let api = up(&mut registry, id(2, 3000), "/src/shop", 2);
        assert_eq!(host(&web.name), "main.shop.localhost");
        assert_eq!(host(&api.name), "main-2.shop.localhost");
        registry.down(id(1, 5173), 3);
        registry.down(id(2, 3000), 3);

        // The API happens to come back first, as in #148 it did.
        let api_again = at(&mut registry, id(3, 3000), moved("/work/shop"), 4);
        let web_again = at(&mut registry, id(4, 5173), moved("/work/shop"), 5);
        assert_eq!(api_again.name, api.name, "the API kept its own URL");
        assert_eq!(web_again.name, web.name, "and so did the web app");
        assert!(!api_again.first && !web_again.first);
        assert_eq!(registry.table().len(), 2, "two rows moved, none was added");
    }

    #[test]
    fn rows_of_a_place_that_is_only_unreachable_are_not_taken_over() {
        let mut registry = Registry::asking(Table::new(), the_old_place_is_unreachable);
        let on_the_drive = up(&mut registry, id(1, 5173), "/src/shop", 1);
        assert_eq!(host(&on_the_drive.name), "main.shop.localhost");
        registry.down(id(1, 5173), 2);

        let elsewhere = at(&mut registry, id(2, 5174), moved("/work/shop"), 3);
        assert_eq!(
            host(&elsewhere.name),
            "main-2.shop.localhost",
            "a name of its own"
        );
        assert!(elsewhere.first);
        assert_eq!(registry.table().len(), 2, "the row on the drive is still there");
    }

    #[test]
    fn a_run_in_a_worktree_that_moved_is_told_the_url_it_had() {
        let mut registry = Registry::asking(Table::new(), the_old_place_is_gone);
        let first = process(1, 10);
        let before = reserve(&mut registry, first, "pnpm dev", "/src/shop", 1);
        up_under(&mut registry, id(2, 5173), first, "/src/shop", 2);
        registry.down(id(2, 5173), 3);
        assert_eq!(host(&before.name), "main.shop.localhost");

        let again = process(4, 40);
        let told = registry
            .reserve(again, "pnpm dev".to_owned(), moved("/work/shop"), 4)
            .unwrap();
        assert_eq!(told.name, before.name);

        let up = registry
            .up(
                id(5, 5174),
                under(again, process(5, 50)),
                moved("/work/shop"),
                upstream(5174),
                "node".into(),
                5,
            )
            .unwrap();
        assert_eq!(up.assigned.name, before.name);
        assert!(!up.assigned.first);
        assert_eq!(registry.table().len(), 1);
    }

    #[test]
    fn a_run_takes_a_row_left_behind_even_where_no_command_was_recorded() {
        let mut registry = Registry::asking(Table::new(), the_old_place_is_gone);
        let bare = up(&mut registry, id(1, 5173), "/src/shop", 1);
        registry.down(id(1, 5173), 2);

        let told = registry
            .reserve(process(3, 30), "pnpm dev".to_owned(), moved("/work/shop"), 3)
            .unwrap();
        assert_eq!(told.name, bare.name);
        assert_eq!(registry.table().len(), 1, "the row was borrowed, not made beside");
    }

    #[test]
    fn a_promise_is_listed_until_its_run_listens() {
        let mut registry = Registry::new(Table::new());
        let run = process(1, 10);
        reserve(&mut registry, run, "pnpm dev", "/src/shop", 1);
        let promised: Vec<_> = registry.promised().map(|(mark, _)| mark).collect();
        assert_eq!(promised, [run]);

        up_under(&mut registry, id(2, 5173), run, "/src/shop", 2);
        assert_eq!(registry.promised().count(), 0, "the run's server has the row now");
    }

    #[test]
    fn a_row_a_move_left_behind_stays_while_it_is_promised_to_a_run() {
        let mut registry = Registry::asking(Table::new(), the_old_place_is_gone);
        let bare = up(&mut registry, id(1, 5173), "/src/shop", 1);
        registry.down(id(1, 5173), 2);
        let run = process(3, 30);
        registry
            .reserve(run, "pnpm dev".to_owned(), moved("/work/shop"), 3)
            .unwrap();

        // The sweep of deleted places comes round before the run listens.
        let old = |key: &Key| key.place.worktree.as_deref() == Some(Path::new("/src/shop"));
        assert!(registry.reclaim(old).is_empty());

        let up = registry
            .up(
                id(4, 5174),
                under(run, process(4, 40)),
                moved("/work/shop"),
                upstream(5174),
                "node".into(),
                4,
            )
            .unwrap();
        assert_eq!(
            up.assigned.name, bare.name,
            "the run answers on the URL it was told"
        );
    }

    #[test]
    fn a_kept_row_in_a_place_that_is_still_there_is_not_taken_by_another_command() {
        let mut registry = Registry::asking(Table::new(), the_old_place_is_gone);
        let kept = at(&mut registry, id(1, 8001), moved("/work/shop"), 1);
        registry.down(id(1, 8001), 2);

        let told = registry
            .reserve(process(2, 20), "pnpm dev".to_owned(), moved("/work/shop"), 3)
            .unwrap();
        assert_eq!(host(&kept.name), "main.shop.localhost");
        assert_eq!(host(&told.name), "main-2.shop.localhost");
    }

    #[test]
    fn a_full_table_does_not_hand_a_promised_name_to_another_run() {
        let mut registry = Registry::new(Table::new());
        let first = reserve(&mut registry, process(1, 10), "pnpm dev", "/src/shop", 1);
        for n in 1..registry.table().capacity() {
            let pid = u32::try_from(n).unwrap() + 100;
            up(&mut registry, id(pid, 3000), &format!("/src/shop/apps/a{n}"), 2);
        }
        let second = registry.reserve(
            process(2, 20),
            "pnpm storybook".to_owned(),
            placement("/src/shop"),
            3,
        );
        assert!(second.is_err() || second.unwrap().name != first.name);
        assert!(
            registry
                .promised()
                .all(|(_, key)| registry.table().get(key).is_some())
        );
    }

    #[test]
    fn a_row_left_by_a_run_that_moved_is_not_promised_to_another_run() {
        let mut registry = Registry::new(Table::new());
        let first = reserve(&mut registry, process(1, 10), "pnpm dev", "/src/shop", 1);
        reserve(&mut registry, process(1, 10), "pnpm dev", "/src/shop/apps/web", 2);
        let second = reserve(&mut registry, process(2, 20), "pnpm dev", "/src/shop", 3);
        let again = reserve(&mut registry, process(1, 10), "pnpm dev", "/src/shop", 4);
        assert_eq!(again.name, first.name);
        assert_ne!(second.name, again.name, "two runs are never told one name");
    }

    fn key_at(port: u16) -> Key {
        Key {
            place: Place {
                worktree: Some(PathBuf::from("/src/shop")),
                branch: Some("main".into()),
                dir: PathBuf::from("/src/shop"),
            },
            slot: Slot::Port(port),
        }
    }
}
