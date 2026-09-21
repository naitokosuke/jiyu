//! The table of assigned names, kept across restarts (ADR 0017).

use std::collections::BTreeMap;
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
    limit: usize,
}

impl Table {
    pub fn new(limit: usize) -> Self {
        Self {
            entries: BTreeMap::new(),
            limit,
        }
    }

    pub fn from_records(records: impl IntoIterator<Item = Record>, limit: usize) -> Self {
        let entries = records.into_iter().map(|r| (r.key, r.entry)).collect();
        Self { entries, limit }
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

    /// Marks `key` as running and returns its name, assigning a new one if
    /// the key has none.
    ///
    /// A new name that collides with any kept name, running or stopped, gets
    /// `-2`, `-3`, ... on its first label.
    pub fn assign(&mut self, key: Key, origin: &Origin, now: u64) -> Assigned {
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.running = true;
            entry.last_used = now;
            return Assigned {
                name: entry.name.clone(),
                first: false,
                reclaimed: Vec::new(),
            };
        }

        let base = origin.base_name();
        let name = self.unique(&base);
        self.entries.insert(
            key,
            Entry {
                base,
                name: name.clone(),
                running: true,
                last_used: now,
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
        self.entries.remove(&key).map(|entry| Record { key, entry })
    }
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

    #[test]
    fn first_assignment_is_reported_once() {
        let mut table = Table::new(DEFAULT_LIMIT);
        let first = table.assign(key("main", "/src/shop", 0), &origin("main", None), 1);
        assert!(first.first);

        table.stop(&key("main", "/src/shop", 0), 2);
        let again = table.assign(key("main", "/src/shop", 0), &origin("main", None), 3);
        assert!(!again.first);
        assert_eq!(again.name, first.name);
    }

    #[test]
    fn collisions_get_numbered_suffixes_in_order() {
        let mut table = Table::new(DEFAULT_LIMIT);
        let a = table.assign(key("fix/cart", "/src/shop", 0), &origin("fix/cart", None), 1);
        let b = table.assign(key("fix_cart", "/src/shop", 0), &origin("fix_cart", None), 2);
        let c = table.assign(key("fix-cart", "/src/shop", 0), &origin("fix-cart", None), 3);
        assert_eq!(host(&a.name), "fix-cart.shop.localhost");
        assert_eq!(host(&b.name), "fix-cart-2.shop.localhost");
        assert_eq!(host(&c.name), "fix-cart-3.shop.localhost");
        assert_eq!(table.get(&key("fix_cart", "/src/shop", 0)).unwrap().base, a.name);
    }

    #[test]
    fn second_server_in_the_same_directory_is_numbered() {
        let mut table = Table::new(DEFAULT_LIMIT);
        let a = table.assign(
            key("main", "/src/shop/apps/api", 0),
            &origin("main", Some("api")),
            1,
        );
        let b = table.assign(
            key("main", "/src/shop/apps/api", 1),
            &origin("main", Some("api")),
            2,
        );
        assert_eq!(host(&a.name), "api.main.shop.localhost");
        assert_eq!(host(&b.name), "api-2.main.shop.localhost");
    }

    #[test]
    fn stopped_names_still_block_collisions() {
        let mut table = Table::new(DEFAULT_LIMIT);
        table.assign(key("fix/cart", "/src/shop", 0), &origin("fix/cart", None), 1);
        table.stop(&key("fix/cart", "/src/shop", 0), 2);
        let b = table.assign(key("fix_cart", "/src/shop", 0), &origin("fix_cart", None), 3);
        assert_eq!(host(&b.name), "fix-cart-2.shop.localhost");
    }

    #[test]
    fn over_the_limit_the_least_recently_used_stopped_name_goes() {
        let mut table = Table::new(2);
        table.assign(key("a", "/src/shop", 0), &origin("a", None), 1);
        table.assign(key("b", "/src/shop", 0), &origin("b", None), 2);
        table.stop(&key("a", "/src/shop", 0), 3);
        table.stop(&key("b", "/src/shop", 0), 4);

        let c = table.assign(key("c", "/src/shop", 0), &origin("c", None), 5);
        assert_eq!(c.reclaimed.len(), 1);
        assert_eq!(c.reclaimed[0].key, key("a", "/src/shop", 0));
        assert!(table.get(&key("b", "/src/shop", 0)).is_some());
    }

    #[test]
    fn running_names_are_never_reclaimed_even_over_the_limit() {
        let mut table = Table::new(1);
        table.assign(key("a", "/src/shop", 0), &origin("a", None), 1);
        let b = table.assign(key("b", "/src/shop", 0), &origin("b", None), 2);
        assert!(b.first);
        assert!(b.reclaimed.is_empty());
        assert_eq!(table.len(), 2);
    }

    #[test]
    fn reclaim_removes_all_matching_keys_at_once() {
        let mut table = Table::new(DEFAULT_LIMIT);
        table.assign(key("a", "/src/shop", 0), &origin("a", None), 1);
        table.assign(key("a", "/src/shop/apps/api", 0), &origin("a", Some("api")), 1);
        table.assign(key("b", "/src/shop", 0), &origin("b", None), 1);

        let gone = table.reclaim(|k| k.branch.as_deref() == Some("a"));
        assert_eq!(gone.len(), 2);
        assert_eq!(table.len(), 1);
    }

    #[test]
    fn records_round_trip() {
        let mut table = Table::new(DEFAULT_LIMIT);
        table.assign(key("a", "/src/shop", 0), &origin("a", None), 1);
        table.assign(key("b", "/src/shop", 0), &origin("b", None), 2);
        let restored = Table::from_records(table.records(), DEFAULT_LIMIT);
        assert_eq!(restored.records(), table.records());
    }
}
