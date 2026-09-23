//! The table of assigned names, kept across restarts (ADR 0017).

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::name::{Name, Origin};

/// Number of names kept by default. Past this, stopped names are reclaimed
/// starting from the least recently used.
pub const DEFAULT_LIMIT: usize = 500;

/// What a name is assigned to.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Key {
    /// Worktree root; `None` outside Git.
    pub worktree: Option<PathBuf>,
    /// Branch checked out when the server started; `None` outside Git or on a detached HEAD.
    pub branch: Option<String>,
    /// Working directory of the process.
    pub dir: PathBuf,
    /// Which of the servers in that directory this is.
    pub slot: Slot,
}

/// What tells two servers in one working directory apart.
///
/// The port is what a server has that its neighbour does not. It is not
/// perfectly stable — a dev server whose port is taken moves to the next
/// one — so a server that comes back elsewhere is matched by its name
/// instead and its row is moved to the new port ([`Table::rekey`]).
///
/// It replaces the order in which servers were first seen, which decided
/// nothing about which server was which: two servers in one directory
/// swapped URLs whenever they came up in the other order, silently handing
/// one server's cookies to the other (ADR 0017).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Slot {
    Port(u16),
    /// A row written before jiyu kept the port, kept so that the URLs from
    /// then still work. The next time that server runs, its row moves to
    /// its port.
    Nth(u32),
    /// A name held for the process `jiyu run` is about to become, before
    /// anything listens: the run's mark stands in for the port it does not
    /// have yet (ADR 0025, #148). The row moves to its port when that
    /// server turns up ([`Table::rekey`]).
    ///
    /// It is the one slot that never reaches `assignments.json`
    /// ([`Table::kept_records`]): a reservation is one daemon's promise to
    /// one process, it means nothing to the next daemon, and writing a
    /// shape an older jiyu cannot read would cost the user every name they
    /// have the first time they ran one.
    Run(Process),
}

/// One process, told apart from every other by the microsecond the kernel
/// says it started.
///
/// A pid on its own comes round again, so a pid on its own would hand a
/// name to whatever process wears it next. The start time is what makes
/// the pair name one process and no other for as long as the machine is
/// up, and it survives `exec`; it is the same pair `jiyu run` keys the
/// marks it leaves outside a process on (ADR 0025, #127).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Process {
    pub pid: u32,
    /// Microseconds since the Unix epoch, as
    /// `jiyu_platform::listen::started_at` reads them.
    pub started_at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// The name as built from the origin, before collisions were resolved.
    pub base: Name,
    /// The name actually assigned.
    pub name: Name,
    pub running: bool,
    /// Last time the name was assigned or stopped, in seconds since the Unix epoch.
    pub last_used: u64,
    /// The processes seen listening for this name, kept so that a daemon
    /// starting again can tell a dev server that is new to it from one that
    /// is new (#135).
    ///
    /// A daemon starts with nothing running and reads the branch each
    /// worktree is on now, which is not the branch its dev servers were
    /// started on; naming by that would rename a server that never stopped,
    /// and since ADR 0019 the daemon replaces itself at every upgrade. A
    /// process that is in here is a process this name was already given to,
    /// whatever the key says about the branch.
    ///
    /// It lives in the row rather than in a file of its own so that the two
    /// cannot drift: reclaiming a name takes its processes with it in the
    /// same step, and a row written by a daemon before this one is read with
    /// the name it belongs to. It means nothing after the machine restarts —
    /// pids and start times are gone with it — and then it simply matches
    /// nothing, leaving the names themselves, which do survive.
    ///
    /// Several processes can hold one port, a reloader and the worker it
    /// forked, and they are one server under one name (#130), so they are
    /// all in here: whichever of them a new daemon happens to see first
    /// finds the name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub processes: Vec<Process>,
    /// The command of the `jiyu run` this name was last given to, where one
    /// started it (ADR 0025).
    ///
    /// It is what tells two dev servers in one directory apart before
    /// either has a port. The port does it afterwards, and nothing else
    /// can: they are in the same worktree, on the same branch, in the same
    /// directory, and their names are built from all three, so a name held
    /// for one of them would otherwise be the name the other has been
    /// answering on — a URL in a bookmark, moved to another application
    /// (ADR 0017, #148). The command is what the user typed to start this
    /// server and what they will type again, and `jiyu run` already writes
    /// it into the mark it leaves.
    ///
    /// In the row rather than in a file of its own, for the reason above:
    /// reclaiming a name takes this with it in the same step, and the two
    /// cannot drift. A row from before it was recorded has none and is
    /// matched by its port, as it always was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
}

