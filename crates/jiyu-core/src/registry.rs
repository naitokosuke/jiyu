//! Running dev servers tied to their names in the assignment table.

use std::collections::BTreeMap;

use crate::devcmd;
use crate::name::{Name, Origin};
use crate::server::{Placement, ServerId, Upstream};
use crate::table::{Assigned, Entry, Full, Key, Place, Process, Record, Slot, Table};

/// A dev server that is running and has a name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Running {
    pub key: Key,
    pub name: Name,
    pub origin: Origin,
    pub upstream: Upstream,
    pub process_name: String,
    /// Which process this is, where the platform can say; the table records
    /// it beside the name so that the next daemon knows this server by it
    /// (#135).
    pub process: Option<Process>,
    /// When this process was first seen listening, in seconds since the
    /// Unix epoch.
    ///
    /// Several processes can hold one port — a reloader and the worker it
    /// forked — and this is what tells the supervisor from its workers:
    /// the supervisor was there first and is still there after a reload
    /// (#130).
    pub since: u64,
}

/// What came of a dev server being seen listening.
pub struct Up {
    pub assigned: Assigned,
    /// Another process of the same server was already listening on this
    /// port, so its URL was serving before this one appeared and nothing
    /// changed for the user.
    pub joined: bool,
    /// The table moved, so what is kept on disk has to be written again.
    ///
    /// False for the one path that answers without touching anything: a
    /// process already recorded as listening on this port, reported a
    /// second time. That is not the everyday path — the detector reports a
    /// server once, when it appears (ADR 0007) — but the core says "save
    /// this" from what comes back here, and a flag that is true whether or
    /// not anything happened cannot be read to find out whether anything
    /// did (#219).
    pub changed: bool,
}

/// What came of a listening process going away.
pub struct Stopped {
    pub running: Running,
    /// No other process of the same server is left listening, so the URL
    /// has stopped serving and its name is kept as stopped.
    pub last: bool,
}

/// A name held for a run that has not listened yet (#148).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Reservation {
    /// The row holding the name: the one this command used last time, or
    /// the one made for this run.
    key: Key,
    /// A name was made for this run rather than found. It is the first time
    /// this URL exists, and the dev server that comes to wear it is what is
    /// announced (ADR 0018) — the promise itself is not, because nothing
    /// answers on it yet.
    first: bool,
    /// The command the run was given, recorded on whichever row its dev
    /// server ends up with, so that the next run of it is recognised
    /// ([`Entry::run`]).
    command: String,
}

/// What is behind a listening dev server: which process it is, and which
/// `jiyu run` put it there.
///
/// The two are read from the same lineage at the same moment, and both say
/// which server this is rather than what it is, so they travel together.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Behind {
    /// The listening process, where the platform can say which it is. The
    /// table records it beside the name, so that the next daemon knows this
    /// server by it (#135).
    pub process: Option<Process>,
    /// The mark of the `jiyu run` that started it, where one did
    /// (ADR 0025). The name that run was promised waits under this mark
    /// until the port it was made for turns up (#148).
    pub run: Option<Process>,
}

/// What came of `jiyu run` asking for a name before it started a command.
pub struct Reserved {
    pub name: Name,
    /// Stopped names reclaimed to stay within the limit.
    pub reclaimed: Vec<Record>,
}

/// Whether the place a row was assigned to is still there (ADR 0017).
///
/// An unmounted drive, a network volume that dropped, a container's bind
/// mount that is not there right now: the directory answers "no" to
/// `exists()`, and so would a directory that was deleted. They are not the
/// same. A place that is only out of reach keeps its rows, which nothing
/// reclaims and nothing takes over; a place that is gone gives them up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presence {
    /// The directory, the worktree and the branch are all there.
    Present,
    /// The directory is not there, but neither is the file system it was
    /// on: what it was assigned on has been unmounted, not deleted.
    Unreachable,
    /// The directory, the worktree or the branch was deleted.
    Gone,
}

