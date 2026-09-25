//! A detected dev server and how to reach it.

use std::net::SocketAddr;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::name::Origin;

/// A listening process and port. A server listening on both `0.0.0.0` and
/// `::` with the same port is one server.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ServerId {
    pub pid: u32,
    pub port: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scheme {
    Http,
    Https,
}

/// Where the proxy connects to reach a dev server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Upstream {
    pub addr: SocketAddr,
    pub scheme: Scheme,
}

/// Where a process runs: the parts of its assignment key and the inputs of
/// its name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placement {
    /// Worktree root; `None` outside Git.
    pub worktree: Option<PathBuf>,
    /// Checked-out branch; `None` outside Git or on a detached HEAD.
    pub branch: Option<String>,
    /// Working directory of the process.
    pub dir: PathBuf,
    pub origin: Origin,
    /// The file system `dir` is on, as the kernel numbers devices, where
    /// the platform can say (`jiyu_core::table::Entry::device`).
    pub device: Option<u64>,
}
