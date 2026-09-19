//! Running dev servers tied to their names in the assignment table.

use std::collections::BTreeMap;

use crate::name::{Name, Origin};
use crate::server::{Placement, ServerId, Upstream};
use crate::table::{Assigned, Key, Record, Table};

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
            ordinal: self.free_ordinal(&placement),
            worktree: placement.worktree,
            branch: placement.branch,
            dir: placement.dir,
        };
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

    /// The first ordinal not used by a running server in the same place, so
    /// a second server in one directory gets its own name, and a server that
    /// restarts alone gets its old name back.
    fn free_ordinal(&self, placement: &Placement) -> u32 {
        let same_place = |r: &&Running| {
            r.key.worktree == placement.worktree
                && r.key.branch == placement.branch
                && r.key.dir == placement.dir
        };
        let used: Vec<u32> = self
            .running
            .values()
            .filter(same_place)
            .map(|r| r.key.ordinal)
            .collect();
        // One more candidate than there are used ordinals, so one is free.
        (0..)
            .take(used.len() + 1)
            .find(|n| !used.contains(n))
            .expect("an unused ordinal exists")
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