/// One row of the table, as persisted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub key: Key,
    pub entry: Entry,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Assigned {
    pub name: Name,
    /// True when this key had no name before. Only first assignments are announced (ADR 0018).
    pub first: bool,
    /// Stopped names reclaimed to stay within the limit.
    pub reclaimed: Vec<Record>,
}

#[derive(Clone, Debug)]
pub struct Table {
    entries: BTreeMap<Key, Entry>,
    /// Which row each recorded process holds, so that [`Table::held_by`]
    /// does not read every row to answer.
    ///
    /// The rows are the record — this is only a way back into them, built
    /// from them and rebuilt whenever they are loaded. Asking each row in
    /// turn was what a table of five hundred names could not afford: every
    /// first assignment read the whole table, which made filling one
    /// quadratic and took it past the second the requirements allow
    /// (docs/requirements.md, 規模).
    holders: HashMap<(Process, u16), Key>,
    limit: usize,
}

impl Table {
    pub fn new(limit: usize) -> Self {
        Self {
            entries: BTreeMap::new(),
            holders: HashMap::new(),
            limit,
        }
    }

    pub fn from_records(records: impl IntoIterator<Item = Record>, limit: usize) -> Self {
        let entries: BTreeMap<Key, Entry> = records.into_iter().map(|r| (r.key, r.entry)).collect();
        let holders = index_of(&entries);
        Self {
            entries,
            holders,
            limit,
        }
    }

    pub fn records(&self) -> Vec<Record> {
        self.entries
            .iter()
            .map(|(key, entry)| Record {
                key: key.clone(),
                entry: entry.clone(),
            })
            .collect()
    }

    /// The rows that outlive this daemon: every row but the names held for
    /// a run that has not listened yet ([`Slot::Run`]).
    ///
    /// This is what is written to disk and what the shell hook's list of
    /// repositories is built from. A reservation is not a dev server that
    /// ran; it is a promise made to a process this daemon can still see,
    /// and the next daemon has no way to keep it.
    pub fn kept_records(&self) -> Vec<Record> {
        self.entries
            .iter()
            .filter(|(key, _)| !matches!(key.slot, Slot::Run(_)))
            .map(|(key, entry)| Record {
                key: key.clone(),
                entry: entry.clone(),
            })
            .collect()
    }

    pub fn get(&self, key: &Key) -> Option<&Entry> {
        self.entries.get(key)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&Key, &Entry)> {
        self.entries.iter()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The key of the name `process` was last seen listening for on `port`.
    ///
    /// This is how a daemon recognises a dev server it has already named
    /// after starting again with nothing running (#135). The pair names one
    /// process, so the answer is that server's row whatever branch its
    /// worktree is on now.
    ///
    /// The port is asked for as well because one process can listen on two
    /// of them, and two ports are two dev servers with two names (ADR 0017).
    /// A process cannot move between ports without stopping, so a row that
    /// this process holds on this port is the one it holds now.
    pub fn held_by(&self, process: Process, port: u16) -> Option<&Key> {
        let (key, _) = self.entries.get_key_value(self.holders.get(&(process, port))?)?;
        Some(key)
    }

    /// Marks `key` as running and returns its name, assigning a new one if
    /// the key has none. `process`, where the platform can say which process
    /// this is, is recorded as one of the processes holding the name.
    ///
    /// A new name that collides with any kept name, running or stopped, gets
    /// `-2`, `-3`, ... on its first label.
    pub fn assign(&mut self, key: Key, origin: &Origin, process: Option<Process>, now: u64) -> Assigned {
        self.take(key, origin, process, true, now)
    }

    /// Holds a name for `key` with nothing listening on it yet: the name
    /// `jiyu run` gives the command it is about to start, before that
    /// command has opened a socket for anything to find (#148).
    ///
    /// A held name is a stopped name in every way that shows — it is in the
    /// list, it leads to the guide page, it blocks a collision — and it is
    /// where the URL the child was handed points until the dev server turns
    /// up and its row moves to its port.
    /// The name is new: a held name never takes one another row is
    /// answering on, because there is no telling yet which of the dev
    /// servers in a directory this run will become. The row that already
    /// has that name keeps it, and this one gets `-2` ([`Entry::run`]).
    pub fn reserve(&mut self, key: &Key, origin: &Origin, command: &str, now: u64) -> Assigned {
        let assigned = self.take(key.clone(), origin, None, false, now);
        self.remember_run(key, command);
        assigned
    }

    /// Records that the `jiyu run` for `command` is what started the server
    /// at `key`, so that the next run of the same command in the same
    /// directory is told the name this one answers on (#148).
    pub fn remember_run(&mut self, key: &Key, command: &str) {
        if let Some(entry) = self.entries.get_mut(key) {
            entry.run = Some(command.to_owned());
        }
    }

    fn take(
        &mut self,
        key: Key,
        origin: &Origin,
        process: Option<Process>,
        running: bool,
        now: u64,
    ) -> Assigned {
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.running = running;
            entry.last_used = now;
            if hold(entry, process)
                && let (Some(process), Some(port)) = (process, port_of(&key))
            {
                self.holders.insert((process, port), key);
            }
            return Assigned {
                name: entry.name.clone(),
                first: false,
                reclaimed: Vec::new(),
            };
        }

        let base = origin.base_name();
        let name = self.unique(&base);
        if let (Some(process), Some(port)) = (process, port_of(&key)) {
            self.holders.insert((process, port), key.clone());
        }
        self.entries.insert(
            key,
            Entry {
                base,
                name: name.clone(),
                running,
                last_used: now,
                processes: process.into_iter().collect(),
                run: None,
            },
        );
        let reclaimed = self.reclaim_over_limit();
        Assigned {
            name,
            first: true,
            reclaimed,
        }
    }

