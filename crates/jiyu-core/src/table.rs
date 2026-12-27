//! The table of assigned names, kept across restarts (ADR 0017).
//!
//! The table is generic over the place a row is for (`P`), the base its
//! name is built from (`B`) and the command a row remembers (`C`), and it
//! keeps its rows in an array of a fixed size (`N`). It reads none of them:
//! all it asks is whether two places, two bases or two names are the same.
//! The daemon fills it with paths and labels; the proofs at the end of this
//! file fill it with small integers and explore every table there is
//! (docs/design/README.md, 名前表).

use std::array;
use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::name::Name;

pub const DEFAULT_LIMIT: usize = 500;

/// Most processes one row records as listening for its name: a reloader
/// and the workers it forked. Past this, a process is not recorded, and a
/// daemon starting again will not know it — it takes a row of its own, as
/// any process nobody recorded does.
#[cfg(not(kani))]
pub const HOLDERS: usize = 8;

#[cfg(kani)]
pub const HOLDERS: usize = 2;

/// Two different bases can make one name — `release-2` with no suffix and
/// `release` with the suffix `2` — which is why the table asks for the
/// name and compares names, rather than comparing bases and suffixes.
pub trait Base: Clone + Ord {
    type Host: Clone + Ord + fmt::Debug;

    fn host(&self, suffix: u32) -> Self::Host;
}

impl Base for Name {
    type Host = Name;

    fn host(&self, suffix: u32) -> Name {
        if suffix <= 1 {
            self.clone()
        } else {
            self.with_suffix(suffix)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Place {
    pub worktree: Option<PathBuf>,
    pub branch: Option<String>,
    pub dir: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub struct Key<P = Place> {
    #[serde(flatten)]
    pub place: P,
    pub slot: Slot,
}

/// It replaces the order in which servers were first seen, which decided
/// nothing about which server was which: two servers in one directory
/// swapped URLs whenever they came up in the other order, silently handing
/// one server's cookies to the other (ADR 0017).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
#[serde(rename_all = "snake_case")]
pub enum Slot {
    Port(u16),
    Nth(u32),
    /// A name held for the process `jiyu run` is about to become, before
    /// anything listens: the run's mark stands in for the port it does not
    /// have yet (ADR 0025). The row moves to its port when that server
    /// turns up ([`Table::rekey`]).
    Run(Process),
}

/// A pid on its own comes round again, so a pid on its own would hand a
/// name to whatever process wears it next. The start time is what makes
/// the pair name one process and no other for as long as the machine is
/// up, and it survives `exec`; it is the same pair `jiyu run` keys the
/// marks it leaves outside a process on (ADR 0025).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub struct Process {
    pub pid: u32,
    pub started_at: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub struct Holders([Option<Process>; HOLDERS]);

impl Holders {
    pub fn iter(&self) -> impl Iterator<Item = Process> + '_ {
        self.0.iter().flatten().copied()
    }

    pub fn contains(&self, process: Process) -> bool {
        self.iter().any(|held| held == process)
    }

    pub fn is_empty(&self) -> bool {
        self.0.iter().all(Option::is_none)
    }

    pub fn len(&self) -> usize {
        self.0.iter().flatten().count()
    }

    fn add(&mut self, process: Process) {
        if self.contains(process) {
            return;
        }
        if let Some(slot) = self.0.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some(process);
        }
    }

    fn retain(&mut self, mut keep: impl FnMut(Process) -> bool) {
        for slot in &mut self.0 {
            if let Some(process) = *slot
                && !keep(process)
            {
                *slot = None;
            }
        }
    }

    fn each_once(&self) -> bool {
        // Over the array itself, so that the proofs do not have to model
        // a heap allocation of a symbolic size.
        self.0
            .iter()
            .enumerate()
            .all(|(i, a)| a.is_none_or(|a| self.0[..i].iter().flatten().all(|b| *b != a)))
    }
}

impl From<Vec<Process>> for Holders {
    fn from(processes: Vec<Process>) -> Self {
        let mut holders = Holders::default();
        for process in processes {
            holders.add(process);
        }
        holders
    }
}

impl Serialize for Holders {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.iter())
    }
}

impl<'de> Deserialize<'de> for Holders {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Vec::<Process>::deserialize(deserializer).map(Holders::from)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(bound(
    serialize = "B: Serialize, B::Host: Serialize, C: Serialize",
    deserialize = "B: Deserialize<'de>, B::Host: Deserialize<'de>, C: Deserialize<'de>"
))]
pub struct Entry<B: Base = Name, C = String> {
    pub base: B,
    pub name: B::Host,
    pub running: bool,
    pub last_used: u64,
    #[serde(default, skip_serializing_if = "Holders::is_empty")]
    pub processes: Holders,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<C>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(bound(
    serialize = "P: Serialize, B: Serialize, B::Host: Serialize, C: Serialize",
    deserialize = "P: Deserialize<'de>, B: Deserialize<'de>, B::Host: Deserialize<'de>, C: Deserialize<'de>"
))]
pub struct Record<P = Place, B: Base = Name, C = String> {
    pub key: Key<P>,
    pub entry: Entry<B, C>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Assigned<P = Place, B: Base = Name, C = String> {
    pub name: B::Host,
    pub first: bool,
    pub reclaimed: Vec<Record<P, B, C>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Full;

impl fmt::Display for Full {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "every row of the name table is held by a running dev server; stop one you no longer use, \
             and the next server to start gets its row",
        )
    }
}

