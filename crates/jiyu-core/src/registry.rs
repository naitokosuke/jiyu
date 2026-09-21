//! Running dev servers tied to their names in the assignment table.

use std::collections::BTreeMap;

use crate::name::{Name, Origin};
use crate::server::{Placement, ServerId, Upstream};
use crate::table::{Assigned, Key, Record, Slot, Table};

/// A dev server that is running and has a name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Running {
    pub key: Key,
    pub name: Name,
    pub origin: Origin,
    pub upstream: Upstream,
    pub process_name: String,
}

#[derive(Debug)]
pub struct Registry {
    table: Table,
    running: BTreeMap<ServerId, Running>,
}

impl Registry {
    /// Starts from a table loaded from disk. Nothing is running yet, whatever
    /// the table says, because the servers it saw belong to a previous run.
    pub fn new(mut table: Table) -> Self {
        table.stop_all();
        Self {
            table,
            running: BTreeMap::new(),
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
        placement: Placement,
        upstream: Upstream,
        process_name: String,
        now: u64,
    ) -> Assigned {
        if let Some(running) = self.running.get(&id) {
            return Assigned {
                name: running.name.clone(),
                first: false,
                reclaimed: Vec::new(),
            };
        }

        let key = Key {
            slot: Slot::Port(id.port),
            worktree: placement.worktree,
            branch: placement.branch,
            dir: placement.dir,
        };
        // The same server on another port, or from before jiyu kept ports,
        // takes its old row with it rather than a new name.
        if self.table.get(&key).is_none()
            && let Some(old) = self.moved_here(&key, &placement.origin.base_name())
        {
            self.table.rekey(&old, key.clone());
        }
        let assigned = self.table.assign(key.clone(), &placement.origin, now);
        let running = Running {
            key,
            name: assigned.name.clone(),
            origin: placement.origin,
            upstream,
            process_name,
        };
        self.running.insert(id, running);
        assigned
    }

    /// Records that `id` stopped. Its name is kept as stopped.
    pub fn down(&mut self, id: ServerId, now: u64) -> Option<Running> {
        let running = self.running.remove(&id)?;
        self.table.stop(&running.key, now);
        Some(running)
    }

    /// Reclaims the stopped names whose keys match `gone`. Names of running
    /// servers are kept even if their directory disappeared, because the
    /// server still answers on them.
    pub fn reclaim(&mut self, mut gone: impl FnMut(&Key) -> bool) -> Vec<Record> {
        let running: Vec<Key> = self.running.values().map(|r| r.key.clone()).collect();
        self.table.reclaim(|key| !running.contains(key) && gone(key))
    }

    /// The row of a server that is this one, seen at another port: same
    /// place, same name before collisions were resolved, and not in use by
    /// anything running.
    ///
    /// The name is what identifies it. Two servers in one directory that
    /// answer to the same name are the case the port is there to tell
    /// apart, so the most recently used row wins and the other keeps its
    /// own.
    fn moved_here(&self, key: &Key, base: &Name) -> Option<Key> {
        let running: Vec<&Key> = self.running.values().map(|r| &r.key).collect();
        self.table
            .iter()
            .filter(|(old, entry)| {
                old.worktree == key.worktree
                    && old.branch == key.branch
                    && old.dir == key.dir
                    && &entry.base == base
                    && !running.contains(old)
            })
            .max_by_key(|(_, entry)| entry.last_used)
            .map(|(old, _)| old.clone())
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::server::Scheme;
    use crate::table::DEFAULT_LIMIT;

    fn placement(dir: &str) -> Placement {
        Placement {
            worktree: Some(PathBuf::from("/src/shop")),
            branch: Some("main".into()),
            dir: PathBuf::from(dir),
            origin: Origin::Git {
                repo: "shop".into(),
                branch: Some("main".into()),
                worktree_dir: "shop".into(),
                subdir: (dir != "/src/shop").then(|| dir.rsplit('/').next().unwrap().into()),
            },
        }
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

    fn up(registry: &mut Registry, id: ServerId, dir: &str, now: u64) -> Assigned {
        registry.up(id, placement(dir), upstream(id.port), "node".into(), now)
    }

    fn host(name: &Name) -> String {
        name.host("localhost")
    }

    #[test]
    fn a_restarted_server_gets_its_name_back_quietly() {
        let mut registry = Registry::new(Table::new(DEFAULT_LIMIT));
        let first = up(&mut registry, id(1, 5173), "/src/shop", 1);
        assert!(first.first);

        registry.down(id(1, 5173), 2);
        let again = up(&mut registry, id(2, 5174), "/src/shop", 3);
        assert!(!again.first);
        assert_eq!(again.name, first.name);
    }

    #[test]
    fn two_servers_in_one_directory_get_two_names() {
        let mut registry = Registry::new(Table::new(DEFAULT_LIMIT));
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
        let mut registry = Registry::new(Table::new(DEFAULT_LIMIT));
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
        let mut registry = Registry::new(Table::new(DEFAULT_LIMIT));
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
    fn repeated_up_is_ignored() {
        let mut registry = Registry::new(Table::new(DEFAULT_LIMIT));
        up(&mut registry, id(1, 3000), "/src/shop", 1);
        let again = up(&mut registry, id(1, 3000), "/src/shop", 2);
        assert!(!again.first);
        assert_eq!(registry.running().count(), 1);
    }

    #[test]
    fn a_loaded_table_starts_with_nothing_running() {
        let mut before = Registry::new(Table::new(DEFAULT_LIMIT));
        up(&mut before, id(1, 3000), "/src/shop", 1);
        let loaded = Registry::new(Table::from_records(before.table().records(), DEFAULT_LIMIT));
        assert!(loaded.table().iter().all(|(_, entry)| !entry.running));
    }

    #[test]
    fn running_names_survive_a_reclaim() {
        let mut registry = Registry::new(Table::new(DEFAULT_LIMIT));
        up(&mut registry, id(1, 3000), "/src/shop", 1);
        up(&mut registry, id(2, 3001), "/src/shop/apps/api", 1);
        registry.down(id(2, 3001), 2);

        let reclaimed = registry.reclaim(|_| true);
        assert_eq!(reclaimed.len(), 1);
        assert_eq!(reclaimed[0].key.dir, PathBuf::from("/src/shop/apps/api"));
        assert_eq!(registry.table().len(), 1);
    }
}
