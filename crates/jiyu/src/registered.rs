//! Ports tied to a working directory by hand (ADR 0024).
//!
//! Detection reaches a dev server through the command that started it
//! (ADR 0023). Where that cannot work — a port published by Docker, a
//! process of another user, a port forwarded from a virtual machine — the
//! user says "this port, here" and jiyu takes their word for it.
//!
//! What is kept is the port and the directory, never the name: the name is
//! built from the directory each time, so switching branches moves the URL
//! as it does for a detected server.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::store::{read_json_or_default, write_json};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ports {
    pub ports: Vec<Entry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub port: u16,
    /// The directory the user ran `jiyu register` in.
    pub dir: PathBuf,
}

impl Ports {
    pub fn get(&self, port: u16) -> Option<&Entry> {
        self.ports.iter().find(|entry| entry.port == port)
    }

    /// Ties `port` to `dir`. Returns the directory it was tied to before,
    /// when it was tied to another one.
    pub fn add(&mut self, port: u16, dir: PathBuf) -> Option<PathBuf> {
        if let Some(entry) = self.ports.iter_mut().find(|entry| entry.port == port) {
            let was = std::mem::replace(&mut entry.dir, dir);
            return (was != entry.dir).then_some(was);
        }
        self.ports.push(Entry { port, dir });
        self.ports.sort_by_key(|entry| entry.port);
        None
    }

    /// Unties `port`, whichever directory it was tied to.
    pub fn remove(&mut self, port: u16) -> Option<Entry> {
        let at = self.ports.iter().position(|entry| entry.port == port)?;
        Some(self.ports.remove(at))
    }

    /// Unties every port tied to `dir`.
    pub fn remove_all_in(&mut self, dir: &Path) -> Vec<Entry> {
        let (gone, kept) = std::mem::take(&mut self.ports)
            .into_iter()
            .partition(|entry| entry.dir == dir);
        self.ports = kept;
        gone
    }
}

/// Reads the ports tied by hand. A missing or unreadable file means none,
/// so a lost file costs the tying, not the daemon.
pub fn load() -> Ports {
    match path() {
        Ok(path) => load_from(&path),
        Err(_) => Ports::default(),
    }
}

pub fn load_from(path: &Path) -> Ports {
    read_json_or_default(path)
}

pub fn save(ports: &Ports) -> anyhow::Result<()> {
    write_json(&path()?, ports)?;
    Ok(())
}

/// In the data directory, not the settings: which port is used in which
/// directory belongs to this machine, not to settings carried between them.
pub fn path() -> anyhow::Result<PathBuf> {
    Ok(jiyu_platform::paths::data_dir()?.join("registered-ports.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_port_is_tied_to_one_directory_at_a_time() {
        let mut ports = Ports::default();
        assert_eq!(ports.add(5173, "/src/shop".into()), None);
        assert_eq!(ports.add(5173, "/src/shop".into()), None, "the same tie again");
        assert_eq!(
            ports.add(5173, "/src/blog".into()),
            Some(PathBuf::from("/src/shop")),
            "tying it elsewhere says where it was"
        );
        assert_eq!(ports.get(5173).unwrap().dir, Path::new("/src/blog"));
    }

    #[test]
    fn ports_are_untied_one_by_one_or_by_directory() {
        let mut ports = Ports::default();
        ports.add(3000, "/src/shop".into());
        ports.add(5173, "/src/shop".into());
        ports.add(8080, "/src/blog".into());

        assert_eq!(ports.remove(3000).unwrap().port, 3000);
        assert_eq!(ports.remove(3000), None);

        let gone = ports.remove_all_in(Path::new("/src/shop"));
        assert_eq!(gone.len(), 1);
        assert_eq!(ports.ports.len(), 1);
        assert_eq!(ports.ports[0].port, 8080);
    }

    #[test]
    fn ports_are_kept_in_order() {
        let mut ports = Ports::default();
        ports.add(8080, "/src/blog".into());
        ports.add(3000, "/src/shop".into());
        assert_eq!(
            ports.ports.iter().map(|e| e.port).collect::<Vec<_>>(),
            [3000, 8080]
        );
    }
}