impl std::error::Error for Full {}

#[derive(Clone, Debug)]
pub struct Table<P = Place, B: Base = Name, C = String, const N: usize = DEFAULT_LIMIT> {
    rows: Box<[Option<Record<P, B, C>>; N]>,
}

impl<P: Clone + Ord, B: Base, C: Clone, const N: usize> Default for Table<P, B, C, N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<P: Clone + Ord, B: Base, C: Clone, const N: usize> Table<P, B, C, N> {
    pub fn new() -> Self {
        Self {
            rows: Box::new(array::from_fn(|_| None)),
        }
    }

    pub fn from_records(records: impl IntoIterator<Item = Record<P, B, C>>) -> Self {
        let mut records = once_each(records.into_iter().collect());
        let excess = records.len().saturating_sub(N);
        if excess > 0 {
            // Stopped before running, the least recently used first: the
            // order in which rows are given up. The rest keep their order.
            let mut order: Vec<usize> = (0..records.len()).collect();
            order.sort_by_key(|&i| (records[i].entry.running, records[i].entry.last_used));
            let mut given_up = vec![false; records.len()];
            for &i in &order[..excess] {
                given_up[i] = true;
            }
            records = records
                .into_iter()
                .zip(given_up)
                .filter_map(|(record, gone)| (!gone).then_some(record))
                .collect();
        }
        let mut table = Self::new();
        for (slot, record) in table.rows.iter_mut().zip(records) {
            *slot = Some(record);
        }
        table
    }

    pub fn records(&self) -> Vec<Record<P, B, C>> {
        self.rows.iter().flatten().cloned().collect()
    }

    pub fn kept_records(&self) -> Vec<Record<P, B, C>> {
        self.rows
            .iter()
            .flatten()
            .filter(|record| !matches!(record.key.slot, Slot::Run(_)))
            .cloned()
            .collect()
    }

    pub fn get(&self, key: &Key<P>) -> Option<&Entry<B, C>> {
        self.row(key).map(|record| &record.entry)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&Key<P>, &Entry<B, C>)> {
        self.rows
            .iter()
            .flatten()
            .map(|record| (&record.key, &record.entry))
    }

    pub fn len(&self) -> usize {
        self.rows.iter().flatten().count()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.iter().all(Option::is_none)
    }

    pub fn capacity(&self) -> usize {
        N
    }

    pub fn held_by(&self, process: Process, port: u16) -> Option<&Key<P>> {
        self.rows
            .iter()
            .flatten()
            .find(|record| port_of(&record.key) == Some(port) && record.entry.processes.contains(process))
            .map(|record| &record.key)
    }

    pub fn assign(
        &mut self,
        key: Key<P>,
        base: &B,
        process: Option<Process>,
        now: u64,
    ) -> Result<Assigned<P, B, C>, Full> {
        self.assign_sparing(key, base, process, now, |_| false)
    }

    pub fn assign_sparing(
        &mut self,
        key: Key<P>,
        base: &B,
        process: Option<Process>,
        now: u64,
        spare: impl Fn(&Key<P>) -> bool,
    ) -> Result<Assigned<P, B, C>, Full> {
        self.take(key, base, process, true, now, spare)
    }

    /// A held name is a stopped name in every way that shows — it is in the
    /// list, it leads to the guide page, it blocks a collision — and it is
    /// where the URL the child was handed points until the dev server turns
    /// up and its row moves to its port.
    /// The name is new: a held name never takes one another row is
    /// answering on, because there is no telling yet which of the dev
    /// servers in a directory this run will become. The row that already
    /// has that name keeps it, and this one gets `-2` ([`Entry::run`]).
    pub fn reserve(
        &mut self,
        key: &Key<P>,
        base: &B,
        command: C,
        now: u64,
    ) -> Result<Assigned<P, B, C>, Full> {
        self.reserve_sparing(key, base, command, now, |_| false)
    }

    pub fn reserve_sparing(
        &mut self,
        key: &Key<P>,
        base: &B,
        command: C,
        now: u64,
        spare: impl Fn(&Key<P>) -> bool,
    ) -> Result<Assigned<P, B, C>, Full> {
        let assigned = self.take(key.clone(), base, None, false, now, spare)?;
        self.remember_run(key, command);
        Ok(assigned)
    }

    /// Records that the `jiyu run` for `command` is what started the server
    /// at `key`, so that the next run of the same command in the same
    /// directory is told the name this one answers on.
    pub fn remember_run(&mut self, key: &Key<P>, command: C) {
        if let Some(record) = self.row_mut(key) {
            record.entry.run = Some(command);
        }
    }

    pub fn set_device(&mut self, key: &Key<P>, device: Option<u64>) {
        if let (Some(record), Some(device)) = (self.row_mut(key), device) {
            record.entry.device = Some(device);
        }
    }

