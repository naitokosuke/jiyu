//! Reading and writing the file the ports tied by hand live in (ADR 0024).
//!
//! The table is `jiyu_core::ports`, which the core owns; this is the disk
//! around it, which only the daemon touches.

use std::path::{Path, PathBuf};

pub use jiyu_core::ports::Ports;

use crate::store::{read_json_or_default, write_json};

/// Reads the ports tied by hand. A missing or unreadable file means none,
/// so a lost file costs the tying, not the daemon.
pub fn load() -> Ports {
    match path() {
        Ok(path) => load_from(&path),
        Err(_) => Ports::default(),
    }
}

fn load_from(path: &Path) -> Ports {
    read_json_or_default(path)
}

pub fn save(ports: &Ports) -> anyhow::Result<()> {
    write_json(&path()?, ports)?;
    Ok(())
}

/// In the data directory, not the settings: which port is used in which
/// directory belongs to this machine, not to settings carried between them.
fn path() -> anyhow::Result<PathBuf> {
    Ok(jiyu_platform::paths::data_dir()?.join("registered-ports.json"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_or_damaged_file_ties_no_ports() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("registered-ports.json");
        assert_eq!(load_from(&path), Ports::default());

        std::fs::write(&path, "{\"ports\": [").unwrap();
        assert_eq!(load_from(&path), Ports::default());
    }

    #[test]
    fn the_ports_written_are_the_ports_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("registered-ports.json");
        let mut ports = Ports::default();
        ports.add(3000, PathBuf::from("/src/shop"));
        write_json(&path, &ports).unwrap();
        assert_eq!(load_from(&path), ports);
    }
}