/// The question the registry asks about a row's place, answered by whoever
/// can look at the file system and at Git ([`Registry::asking`]).
pub type Ask = fn(&Key, &Entry) -> Presence;

#[derive(Debug)]
pub struct Registry {
    table: Table,
    running: BTreeMap<ServerId, Running>,
    /// Names promised to a run before its dev server listens, by the mark
    /// that run left outside its process (ADR 0025, #148).
    ///
    /// It lives here rather than in the table because it is this daemon's
    /// promise to a process this daemon can still ask about. The rows it
    /// holds are in the table, where everything else that decides a name
    /// can see them.
    reserved: BTreeMap<Process, Reservation>,
    /// Whether the place a row was assigned to is still there
    /// ([`Registry::asking`]).
    presence: Ask,
}

impl Registry {
    /// Starts from a table loaded from disk. Nothing is running yet, whatever
    /// the table says, because the servers it saw belong to a previous run.
    ///
    /// The processes each row records are kept: a dev server that outlived
    /// the daemon before this one is still listening, and that is how it is
    /// recognised rather than named again ([`Registry::up`], #135).
    pub fn new(table: Table) -> Self {
        Self::asking(table, |_, _| Presence::Present)
    }

    /// The same, asking `presence` whether the place a row was assigned to
    /// is still there, out of reach, or gone.
    ///
    /// A worktree that moved is the same worktree, and the absolute paths in
    /// a key are the only thing that says otherwise: the same repository on
    /// the same branch in a new place has the same name and a different key,
    /// so the row it left behind held the plain name and the new one earned
    /// a `-2` that never came off (#190). The rows left behind are what this
    /// question is for.
    ///
    /// It is asked and not worked out here because the answer is a look at
    /// the file system and at Git, and this crate does no I/O. The daemon
    /// gives `jiyu_detect::git::presence`; [`Registry::new`] answers
    /// "still there" for every row, which is what a table on its own can
    /// know, and a test names the places it made gone itself — a test that
    /// read the real environment is what broke #162 on Linux.
    pub fn asking(mut table: Table, presence: Ask) -> Self {
        table.stop_all();
        Self {
            table,
            running: BTreeMap::new(),
            reserved: BTreeMap::new(),
            presence,
        }
    }

    pub fn table(&self) -> &Table {
        &self.table
    }

    pub fn running(&self) -> impl Iterator<Item = (&ServerId, &Running)> {
        self.running.iter()
    }