    fn take(
        &mut self,
        key: Key<P>,
        base: &B,
        process: Option<Process>,
        running: bool,
        now: u64,
        spare: impl Fn(&Key<P>) -> bool,
    ) -> Result<Assigned<P, B, C>, Full> {
        if let Some(record) = self.row_mut(&key) {
            record.entry.running = running;
            record.entry.last_used = now;
            if let Some(process) = process {
                record.entry.processes.add(process);
            }
            return Ok(Assigned {
                name: record.entry.name.clone(),
                first: false,
                reclaimed: Vec::new(),
            });
        }

        let reclaimed = self.make_room(spare)?;
        let name = self.unique(base);
        let mut processes = Holders::default();
        if let Some(process) = process {
            processes.add(process);
        }
        let record = Record {
            key,
            entry: Entry {
                base: base.clone(),
                name: name.clone(),
                running,
                last_used: now,
                processes,
                run: None,
                device: None,
            },
        };
        let free = self
            .rows
            .iter_mut()
            .find(|row| row.is_none())
            .expect("room was made");
        *free = Some(record);
        Ok(Assigned {
            name,
            first: true,
            reclaimed,
        })
    }

    /// Moves the row at `from` to `to`, keeping its name.
    ///
    /// For a server that came back on another port: it is the same server,
    /// in the same place, so it keeps its URL. Nothing moves onto a key
    /// that has a row already.
    pub fn rekey(&mut self, from: &Key<P>, to: Key<P>) {
        if self.row(&to).is_some() {
            return;
        }
        if let Some(record) = self.row_mut(from) {
            record.key = to;
        }
    }

    pub fn stop(&mut self, key: &Key<P>, now: u64) {
        if let Some(record) = self.row_mut(key) {
            record.entry.running = false;
            record.entry.last_used = now;
        }
    }

    pub fn release(&mut self, key: &Key<P>, process: Process) {
        if let Some(record) = self.row_mut(key) {
            record.entry.processes.retain(|held| held != process);
        }
    }

    /// Drops every recorded process that `alive` says has ended.
    ///
    /// The processes in a table read from disk were recorded by a daemon
    /// that is no longer running, and the ones that ended while it was gone
    /// are nothing to this daemon. Keeping them would cost nothing but a few
    /// bytes a restart — no live process can ever wear a dead one's pid and
    /// its microsecond both — but a record of what exists should hold only
    /// what exists.
    pub fn forget_ended(&mut self, mut alive: impl FnMut(Process) -> bool) {
        for record in self.rows.iter_mut().flatten() {
            record.entry.processes.retain(&mut alive);
        }
    }

    pub fn stop_all(&mut self) {
        for record in self.rows.iter_mut().flatten() {
            record.entry.running = false;
        }
    }

    pub fn reclaim(&mut self, gone: impl FnMut(&Key<P>) -> bool) -> Vec<Record<P, B, C>> {
        let mut reclaimed = Vec::new();
        self.reclaim_into(gone, |record| reclaimed.push(record));
        reclaimed
    }

    /// The same, handing each reclaimed row to `sink` as it goes, so that
    /// a proof can count them without a heap allocation of a symbolic size.
    fn reclaim_into(&mut self, mut gone: impl FnMut(&Key<P>) -> bool, mut sink: impl FnMut(Record<P, B, C>)) {
        for row in &mut self.rows {
            if row.as_ref().is_some_and(|record| gone(&record.key))
                && let Some(record) = row.take()
            {
                sink(record);
            }
        }
    }

    fn row(&self, key: &Key<P>) -> Option<&Record<P, B, C>> {
        self.rows.iter().flatten().find(|record| &record.key == key)
    }

    fn row_mut(&mut self, key: &Key<P>) -> Option<&mut Record<P, B, C>> {
        self.rows.iter_mut().flatten().find(|record| &record.key == key)
    }

    fn unique(&self, base: &B) -> B::Host {
        let taken = |name: &B::Host| {
            self.rows
                .iter()
                .flatten()
                .any(|record| &record.entry.name == name)
        };
        // A row was freed before this is asked, so at most `N - 1` names
        // are taken and one of `N` candidates is free.
        (1..)
            .take(N)
            .map(|n| base.host(n))
            .find(|name| !taken(name))
            .expect("an unused suffix exists")
    }

    fn make_room(&mut self, spare: impl Fn(&Key<P>) -> bool) -> Result<Vec<Record<P, B, C>>, Full> {
        if self.rows.iter().any(Option::is_none) {
            return Ok(Vec::new());
        }
        let oldest = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, row)| row.as_ref().map(|record| (i, record)))
            .filter(|(_, record)| !record.entry.running && !spare(&record.key))
            .min_by_key(|(_, record)| record.entry.last_used)
            .map(|(i, _)| i);
        match oldest.and_then(|i| self.rows[i].take()) {
            Some(record) => Ok(vec![record]),
            None => Err(Full),
        }
    }

    /// What every operation keeps true (ADR 0017, 不変条件): no two rows
    /// share a key, no two rows share a name, and no row records a process
    /// twice.
    ///
    /// Rows of one place do not have to share a base: a name promised to a
    /// run follows that run to wherever its dev server listens, which may
    /// be a directory below the one the promise was made in, and there it
    /// sits beside rows named after that directory.
    pub fn invariant(&self) -> bool {
        // Over the array itself, so that the proofs do not have to model
        // a heap allocation of a symbolic size.
        self.rows.iter().enumerate().all(|(i, a)| {
            a.as_ref().is_none_or(|a| {
                a.entry.processes.each_once()
                    && self.rows[..i]
                        .iter()
                        .flatten()
                        .all(|b| a.key != b.key && a.entry.name != b.entry.name)
            })
        })
    }
}