    /// Moves the row at `from` to `to`, keeping its name.
    ///
    /// For a server that came back on another port: it is the same server,
    /// in the same place, so it keeps its URL.
    pub fn rekey(&mut self, from: &Key, to: Key) {
        if let Some(entry) = self.entries.remove(from) {
            for process in &entry.processes {
                if let Some(port) = port_of(from) {
                    self.holders.remove(&(*process, port));
                }
                if let Some(port) = port_of(&to) {
                    self.holders.insert((*process, port), to.clone());
                }
            }
            self.entries.insert(to, entry);
        }
    }

    /// Marks `key` as stopped. Its name is kept.
    pub fn stop(&mut self, key: &Key, now: u64) {
        if let Some(entry) = self.entries.get_mut(key) {
            entry.running = false;
            entry.last_used = now;
        }
    }

    /// Forgets that `process` held the name at `key`, because it stopped
    /// listening. What is left is the processes that still hold it.
    pub fn release(&mut self, key: &Key, process: Process) {
        if let Some(entry) = self.entries.get_mut(key) {
            entry.processes.retain(|held| held != &process);
            if let Some(port) = port_of(key) {
                self.holders.remove(&(process, port));
            }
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
        for entry in self.entries.values_mut() {
            entry.processes.retain(|process| alive(*process));
        }
        self.holders = index_of(&self.entries);
    }

    /// Marks every name as stopped, keeping when each was last used.
    pub fn stop_all(&mut self) {
        for entry in self.entries.values_mut() {
            entry.running = false;
        }
    }

    /// Removes every name whose key matches `gone`, in one step.
    pub fn reclaim(&mut self, mut gone: impl FnMut(&Key) -> bool) -> Vec<Record> {
        let keys: Vec<Key> = self.entries.keys().filter(|key| gone(key)).cloned().collect();
        keys.into_iter().filter_map(|key| self.remove(key)).collect()
    }

    fn unique(&self, base: &Name) -> Name {
        let taken = |name: &Name| self.entries.values().any(|entry| &entry.name == name);
        if !taken(base) {
            return base.clone();
        }
        // One more candidate than there are names, so one is free.
        (2..)
            .take(self.entries.len() + 1)
            .map(|n| base.with_suffix(n))
            .find(|name| !taken(name))
            .expect("an unused suffix exists")
    }

    /// Reclaims stopped names, least recently used first, until the table is
    /// within its limit. Running names are never reclaimed, so the table may
    /// stay over the limit.
    fn reclaim_over_limit(&mut self) -> Vec<Record> {
        let mut reclaimed = Vec::new();
        while self.entries.len() > self.limit {
            let oldest = self
                .entries
                .iter()
                .filter(|(_, entry)| !entry.running)
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone());
            match oldest.and_then(|key| self.remove(key)) {
                Some(record) => reclaimed.push(record),
                None => break,
            }
        }
        reclaimed
    }

    fn remove(&mut self, key: Key) -> Option<Record> {
        let entry = self.entries.remove(&key)?;
        if let Some(port) = port_of(&key) {
            for process in &entry.processes {
                self.holders.remove(&(*process, port));
            }
        }
        Some(Record { key, entry })
    }
}

/// The way back from a process to the row it holds, built from the rows.
///
/// Used wherever keeping the index in step one change at a time would be
/// more work than reading the rows again: loading a table, and dropping
/// every process that has ended.
fn index_of(entries: &BTreeMap<Key, Entry>) -> HashMap<(Process, u16), Key> {
    entries
        .iter()
        .flat_map(|(key, entry)| {
            port_of(key)
                .into_iter()
                .flat_map(move |port| entry.processes.iter().map(move |p| ((*p, port), key.clone())))
        })
        .collect()
}