    /// Records that `id` answers HTTP and gives it a name. Calling this again
    /// for a server that is already running changes nothing.
    pub fn up(
        &mut self,
        id: ServerId,
        behind: Behind,
        placement: Placement,
        upstream: Upstream,
        process_name: String,
        now: u64,
    ) -> Result<Up, Full> {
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

        let here = Key {
            place: Place {
                worktree: placement.worktree,
                branch: placement.branch,
                dir: placement.dir,
            },
            slot: Slot::Port(id.port),
        };
        let base = placement.origin.base_name();
        let device = placement.device;
        // A dev server that was already listening when this daemon started
        // is not a dev server that started. The branch above is the one its
        // worktree is on at this moment, which is not the one it was on when
        // the server started, and the URL changes when the dev server is
        // started again, not when the daemon is (requirements: URL の割り当て,
        // ADR 0017, #135). The table knows this process, so its row is that
        // server's row and is taken as it stands — the branch in the key is
        // still the one the server started on, and `jiyu ls` says which
        // branch the worktree is on now.
        //
        // What it does not reach is a process no daemon ever recorded: a
        // forking server that replaced its worker while no daemon was
        // watching brings back a process jiyu has never seen. That worker
        // takes a row of its own, so the port shows twice in the list until
        // its supervisor stops — but the supervisor is recognised, so the
        // URL the user has goes on reaching the server, which is what the
        // requirement is about.
        let key = match process.and_then(|process| self.table.held_by(process, id.port)) {
            Some(known) => known.clone(),
            None => here,
        };
        // A second process on the same port, in the same place, is the same
        // server seen twice: a reloader and its worker share the socket, so
        // they share the key and therefore the URL (#130).
        let joined = self.holders(&key).next().is_some();
        // The name this run was promised is waiting under its mark, and this
        // is the port that promise was made for. One run can start two dev
        // servers, and only the first of them wears the name: the promise is
        // taken here and the second is named as any other server is (#148).
        let held = run.and_then(|mark| self.reserved.remove(&mark));
        // A port that already has a row keeps it. That row is the URL this
        // port has been answering on across restarts, which is the promise
        // ADR 0017 makes to whoever wrote it down, and it outranks a name
        // held a few seconds ago for a server that had no port yet.
        let promised = held.as_ref().filter(|_| self.table.get(&key).is_none());
        // The same server on another port, or from before jiyu kept ports,
        // takes its old row with it rather than a new name.
        if self.table.get(&key).is_none()
            && let Some(old) = promised
                .map(|held| held.key.clone())
                .or_else(|| self.free_row_here(&key, &base))
        {
            self.table.rekey(&old, key.clone());
        }
        let mut assigned = self.table.assign(key.clone(), &base, process, now)?;
        // Read now, while the place is there: it is what the question
        // "deleted, or unmounted?" is answered against later.
        self.table.set_device(&key, device);
        // A promised row is already in the table, so assigning finds it and
        // calls the name old. It is new if the promise made it, and this is
        // the moment ADR 0018 announces — the promise itself was not, with
        // nothing answering on it yet.
        assigned.first |= promised.is_some_and(|held| held.first);
        if let Some(held) = held {
            // Whichever row this server ended up with is the row that
            // command answers on, which is how the next run of it is
            // recognised — including the run whose promise this port's own
            // row has just overridden, so that it is right from now on.
            self.table.remember_run(&key, held.command.clone());
            self.drop_unused(&held.key, &key);
        }
        let running = Running {
            key,
            name: assigned.name.clone(),
            origin: placement.origin,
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

    /// Holds a name for the process `jiyu run` is about to become, so that
    /// the command it starts is told its own URL before it listens (#148).
    ///
    /// The name is the one this command answered on the last time it was
    /// run here, and a new name when it has not been run here before. What
    /// it is never is a name some other row is answering on: the port is
    /// what tells two dev servers in one directory apart, and there is no
    /// port yet, so a name taken on a guess would be a URL in a bookmark
    /// moved to the other application (ADR 0017, [`Entry::run`]).
    ///
    /// `mark` is what the run left outside its process (ADR 0025), and it is
    /// what the dev server is recognised by when it finally listens, however
    /// far below the run it turns out to be.
    pub fn reserve(
        &mut self,
        mark: Process,
        command: String,
        placement: Placement,
        now: u64,
    ) -> Result<Reserved, Full> {
        let here = Key {
            place: Place {
                worktree: placement.worktree,
                branch: placement.branch,
                dir: placement.dir,
            },
            slot: Slot::Run(mark),
        };
        let base = placement.origin.base_name();
        if let Some(old) = self.row_for_run(&here, &base, &command) {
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
        let assigned = self.table.reserve(&here, &base, command.clone(), now)?;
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

    /// Removes a row made to hold a name that was not used after all.
    ///
    /// It happens when the port the run turned up on had a row of its own,
    /// which outranks the promise. What was held is then a name nothing
    /// will ever answer on, and its run is still going, so nothing would
    /// sweep it for as long as that dev server lives.
    fn drop_unused(&mut self, held: &Key, used: &Key) {
        if held != used && matches!(held.slot, Slot::Run(_)) {
            self.table.reclaim(|key| key == held);
        }
    }

    /// Drops the promises whose process has ended, and with them the rows
    /// made to hold their names; the rows they only borrowed are left as the
    /// stopped names they were.
    ///
    /// A promise lives exactly as long as the mark it was made against. The
    /// marks are swept by the next `jiyu run` (ADR 0025) and so is this, at
    /// the next reservation: a command that dies while building leaves a
    /// name behind for as long as it leaves a mark behind, and no longer.
    pub fn sweep_reserved(&mut self, mut alive: impl FnMut(Process) -> bool) -> Vec<Record> {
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

    /// Records that `id` stopped. Once its last process is gone, its name is
    /// kept as stopped.
    ///
    /// A dev server that reloads by forking loses a process at every reload
    /// while its port never stops being held, so the name it answers on is
    /// only stopped when nothing is left listening on it (#130).
    pub fn down(&mut self, id: ServerId, now: u64) -> Option<Stopped> {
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

    /// The processes listening for the server at `key`.
    fn holders(&self, key: &Key) -> impl Iterator<Item = (&ServerId, &Running)> {
        self.running.iter().filter(move |(_, r)| &r.key == key)
    }

    /// Reclaims the stopped names whose keys match `gone`. Names of running
    /// servers are kept even if their directory disappeared, because the
    /// server still answers on them.
    pub fn reclaim(&mut self, mut gone: impl FnMut(&Key) -> bool) -> Vec<Record> {
        let running: Vec<Key> = self.running.values().map(|r| r.key.clone()).collect();
        self.table.reclaim(|key| !running.contains(key) && gone(key))
    }

    /// The row of a server that is this one, seen at another port: the same
    /// place, or the place this one moved from, under the same name before
    /// collisions were resolved.
    ///
    /// The name is what identifies it. Two servers in one directory that
    /// answer to the same name are the case the port is there to tell
    /// apart, so the most recently used row wins and the other keeps its
    /// own.
    ///
    /// A row of this place wins over one left behind, because for that one
    /// the paths still match and nothing has to be inferred. Among the rows
    /// left behind, the one that was on this very port wins: a move does not
    /// change a dev server's port, so without asking, which of two such rows
    /// the first server to come back takes would be decided by nothing, and
    /// the API would answer on the web app's URL with the cookies that go
    /// with it — the swap the port was put in the key to end.
    fn free_row_here(&self, key: &Key, base: &Name) -> Option<Key> {
        let free = self.free_rows(key, base);
        if let Some(here) = latest(free.here.into_iter()) {
            return Some(here);
        }
        let left = self.left_behind(free.elsewhere);
        latest(left.iter().copied().filter(|(old, _)| old.slot == key.slot))
            .or_else(|| latest(left.into_iter()))
    }

    /// The row the run of `command` is about to become.
    ///
    /// The command is the one thing that says, before any port exists, which
    /// of the dev servers in a directory a run is about to be: the user
    /// starts each of them with a command of its own, and starts it again
    /// with the same one. A row of this place that no run has been recorded
    /// for is not this run's — it may be the other server's, waiting for the
    /// port it has always had ([`Entry::run`], #148).
    ///
    /// "The same one" is the command as [`devcmd::identity`] reads it, and
    /// not the line character for character. The user adds `--port=8001` to
    /// a command they have been running for weeks, and it is still that dev
    /// server; comparing the lines whole made it a new one, with a new URL
    /// and a new tab (#191).
    ///
    /// A row this place left behind when it moved is taken even by a run
    /// whose command it says nothing about. Nothing will ever come back to
    /// it — its directory is gone — so it is not the kept row #148 is about,
    /// and leaving it to block the name would hand this run a `-2` for a
    /// collision with itself (#190).
    fn row_for_run(&self, key: &Key, base: &Name, command: &str) -> Option<Key> {
        let id = devcmd::identity(command);
        let ran = |(_, entry): &(&Key, &Entry)| {
            entry
                .run
                .as_deref()
                .is_some_and(|last| devcmd::identity(last) == id)
        };
        let free = self.free_rows(key, base);
        if let Some(here) = latest(free.here.iter().copied().filter(&ran)) {
            return Some(here);
        }
        let left = self.left_behind(free.elsewhere);
        latest(left.iter().copied().filter(&ran)).or_else(|| latest(left.into_iter()))
    }

    /// The rows under `base` that nothing running and nothing promised is
    /// using, sorted into the ones of this place and the ones elsewhere.
    ///
    /// Both come out of one pass. The table holds five hundred names and
    /// every first assignment reads it, so a second pass for the rows
    /// elsewhere took filling one from 81 ms to 111 ms — the same quadratic
    /// [`Table::held_by`] was given an index to stay out of
    /// (`jiyu/tests/scale.rs`, requirements: 規模).
    ///
    /// A row a run has been promised counts as in use, or the second of two
    /// runs started before either listens would be handed the name the first
    /// is already carrying in its environment (#148).
    fn free_rows(&self, key: &Key, base: &Name) -> Free<'_> {
        let running: Vec<&Key> = self.running.values().map(|r| &r.key).collect();
        let promised: Vec<&Key> = self.reserved.values().map(|held| &held.key).collect();
        let mut free = Free::default();
        for (old, entry) in self.table.iter() {
            if &entry.base != base || running.contains(&old) || promised.contains(&old) {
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
    fn left_behind<'a>(&self, elsewhere: Vec<(&'a Key, &'a Entry)>) -> Vec<(&'a Key, &'a Entry)> {
        let presence = self.presence;
        elsewhere
            .into_iter()
            .filter(|(old, entry)| presence(old, entry) == Presence::Gone)
            .collect()
    }
}

/// The free rows under one name, by whether they are of the place that is
/// asking ([`Registry::free_rows`]).
#[derive(Default)]
struct Free<'a> {
    /// Same worktree, same branch, same directory.
    here: Vec<(&'a Key, &'a Entry)>,
    /// Somewhere else. Whether that somewhere is still there is asked
    /// afterwards and only where it matters ([`Registry::left_behind`]).
    elsewhere: Vec<(&'a Key, &'a Entry)>,
}

/// The most recently used of some rows, which is the one a dev server
/// coming back is most likely to be ([`Registry::free_row_here`]).
fn latest<'a>(rows: impl Iterator<Item = (&'a Key, &'a Entry)>) -> Option<Key> {
    rows.max_by_key(|(_, entry)| entry.last_used)
        .map(|(old, _)| old.clone())
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::server::Scheme;

    fn placement(dir: &str) -> Placement {
        on_branch(dir, "main")
    }

    /// The same worktree after it moved: `git worktree move`, an
    /// `mv ~/src/shop ~/work/shop`, or one rename of a `ghq` root. The
    /// repository and the branch are what they were, so the name is, and
    /// only the paths differ (#190).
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

    /// Git's answer for the tests that move a worktree: `/src/shop` is the
    /// place they moved away from, and every other place is where it was.
    ///
    /// Written out rather than read from the machine — a test that read the
    /// real environment is what broke #162 on Linux — and a `fn` so that it
    /// fits where the daemon's own answer fits.
    fn the_old_place_is_gone(key: &Key, _: &Entry) -> Presence {
        if key.place.worktree.as_deref() == Some(Path::new("/src/shop")) {
            Presence::Gone
        } else {
            Presence::Present
        }
    }

    /// The old place is on a drive that is unplugged right now: not there,
    /// and not deleted either.
    fn the_old_place_is_unreachable(key: &Key, _: &Entry) -> Presence {
        if key.place.worktree.as_deref() == Some(Path::new("/src/shop")) {
            Presence::Unreachable
        } else {
            Presence::Present
        }
    }

    /// Where a server runs, as the detector reads it: `branch` is whatever
    /// the worktree has checked out at that moment.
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

    /// A process, as the platform reads it: the pid and the microsecond it
    /// started.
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

    /// A dev server with no `jiyu run` behind it, which is what these tests
    /// are about unless they say otherwise.
    fn alone(process: Option<Process>) -> Behind {
        Behind { process, run: None }
    }

    /// A dev server the `jiyu run` wearing `mark` started.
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

    /// The same as [`up`], for a place the helper above cannot make: a
    /// worktree somewhere else.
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

    /// `jiyu run -- <command>` in `dir`, asking for the name of the dev
    /// server it is about to start.
    fn reserve(registry: &mut Registry, mark: Process, command: &str, dir: &str, now: u64) -> Reserved {
        registry
            .reserve(mark, command.to_owned(), placement(dir), now)
            .unwrap()
    }

    /// A dev server that a `jiyu run` wearing `mark` started, however far
    /// below that run it turns out to be.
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

    /// Two servers in one directory used to be told apart by which came up
    /// first, so starting them again in the other order swapped their URLs
    /// — the API answering on the web app's name, with the cookies that go
    /// with it, and no notice because neither name was new.
    #[test]
    fn two_servers_in_one_directory_keep_their_own_names_whatever_the_order() {
        let mut registry = Registry::new(Table::new());
        let web = up(&mut registry, id(1, 5173), "/src/shop", 1);
        let api = up(&mut registry, id(2, 3000), "/src/shop", 1);
        assert_ne!(web.name, api.name);

        registry.down(id(1, 5173), 2);
        registry.down(id(2, 3000), 2);

        // The API happens to answer first this time.
        let api_again = up(&mut registry, id(3, 3000), "/src/shop", 3);
        let web_again = up(&mut registry, id(4, 5173), "/src/shop", 3);
        assert_eq!(api_again.name, api.name, "the API kept its own URL");
        assert_eq!(web_again.name, web.name, "and so did the web app");
        assert!(!api_again.first && !web_again.first);
    }

    /// A dev server whose port was taken moves to the next one. It is the
    /// same server in the same place, so it keeps its URL.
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

    /// A reloader and the worker it forked hold one port between them, so
    /// they are one server: the second process to appear joins the first
    /// rather than getting its own name, and the name is only stopped when
    /// the last of them goes (#130).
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

        // A reload replaces the worker. The port never stops being held, so
        // the name is not stopped in between.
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

    /// The daemon restarting is not the dev server restarting. A server that
    /// never stopped keeps its URL, even though its worktree has moved to
    /// another branch since and the new daemon reads that branch — which is
    /// what gave one Python server three names in a morning (#135).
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

        // The daemon is replaced — an upgrade does this by itself (ADR 0019)
        // — and the worktree has moved to another branch meanwhile. The
        // server did not stop: the same process is still listening.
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

    /// The other half of the rule: a dev server that really is started again,
    /// on a worktree that has moved to another branch, is named for the
    /// branch it started on (requirements: URL の割り当て). The pid comes
    /// round again here, which is why the start time is recorded with it.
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

    /// A forking dev server holds its port with several processes, and which
    /// of them a new daemon sees first is not decided by anything. Whichever
    /// it is finds the name, and the other joins it rather than taking a
    /// second name for the same port (#130, #135).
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

        // The worker, not the reloader, is the first one the new daemon
        // hears about.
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

    /// Two dev servers that used one port at different times are two
    /// servers. Handing the first one's name to the second would be worse
    /// than a name that changes, so the row is found by the process that
    /// holds it and not by the port it holds.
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

        // The daemon is replaced while the second server is still running.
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

    /// Where the platform cannot say when a process started, nothing is
    /// recorded and nothing is recognised: the branch read now names the
    /// server, as it did before.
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

    /// The whole of #148: the name a run is told before it starts is the
    /// name its dev server answers on, and it is still the first assignment
    /// when that server finally listens — the page that publishes the URL
    /// has it from the start, and the notification still arrives.
    #[test]
    fn the_name_a_run_is_told_is_the_one_its_dev_server_gets() {
        let mut registry = Registry::new(Table::new());
        let mark = process(8100, 1_789_000_000_000_000);
        let told = reserve(&mut registry, mark, "pnpm dev", "/src/shop/laravel", 1);
        assert_eq!(host(&told.name), "laravel.main.shop.localhost");

        // `pnpm dev` builds first, so Vite listens seconds later and several
        // processes below the run.
        let up = up_under(&mut registry, id(9001, 5174), mark, "/src/shop/laravel", 9);
        assert_eq!(up.assigned.name, told.name);
        assert!(up.assigned.first, "the URL is new, so it is announced");
        assert_eq!(registry.table().len(), 1, "the held row moved to its port");
    }

    /// The reason the name cannot be worked out before the port is seen:
    /// two servers in one directory differ by nothing else, and the second
    /// gets a suffix. Holding the name is what settles it in advance, so
    /// two runs started before either listens cannot be told the same URL.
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

    /// A run that starts two dev servers has one name to give. The first to
    /// listen wears it; the second is named the way any other server is,
    /// rather than being handed a URL another server already answers on.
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

    /// Starting the same dev server again is what keeps a URL (ADR 0017),
    /// and asking for its name in advance must not be what breaks that: the
    /// second run of a command is told the name the first one answered on,
    /// not a numbered one.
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

        // The port it comes back on is not the one it had, which is the
        // ordinary case for a dev server whose port was taken.
        let up = up_under(&mut registry, id(5, 5175), again, "/src/shop/laravel", 5);
        assert_eq!(up.assigned.name, before.name);
        assert!(!up.assigned.first, "the URL existed, so nothing is announced");
        assert_eq!(registry.table().len(), 1, "one row, moved to the new port");
    }

    /// Measured on a real Mac while reviewing #148. A Laravel application's
    /// two dev servers are in one directory, under one name before
    /// collisions are resolved, and one of them had been answering on
    /// `laravel.…` on port 8001. Holding a name for the other on a guess
    /// took that row with it, and the URL in the bookmark started answering
    /// the other application — the one thing ADR 0017 promises will not
    /// happen.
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

        // Both rows now know the command that started them, so the round
        // after this one tells both runs the name they answer on, whichever
        // of them asks first.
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

    /// The row a promise only borrowed is the user's from before, and it
    /// stays where it is when the promise is not used.
    ///
    /// Two commands have each answered here, so a reservation for one of
    /// them points at that command's own row rather than at a row made for
    /// the run (ADR 0017: 予約は既存の名前を奪わない). If its dev server
    /// then turns up on the *other* port, that port's row wins, and the
    /// borrowed row must be left alone: it is a stopped URL a user may have
    /// written down, and reclaiming it would take the URL away without
    /// anything saying so. Only a row made for a run and then not used is
    /// dropped, and that row is the one under a `Run` slot.
    #[test]
    fn a_borrowed_row_is_left_where_it_is_when_the_run_lands_somewhere_else() {
        let mut registry = Registry::new(Table::new());
        // Both were started by a run, so both rows know their command and
        // a later reservation can find them.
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

        // The run's reservation borrows the row this command answered on,
        // which is a real row under a port, not one made for the run.
        let again = process(5, 50);
        let told = reserve(&mut registry, again, "pnpm dev", "/src/shop/laravel", 4);
        assert_eq!(told.name, vite.name, "borrowed, not made");
        assert_eq!(registry.table().len(), 2, "nothing was made to hold it");

        // It comes up on the other port, which has a row of its own and
        // keeps it.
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

    /// A promise lives as long as the mark it was made against (ADR 0025).
    /// A build that fails leaves a name behind for no server, so the next
    /// reservation sweeps it — and a name the run only borrowed stays where
    /// it was, because that one is the user's from before.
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

    /// A server nobody promised anything to must not walk off with a name a
    /// run is carrying in its environment, even from the same directory.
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

    /// The regression this file exists to hold: a name is never held on a
    /// guess. A stopped row answering on `main.…` came from somewhere —
    /// another dev server in the same directory, or the same one before
    /// `jiyu run` was put in front of it — and a run that cannot show it
    /// started that server takes a number instead.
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

    /// The whole of #191: the user adds `--port=8001` to the command they
    /// have been starting this dev server with for weeks, and it is the same
    /// dev server. The stored line was compared character for character, so
    /// it was a new one — a new URL, a new tab, a notification — while the
    /// URL in the bookmark sat in the stopped list.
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

    /// The half of #191 the first attempt missed, found by running it: a dev
    /// server whose port arrives as a plain argument and not as an option.
    /// Reading every word before the first option put the port in the
    /// identity, so `portsrv` went to `portsrv-2` and then `portsrv-3`, one
    /// new URL per restart, exactly as before the fix.
    ///
    /// Two of [`devcmd::PRESETS`] are spelled this way in their own
    /// documentation, which is why this is not a corner, and why both of them
    /// are here: `python -m http.server 8000` and `manage.py runserver 8200`.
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

            // The new port, which is the whole reason the command changed.
            let up = up_under(&mut registry, id(5, 4601), again, "/src/shop", 5);
            assert_eq!(up.assigned.name, had.name, "{before} / {after}");
            assert!(!up.assigned.first, "the URL existed, so nothing is announced");
            assert_eq!(registry.table().len(), 1, "no second name was made");
        }
    }

    /// The other half of the same rule, and what keeps loosening the compare
    /// from undoing #148: the two dev servers of one Laravel application are
    /// in one directory under one name, and each keeps its own URL across a
    /// restart in which both commands gained a flag.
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

    /// The whole of #190: the worktree moved, so the paths in the key are
    /// new and the name is not. The row left behind held the plain name and
    /// the dev server that came back earned a `-2` it then kept for good,
    /// five minutes later with nothing left to explain it.
    #[test]
    fn a_worktree_that_moved_keeps_the_url_it_had() {
        let mut registry = Registry::asking(Table::new(), the_old_place_is_gone);
        let before = up(&mut registry, id(1, 5173), "/src/shop", 1);
        assert_eq!(host(&before.name), "main.shop.localhost");
        registry.down(id(1, 5173), 2);

        // `git worktree move`, and the dev server started again where it is
        // now — on another port, because that is the ordinary case.
        let after = at(&mut registry, id(2, 5174), moved("/work/shop"), 3);
        assert_eq!(host(&after.name), "main.shop.localhost", "the URL is the promise");
        assert!(
            !after.first,
            "nothing about the URL changed, so nothing is announced"
        );
        assert_eq!(registry.table().len(), 1, "the row moved, it was not left behind");
    }

    /// One rename of a `ghq` root does this to every repository at once, so
    /// a name uniqued against rows jiyu already knows are dead put a suffix
    /// on every URL on the machine. Both of the dev servers in this
    /// directory keep their own, and the port is what says which is which:
    /// a move does not change it.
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

    /// A place that is out of reach is not a place that moved: its rows
    /// stay where they are, and a place of the same name elsewhere gets a
    /// name of its own rather than the URLs that will come back with the
    /// drive (ADR 0017: 回収の条件).
    #[test]
    fn rows_of_a_place_that_is_only_unreachable_are_not_taken_over() {
        let mut registry = Registry::asking(Table::new(), the_old_place_is_unreachable);
        let on_the_drive = up(&mut registry, id(1, 5173), "/src/shop", 1);
        assert_eq!(host(&on_the_drive.name), "main.shop.localhost");
        registry.down(id(1, 5173), 2);

        // The drive is unplugged, and a worktree of the same repository on
        // the same branch starts a server on the internal disk.
        let elsewhere = at(&mut registry, id(2, 5174), moved("/work/shop"), 3);
        assert_eq!(
            host(&elsewhere.name),
            "main-2.shop.localhost",
            "a name of its own"
        );
        assert!(elsewhere.first);
        assert_eq!(registry.table().len(), 2, "the row on the drive is still there");
    }

    /// A moved worktree under `jiyu run`, where the name is settled before
    /// any port exists: the row left behind is what it is settled on, or the
    /// run is told a `-2` and then keeps it.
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

    /// The row was earned before `jiyu run` was put in front of the command,
    /// so it says nothing about one. The run in the moved worktree takes it
    /// anyway: no dev server can come back to a directory that is gone, so
    /// this is not the kept row #148 is about.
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

    /// And the line that keeps the two doors apart: a row in a place that is
    /// still there is the user's, and a run that cannot show it started that
    /// server takes a number, exactly as #148 settled. Only a place that is
    /// gone is taken over.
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