fn once_each<P: Ord, B: Base, C>(records: Vec<Record<P, B, C>>) -> Vec<Record<P, B, C>> {
    let mut latest_first: Vec<usize> = (0..records.len()).collect();
    latest_first.sort_by_key(|&i| std::cmp::Reverse((records[i].entry.running, records[i].entry.last_used)));
    let mut keys = std::collections::BTreeSet::new();
    let mut names = std::collections::BTreeSet::new();
    let mut kept = vec![false; records.len()];
    for i in latest_first {
        let record = &records[i];
        if !keys.contains(&record.key) && !names.contains(&record.entry.name) {
            keys.insert(&record.key);
            names.insert(&record.entry.name);
            kept[i] = true;
        }
    }
    records
        .into_iter()
        .zip(kept)
        .filter_map(|(record, kept)| kept.then_some(record))
        .collect()
}

/// The port a row is for, when it has one.
///
/// One process can listen on two ports and then holds two names, so the
/// process alone does not say which row is meant. A row from before jiyu
/// kept the port has none, and neither has a name reserved for a run that
/// has not listened yet; both are found by their key rather than by the
/// process that holds them.
fn port_of<P>(key: &Key<P>) -> Option<u16> {
    match key.slot {
        Slot::Port(port) => Some(port),
        Slot::Nth(_) | Slot::Run(_) => None,
    }
}

/// Bounded proofs over the table, run by `cargo kani -p jiyu-core`
/// (docs/design/README.md, 検証の方針). Places, bases and commands are
/// bytes, the table has three rows, and every table that satisfies the
/// invariant is explored with every operation. That is the induction step:
/// the empty table satisfies it, and no operation breaks it.
#[cfg(kani)]
mod verification {
    use super::*;

    const ROWS: usize = 3;

    /// A base whose names collide across suffixes, the way `release-2` and
    /// `release` with the suffix `2` do: the name is the base plus the
    /// suffix, so base 3 with suffix 2 is base 4 with suffix 1.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, kani::Arbitrary)]
    struct Colliding(u8);

    impl Base for Colliding {
        type Host = u8;

        fn host(&self, suffix: u32) -> u8 {
            self.0.wrapping_add((suffix - 1) as u8)
        }
    }

    type Proved = Table<u8, Colliding, u8, ROWS>;

    impl kani::Arbitrary for Entry<Colliding, u8> {
        fn any() -> Self {
            Entry {
                base: kani::any(),
                name: kani::any(),
                running: kani::any(),
                last_used: kani::any(),
                processes: kani::any(),
                run: kani::any(),
                device: kani::any(),
            }
        }
    }

    impl kani::Arbitrary for Record<u8, Colliding, u8> {
        fn any() -> Self {
            Record {
                key: kani::any(),
                entry: kani::any(),
            }
        }
    }

    fn any_table() -> Proved {
        let table = Proved {
            rows: Box::new(array::from_fn(|_| kani::any())),
        };
        kani::assume(table.invariant());
        table
    }

    /// Rows `before` had that `after` still has, keyed the same, are named
    /// the same (ADR 0017: 行の名前は変わらない).
    fn names_kept(before: &Proved, after: &Proved) -> bool {
        before
            .iter()
            .all(|(key, entry)| after.get(key).is_none_or(|now| now.name == entry.name))
    }

    #[kani::proof]
    #[kani::unwind(6)]
    #[kani::solver(minisat)]
    fn assign_keeps_the_invariant() {
        let mut table = any_table();
        let before = table.clone();
        let key: Key<u8> = kani::any();
        let base: Colliding = kani::any();
        let process: Option<Process> = kani::any();
        let now: u64 = kani::any();
        let had = before.get(&key).cloned();

        let outcome = table.assign(key.clone(), &base, process, now);

        assert!(table.invariant());
        assert!(names_kept(&before, &table));
        match (had, outcome) {
            // ADR 0017: 再現 — a key that had a name gets it again, not as new.
            (Some(entry), Ok(assigned)) => {
                assert!(!assigned.first);
                assert!(assigned.name == entry.name);
                assert!(assigned.reclaimed.is_empty());
            }
            (Some(_), Err(Full)) => unreachable!("a row that exists needs no room"),
            (None, Ok(assigned)) => {
                assert!(assigned.first);
                assert!(
                    table
                        .get(&key)
                        .is_some_and(|entry| entry.name == assigned.name && entry.running)
                );
                // ADR 0017: 回収の条件 — only stopped rows make room.
                assert!(assigned.reclaimed.iter().all(|record| !record.entry.running));
            }
            (None, Err(Full)) => {
                assert!(before.iter().all(|(_, entry)| entry.running));
                assert!(before.len() == ROWS);
            }
        }
    }