/// The port a row is for, when it has one.
///
/// One process can listen on two ports and then holds two names, so the
/// process alone does not say which row is meant. A row from before jiyu
/// kept the port has none, and neither has a name reserved for a run that
/// has not listened yet; both are found by their key rather than by the
/// process that holds them.
fn port_of(key: &Key) -> Option<u16> {
    match key.slot {
        Slot::Port(port) => Some(port),
        Slot::Nth(_) | Slot::Run(_) => None,
    }
}

/// Records that `process` holds `entry`'s name. A process already recorded
/// is not recorded twice: a daemon reporting a server it already knows is
/// the usual case.
fn hold(entry: &mut Entry, process: Option<Process>) -> bool {
    if let Some(process) = process
        && !entry.processes.contains(&process)
    {
        entry.processes.push(process);
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(branch: &str, dir: &str, port: u16) -> Key {
        Key {
            worktree: Some(PathBuf::from("/src/shop")),
            branch: Some(branch.into()),
            dir: PathBuf::from(dir),
            slot: Slot::Port(port),
        }
    }

    fn origin(branch: &str, subdir: Option<&str>) -> Origin {
        Origin::Git {
            repo: "shop".into(),
            branch: Some(branch.into()),
            worktree_dir: "shop".into(),
            subdir: subdir.map(Into::into),
        }
    }

    fn host(name: &Name) -> String {
        name.host("localhost")
    }

    /// Assigning a name with no process behind it, which is what these
    /// tests are about unless they say otherwise.
    fn assign(table: &mut Table, key: Key, origin: &Origin, now: u64) -> Assigned {
        table.assign(key, origin, None, now)
    }

    #[test]
    fn first_assignment_is_reported_once() {
        let mut table = Table::new(DEFAULT_LIMIT);
        let first = assign(&mut table, key("main", "/src/shop", 0), &origin("main", None), 1);
        assert!(first.first);

        table.stop(&key("main", "/src/shop", 0), 2);
        let again = assign(&mut table, key("main", "/src/shop", 0), &origin("main", None), 3);
        assert!(!again.first);
        assert_eq!(again.name, first.name);
    }

    #[test]
    fn collisions_get_numbered_suffixes_in_order() {
        let mut table = Table::new(DEFAULT_LIMIT);
        let a = assign(
            &mut table,
            key("fix/cart", "/src/shop", 0),
            &origin("fix/cart", None),
            1,
        );
        let b = assign(
            &mut table,
            key("fix_cart", "/src/shop", 0),
            &origin("fix_cart", None),
            2,
        );
        let c = assign(
            &mut table,
            key("fix-cart", "/src/shop", 0),
            &origin("fix-cart", None),
            3,
        );
        assert_eq!(host(&a.name), "fix-cart.shop.localhost");
        assert_eq!(host(&b.name), "fix-cart-2.shop.localhost");
        assert_eq!(host(&c.name), "fix-cart-3.shop.localhost");
        assert_eq!(table.get(&key("fix_cart", "/src/shop", 0)).unwrap().base, a.name);
    }

    #[test]
    fn second_server_in_the_same_directory_is_numbered() {
        let mut table = Table::new(DEFAULT_LIMIT);
        let dir = "/src/shop/apps/api";
        let a = assign(&mut table, key("main", dir, 0), &origin("main", Some("api")), 1);
        let b = assign(&mut table, key("main", dir, 1), &origin("main", Some("api")), 2);
        assert_eq!(host(&a.name), "api.main.shop.localhost");
        assert_eq!(host(&b.name), "api-2.main.shop.localhost");
    }

    #[test]
    fn stopped_names_still_block_collisions() {
        let mut table = Table::new(DEFAULT_LIMIT);
        assign(
            &mut table,
            key("fix/cart", "/src/shop", 0),
            &origin("fix/cart", None),
            1,
        );
        table.stop(&key("fix/cart", "/src/shop", 0), 2);
        let b = assign(
            &mut table,
            key("fix_cart", "/src/shop", 0),
            &origin("fix_cart", None),
            3,
        );
        assert_eq!(host(&b.name), "fix-cart-2.shop.localhost");
    }

    #[test]
    fn over_the_limit_the_least_recently_used_stopped_name_goes() {
        let mut table = Table::new(2);
        assign(&mut table, key("a", "/src/shop", 0), &origin("a", None), 1);
        assign(&mut table, key("b", "/src/shop", 0), &origin("b", None), 2);
        table.stop(&key("a", "/src/shop", 0), 3);
        table.stop(&key("b", "/src/shop", 0), 4);

        let c = assign(&mut table, key("c", "/src/shop", 0), &origin("c", None), 5);
        assert_eq!(c.reclaimed.len(), 1);
        assert_eq!(c.reclaimed[0].key, key("a", "/src/shop", 0));
        assert!(table.get(&key("b", "/src/shop", 0)).is_some());
    }

    #[test]
    fn running_names_are_never_reclaimed_even_over_the_limit() {
        let mut table = Table::new(1);
        assign(&mut table, key("a", "/src/shop", 0), &origin("a", None), 1);
        let b = assign(&mut table, key("b", "/src/shop", 0), &origin("b", None), 2);
        assert!(b.first);
        assert!(b.reclaimed.is_empty());
        assert_eq!(table.len(), 2);
    }

    #[test]
    fn reclaim_removes_all_matching_keys_at_once() {
        let mut table = Table::new(DEFAULT_LIMIT);
        assign(&mut table, key("a", "/src/shop", 0), &origin("a", None), 1);
        assign(
            &mut table,
            key("a", "/src/shop/apps/api", 0),
            &origin("a", Some("api")),
            1,
        );
        assign(&mut table, key("b", "/src/shop", 0), &origin("b", None), 1);

        let gone = table.reclaim(|k| k.branch.as_deref() == Some("a"));
        assert_eq!(gone.len(), 2);
        assert_eq!(table.len(), 1);
    }

    /// The processes holding a name are what a daemon starting again looks
    /// the name up by (#135). They are recorded as each process appears,
    /// forgotten as each stops, and they survive being written out and read
    /// back, which is the whole point of keeping them in the row.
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
        let mut table = Table::new(DEFAULT_LIMIT);
        let at = key("main", "/src/shop", 8100);
        table.assign(at.clone(), &origin("main", None), Some(reloader), 1);
        table.assign(at.clone(), &origin("main", None), Some(worker), 1);
        table.assign(at.clone(), &origin("main", None), Some(worker), 2);

        let read_back = Table::from_records(table.records(), DEFAULT_LIMIT);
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

    /// One process can listen on two ports, and two ports are two dev
    /// servers with two names (ADR 0017). Finding a name by the process
    /// alone would hand both of them the first name.
    #[test]
    fn one_process_on_two_ports_holds_two_names() {
        let both = Process {
            pid: 8519,
            started_at: 1_789_000_000_000_000,
        };
        let mut table = Table::new(DEFAULT_LIMIT);
        let web = key("main", "/src/shop", 5173);
        let api = key("main", "/src/shop", 3000);
        table.assign(web.clone(), &origin("main", None), Some(both), 1);
        table.assign(api.clone(), &origin("main", None), Some(both), 1);

        assert_eq!(table.held_by(both, 5173), Some(&web));
        assert_eq!(table.held_by(both, 3000), Some(&api));
        assert_eq!(table.held_by(both, 9999), None);
    }

    /// A process that ended while no daemon was watching holds nothing.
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
        let mut table = Table::new(DEFAULT_LIMIT);
        let at = key("main", "/src/shop", 8100);
        table.assign(at.clone(), &origin("main", None), Some(alive), 1);
        table.assign(at.clone(), &origin("main", None), Some(ended), 1);

        table.forget_ended(|process| process == alive);
        assert_eq!(table.get(&at).unwrap().processes, [alive]);
    }

    /// A name held for a run is in the table, where it blocks a collision
    /// and shows in the list, and nowhere else. Writing it would put a slot
    /// an older jiyu cannot read in `assignments.json`, and an unreadable
    /// file costs the user every name they have (`jiyu::store`).
    #[test]
    fn a_name_held_for_a_run_is_not_among_the_rows_that_are_kept() {
        let mut table = Table::new(DEFAULT_LIMIT);
        let started = key("main", "/src/shop", 5173);
        table.assign(started.clone(), &origin("main", None), None, 1);
        let held = Key {
            slot: Slot::Run(Process {
                pid: 8100,
                started_at: 1_789_000_000_000_000,
            }),
            ..started
        };
        let reserved = table.reserve(&held, &origin("main", None), "pnpm dev", 2);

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
        let mut table = Table::new(DEFAULT_LIMIT);
        assign(&mut table, key("a", "/src/shop", 0), &origin("a", None), 1);
        assign(&mut table, key("b", "/src/shop", 0), &origin("b", None), 2);
        let restored = Table::from_records(table.records(), DEFAULT_LIMIT);
        assert_eq!(restored.records(), table.records());
    }
}
