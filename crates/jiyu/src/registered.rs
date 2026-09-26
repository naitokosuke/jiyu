//! Reading and writing the file the ports tied by hand live in (ADR 0024).
//!
//! The table is `jiyu_core::ports`, which the core owns; this is the disk
//! around it, which only the daemon touches.

use std::path::{Path, PathBuf};

pub use jiyu_core::ports::{Entry, Ports};

use crate::store::{read_json_or_default, write_json};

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