    #[kani::proof]
    #[kani::unwind(6)]
    #[kani::solver(minisat)]
    fn reserve_keeps_the_invariant() {
        let mut table = any_table();
        let before = table.clone();
        let key: Key<u8> = kani::any();
        let base: Colliding = kani::any();
        let command: u8 = kani::any();
        let now: u64 = kani::any();

        let outcome = table.reserve(&key, &base, command, now);

        assert!(table.invariant());
        assert!(names_kept(&before, &table));
        if let Ok(assigned) = outcome {
            // ADR 0017: 予約は既存の名前を奪わない. A row reclaimed to make
            // room is no longer answering, and its name is free again.
            assert!(before.iter().all(|(other, entry)| {
                other == &key
                    || entry.name != assigned.name
                    || assigned.reclaimed.iter().any(|gone| &gone.key == other)
            }));
            assert!(table.get(&key).is_some_and(|entry| entry.run == Some(command)));
        }
    }

    #[kani::proof]
    #[kani::unwind(6)]
    #[kani::solver(minisat)]
    fn rekey_keeps_the_invariant_and_the_name() {
        let mut table = any_table();
        let before = table.clone();
        let from: Key<u8> = kani::any();
        let to: Key<u8> = kani::any();
        let had = before.get(&from).cloned();

        table.rekey(&from, to.clone());

        assert!(table.invariant());
        assert!(table.len() == before.len());
        if let Some(entry) = had
            && before.get(&to).is_none()
        {
            assert!(table.get(&to).is_some_and(|now| now.name == entry.name));
        }
    }

    /// What stopping, releasing and forgetting have in common: rows and
    /// names stay exactly as they were.
    fn same_rows_same_names(before: &Proved, after: &Proved) {
        assert!(after.invariant());
        assert!(names_kept(before, after));
        assert!(after.len() == before.len());
    }

    // One harness per operation rather than one choosing among four: the
    // four in one program took 7 GB to solve, which is the whole of the
    // runner's memory, and each on its own takes a fraction of that.

    #[kani::proof]
    #[kani::unwind(6)]
    #[kani::solver(minisat)]
    fn stop_keeps_the_invariant() {
        let mut table = any_table();
        let before = table.clone();
        let key: Key<u8> = kani::any();
        let now: u64 = kani::any();

        table.stop(&key, now);

        same_rows_same_names(&before, &table);
        assert!(table.get(&key).is_none_or(|entry| !entry.running));
    }

    #[kani::proof]
    #[kani::unwind(6)]
    #[kani::solver(minisat)]
    fn release_keeps_the_invariant() {
        let mut table = any_table();
        let before = table.clone();
        let key: Key<u8> = kani::any();
        let process: Process = kani::any();

        table.release(&key, process);

        same_rows_same_names(&before, &table);
        assert!(
            table
                .get(&key)
                .is_none_or(|entry| !entry.processes.contains(process))
        );
    }

    #[kani::proof]
    #[kani::unwind(6)]
    #[kani::solver(minisat)]
    fn forget_ended_keeps_the_invariant() {
        let mut table = any_table();
        let before = table.clone();
        let ended: Process = kani::any();

        table.forget_ended(|p| p != ended);

        same_rows_same_names(&before, &table);
        assert!(table.iter().all(|(_, entry)| !entry.processes.contains(ended)));
    }

    #[kani::proof]
    #[kani::unwind(6)]
    #[kani::solver(minisat)]
    fn stop_all_keeps_the_invariant() {
        let mut table = any_table();
        let before = table.clone();

        table.stop_all();

        same_rows_same_names(&before, &table);
        assert!(table.iter().all(|(_, entry)| !entry.running));
    }

