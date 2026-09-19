//! Where the local CA lives, shared by the daemon and the CLI.

use std::path::{Path, PathBuf};

use crate::daemon::state::TLD;

pub fn dir() -> anyhow::Result<PathBuf> {
    Ok(jiyu_platform::paths::data_dir()?.join("ca"))
}

/// Creates the CA in `dir` if there is none. Creating it needs no
/// privileges; trusting it is `jiyu trust`'s job.
pub fn ensure(dir: &Path) -> anyhow::Result<()> {
    if !jiyu_pki::ca::exists(dir) {
        jiyu_pki::ca::generate(dir, &[TLD])?;
        tracing::info!(dir = %dir.display(), "created the local CA");
    }
    Ok(())
}