    #[kani::proof]
    #[kani::unwind(6)]
    #[kani::solver(minisat)]
    fn reclaim_keeps_the_invariant_and_takes_only_what_matches() {
        let mut table = any_table();
        let before = table.clone();
        let mask: u8 = kani::any();

        let mut reclaimed = 0;
        table.reclaim_into(
            |key| key.place & mask != 0,
            |record| {
                assert!(record.key.place & mask != 0);
                reclaimed += 1;
            },
        );

        assert!(table.invariant());
        assert!(names_kept(&before, &table));
        assert!(table.iter().all(|(key, _)| key.place & mask == 0));
        assert!(table.len() + reclaimed == before.len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::name::Origin;

    fn key(branch: &str, dir: &str, port: u16) -> Key {
        Key {
            place: Place {
                worktree: Some(PathBuf::from("/src/shop")),
                branch: Some(branch.into()),
                dir: PathBuf::from(dir),
            },
            slot: Slot::Port(port),
        }
    }

    fn base(branch: &str, subdir: Option<&str>) -> Name {
        Origin::Git {
            repo: "shop".into(),
            branch: Some(branch.into()),
            worktree_dir: "shop".into(),
            subdir: subdir.map(Into::into),
        }
        .base_name()
    }

    fn host(name: &Name) -> String {
        name.host("localhost")
    }

    fn assign(table: &mut Table, key: Key, base: &Name, now: u64) -> Assigned {
        table.assign(key, base, None, now).expect("room")
    }

    #[test]
    fn first_assignment_is_reported_once() {
        let mut table: Table = Table::new();
        assert!(table.is_empty());
        let first = assign(&mut table, key("main", "/src/shop", 0), &base("main", None), 1);
        assert!(first.first);
        assert!(!table.is_empty());

        table.stop(&key("main", "/src/shop", 0), 2);
        let again = assign(&mut table, key("main", "/src/shop", 0), &base("main", None), 3);
        assert!(!again.first);
        assert_eq!(again.name, first.name);
    }

    #[test]
    fn collisions_get_numbered_suffixes_in_order() {
        let mut table: Table = Table::new();
        let a = assign(
            &mut table,
            key("fix/cart", "/src/shop", 0),
            &base("fix/cart", None),
            1,
        );
        let b = assign(
            &mut table,
            key("fix_cart", "/src/shop", 0),
            &base("fix_cart", None),
            2,
        );
        let c = assign(
            &mut table,
            key("fix-cart", "/src/shop", 0),
            &base("fix-cart", None),
            3,
        );
        assert_eq!(host(&a.name), "fix-cart.shop.localhost");
        assert_eq!(host(&b.name), "fix-cart-2.shop.localhost");
        assert_eq!(host(&c.name), "fix-cart-3.shop.localhost");
        assert_eq!(table.get(&key("fix_cart", "/src/shop", 0)).unwrap().base, a.name);
    }

    #[test]
    fn a_base_that_looks_suffixed_still_gets_a_name_of_its_own() {
        let mut table: Table = Table::new();
        let plain = assign(
            &mut table,
            key("release-2", "/src/shop", 0),
            &base("release-2", None),
            1,
        );
        assign(
            &mut table,
            key("release", "/src/shop", 0),
            &base("release", None),
            2,
        );
        assert_eq!(host(&plain.name), "release-2.shop.localhost");
        let second = assign(
            &mut table,
            key("release", "/src/other", 0),
            &base("release", None),
            4,
        );
        assert_eq!(host(&second.name), "release-3.shop.localhost");
        assert!(table.invariant());
    }

    #[test]
    fn second_server_in_the_same_directory_is_numbered() {
        let mut table: Table = Table::new();
        let dir = "/src/shop/apps/api";
        let a = assign(&mut table, key("main", dir, 0), &base("main", Some("api")), 1);
        let b = assign(&mut table, key("main", dir, 1), &base("main", Some("api")), 2);
        assert_eq!(host(&a.name), "api.main.shop.localhost");
        assert_eq!(host(&b.name), "api-2.main.shop.localhost");
    }

    #[test]
    fn stopped_names_still_block_collisions() {
        let mut table: Table = Table::new();
        assign(
            &mut table,
            key("fix/cart", "/src/shop", 0),
            &base("fix/cart", None),
            1,
        );
        table.stop(&key("fix/cart", "/src/shop", 0), 2);
        let b = assign(
            &mut table,
            key("fix_cart", "/src/shop", 0),
            &base("fix_cart", None),
            3,
        );
        assert_eq!(host(&b.name), "fix-cart-2.shop.localhost");
    }

    #[test]
    fn over_the_limit_the_least_recently_used_stopped_name_goes() {
        let mut table: Table<Place, Name, String, 2> = Table::new();
        table
            .assign(key("a", "/src/shop", 0), &base("a", None), None, 1)
            .unwrap();
        table
            .assign(key("b", "/src/shop", 0), &base("b", None), None, 2)
            .unwrap();
        table.stop(&key("a", "/src/shop", 0), 3);
        table.stop(&key("b", "/src/shop", 0), 4);

        let c = table
            .assign(key("c", "/src/shop", 0), &base("c", None), None, 5)
            .unwrap();
        assert_eq!(c.reclaimed.len(), 1);
        assert_eq!(c.reclaimed[0].key, key("a", "/src/shop", 0));
        assert!(table.get(&key("b", "/src/shop", 0)).is_some());
    }

    #[test]
    fn a_table_full_of_running_servers_refuses_rather_than_renaming() {
        let mut table: Table<Place, Name, String, 1> = Table::new();
        table
            .assign(key("a", "/src/shop", 0), &base("a", None), None, 1)
            .unwrap();
        let b = table.assign(key("b", "/src/shop", 0), &base("b", None), None, 2);
        assert_eq!(b, Err(Full));
        assert_eq!(table.len(), 1);
        assert!(table.get(&key("a", "/src/shop", 0)).is_some());
        let said = Full.to_string();
        assert!(said.contains("stop one you no longer use"), "{said}");
        table.stop(&key("a", "/src/shop", 0), 3);
        let b = table.assign(key("b", "/src/shop", 0), &base("b", None), None, 4);
        assert!(b.is_ok(), "the row a stopped server held is the next server's");
    }

    #[test]
    fn a_default_table_is_an_empty_one() {
        let table: Table = Table::default();
        assert!(table.is_empty());
        assert!(table.records().is_empty());
    }

    #[test]
    fn reclaim_removes_all_matching_keys_at_once() {
        let mut table: Table = Table::new();
        assign(&mut table, key("a", "/src/shop", 0), &base("a", None), 1);
        assign(
            &mut table,
            key("a", "/src/shop/apps/api", 0),
            &base("a", Some("api")),
            1,
        );
        assign(&mut table, key("b", "/src/shop", 0), &base("b", None), 1);

        let gone = table.reclaim(|k| k.place.branch.as_deref() == Some("a"));
        assert_eq!(gone.len(), 2);
        assert_eq!(table.len(), 1);
    }

    #[test]
    fn a_name_is_found_again_by_any_process_that_holds_it() {
        let reloader = Process {
            pid: 8519,
            started_at: 1_789_000_000_000_000,
        };
        let worker = Process {
            pid: 8623,
            started_at: 1_789_000_000_400_000,
        };
        let mut table: Table = Table::new();
        let at = key("main", "/src/shop", 8100);
        table
            .assign(at.clone(), &base("main", None), Some(reloader), 1)
            .unwrap();
        table
            .assign(at.clone(), &base("main", None), Some(worker), 1)
            .unwrap();
        table
            .assign(at.clone(), &base("main", None), Some(worker), 2)
            .unwrap();

        let read_back: Table = Table::from_records(table.records());
        assert_eq!(read_back.held_by(reloader, 8100), Some(&at));
        assert_eq!(
            read_back.held_by(worker, 8100),
            Some(&at),
            "recorded once, not twice"
        );
        assert_eq!(read_back.get(&at).unwrap().processes.len(), 2);

        table.release(&at, worker);
        assert_eq!(table.held_by(worker, 8100), None);
        assert_eq!(table.held_by(reloader, 8100), Some(&at));
    }

    #[test]
    fn one_process_on_two_ports_holds_two_names() {
        let both = Process {
            pid: 8519,
            started_at: 1_789_000_000_000_000,
        };
        let mut table: Table = Table::new();
        let web = key("main", "/src/shop", 5173);
        let api = key("main", "/src/shop", 3000);
        table
            .assign(web.clone(), &base("main", None), Some(both), 1)
            .unwrap();
        table
            .assign(api.clone(), &base("main", None), Some(both), 1)
            .unwrap();

        assert_eq!(table.held_by(both, 5173), Some(&web));
        assert_eq!(table.held_by(both, 3000), Some(&api));
        assert_eq!(table.held_by(both, 9999), None);
    }

    #[test]
    fn processes_that_ended_are_forgotten() {
        let alive = Process {
            pid: 1,
            started_at: 10,
        };
        let ended = Process {
            pid: 2,
            started_at: 20,
        };
        let mut table: Table = Table::new();
        let at = key("main", "/src/shop", 8100);
        table
            .assign(at.clone(), &base("main", None), Some(alive), 1)
            .unwrap();
        table
            .assign(at.clone(), &base("main", None), Some(ended), 1)
            .unwrap();

        table.forget_ended(|process| process == alive);
        assert_eq!(table.get(&at).unwrap().processes, Holders::from(vec![alive]));
    }

    #[test]
    fn a_name_held_for_a_run_is_not_among_the_rows_that_are_kept() {
        let mut table: Table = Table::new();
        let started = key("main", "/src/shop", 5173);
        table
            .assign(started.clone(), &base("main", None), None, 1)
            .unwrap();
        let held = Key {
            slot: Slot::Run(Process {
                pid: 8100,
                started_at: 1_789_000_000_000_000,
            }),
            ..started
        };
        let reserved = table
            .reserve(&held, &base("main", None), "pnpm dev".to_owned(), 2)
            .unwrap();

        assert_eq!(
            host(&reserved.name),
            "main-2.shop.localhost",
            "it blocks a collision"
        );
        let entry = table.get(&held).expect("held");
        assert!(!entry.running, "nothing listens on it yet");
        assert_eq!(entry.run.as_deref(), Some("pnpm dev"));
        assert_eq!(table.records().len(), 2);
        let kept = table.kept_records();
        assert_eq!(kept.len(), 1);
        assert!(kept.iter().all(|record| !matches!(record.key.slot, Slot::Run(_))));
    }

    #[test]
    fn records_round_trip() {
        let mut table: Table = Table::new();
        assign(&mut table, key("a", "/src/shop", 0), &base("a", None), 1);
        assign(&mut table, key("b", "/src/shop", 0), &base("b", None), 2);
        let restored: Table = Table::from_records(table.records());
        assert_eq!(restored.records(), table.records());
    }

    #[test]
    fn records_keep_their_shape_on_disk() {
        let mut table: Table = Table::new();
        let at = key("main", "/src/shop", 5173);
        let process = Process {
            pid: 7,
            started_at: 9,
        };
        table.assign(at, &base("main", None), Some(process), 1).unwrap();
        let json = serde_json::to_value(table.records()).unwrap();
        assert_eq!(
            json,
            serde_json::json!([{
                "key": {"worktree": "/src/shop", "branch": "main", "dir": "/src/shop", "slot": {"port": 5173}},
                "entry": {
                    "base": ["main", "shop"], "name": ["main", "shop"], "running": true, "last_used": 1,
                    "processes": [{"pid": 7, "started_at": 9}]
                }
            }])
        );
        let restored: Vec<Record> = serde_json::from_value(json).unwrap();
        assert_eq!(restored, table.records());
    }

    #[test]
    fn loading_past_the_capacity_keeps_the_running_and_the_recent() {
        let mut full: Table = Table::new();
        full.assign(key("a", "/src/shop", 0), &base("a", None), None, 1)
            .unwrap();
        full.assign(key("b", "/src/shop", 0), &base("b", None), None, 2)
            .unwrap();
        full.assign(key("c", "/src/shop", 0), &base("c", None), None, 3)
            .unwrap();
        full.stop(&key("a", "/src/shop", 0), 9);
        full.stop(&key("b", "/src/shop", 0), 4);

        let two: Table<Place, Name, String, 2> = Table::from_records(full.records());
        assert_eq!(two.len(), 2);
        assert!(two.get(&key("c", "/src/shop", 0)).is_some(), "running");
        assert!(
            two.get(&key("a", "/src/shop", 0)).is_some(),
            "stopped, but used last"
        );
        assert!(two.get(&key("b", "/src/shop", 0)).is_none());
        assert!(two.invariant());
    }

    #[test]
    fn loading_past_the_capacity_keeps_the_order_of_the_rows_it_keeps() {
        let mut full: Table = Table::new();
        for (branch, now) in [("a", 1), ("b", 2), ("c", 3), ("d", 4)] {
            full.assign(key(branch, "/src/shop", 0), &base(branch, None), None, now)
                .unwrap();
        }
        full.stop(&key("b", "/src/shop", 0), 9);
        full.stop(&key("c", "/src/shop", 0), 5);
        full.stop(&key("d", "/src/shop", 0), 7);

        let three: Table<Place, Name, String, 3> = Table::from_records(full.records());
        let branches: Vec<_> = three
            .records()
            .into_iter()
            .map(|record| record.key.place.branch.unwrap())
            .collect();
        assert_eq!(branches, ["a", "b", "d"]);
    }

    #[test]
    fn the_invariant_rejects_a_shared_name_and_a_repeated_process() {
        let mut one: Table = Table::new();
        one.assign(key("a", "/src/shop", 0), &base("a", None), None, 1)
            .unwrap();
        let mut twice = one.records();
        twice.push(Record {
            key: key("b", "/src/shop", 0),
            ..twice[0].clone()
        });
        let mut shared: Table = Table::new();
        for (row, record) in shared.rows.iter_mut().zip(twice.clone()) {
            *row = Some(record);
        }
        assert!(!shared.invariant());
        let read_back: Table = Table::from_records(twice);
        assert!(read_back.invariant());
        assert_eq!(read_back.len(), 1);

        let process = Process {
            pid: 7,
            started_at: 9,
        };
        let repeated = Holders([Some(process), Some(process), None, None, None, None, None, None]);
        assert!(!repeated.each_once());
        assert!(Holders([Some(process), None, None, None, None, None, None, None]).each_once());
    }

    fn process(pid: u32) -> Process {
        Process {
            pid,
            started_at: u64::from(pid) * 10,
        }
    }

    #[test]
    fn holders_read_back_drop_a_repeated_process_and_keep_the_first_ones() {
        let mut listed: Vec<serde_json::Value> = (1_u32..=10)
            .map(|pid| serde_json::json!({ "pid": pid, "started_at": u64::from(pid) * 10 }))
            .collect();
        listed.insert(1, serde_json::json!({ "pid": 1, "started_at": 10 }));
        let holders: Holders = serde_json::from_value(serde_json::Value::Array(listed)).unwrap();
        assert_eq!(
            holders.iter().collect::<Vec<_>>(),
            (1..=8).map(process).collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_row_records_the_first_processes_that_listen_for_it_and_no_more() {
        let mut table: Table = Table::new();
        let at = key("main", "/src/shop", 5173);
        for pid in 1..=10 {
            table
                .assign(
                    at.clone(),
                    &base("main", None),
                    Some(process(pid)),
                    u64::from(pid),
                )
                .expect("room");
        }
        let recorded = table.get(&at).unwrap().processes;
        assert_eq!(
            recorded.iter().collect::<Vec<_>>(),
            (1..=8).map(process).collect::<Vec<_>>()
        );
        assert_eq!(table.held_by(process(8), 5173), Some(&at));
        assert_eq!(table.held_by(process(9), 5173), None);
        assert_eq!(table.held_by(process(1), 3000), None, "another port");
    }

    #[test]
    fn a_device_is_kept_until_another_is_known_and_never_makes_a_row() {
        let mut table: Table = Table::new();
        let at = key("main", "/src/shop", 5173);
        assign(&mut table, at.clone(), &base("main", None), 1);
        table.set_device(&at, Some(7));
        assert_eq!(table.get(&at).unwrap().device, Some(7));
        table.set_device(&at, None);
        assert_eq!(
            table.get(&at).unwrap().device,
            Some(7),
            "an unknown device keeps the one recorded"
        );
        table.set_device(&at, Some(9));
        assert_eq!(table.get(&at).unwrap().device, Some(9));

        let elsewhere = key("fix", "/src/shop", 3000);
        table.set_device(&elsewhere, Some(7));
        assert_eq!(table.get(&elsewhere), None);
        assert_eq!(table.records().len(), 1);
    }
}
