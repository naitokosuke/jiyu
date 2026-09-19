//! Listing TCP listeners and inspecting the processes behind them.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

/// A TCP socket in the LISTEN state.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ListeningSocket {
    pub pid: u32,
    pub process_name: String,
    /// Path of the executable; empty when it could not be read.
    pub executable: String,
    pub addr: SocketAddr,
}

#[derive(Debug, thiserror::Error)]
#[error("listing listening sockets failed: {0}")]
pub struct ListError(String);

/// Lists TCP sockets in the LISTEN state.
///
/// Without privileges, only the current user's processes can be inspected,
/// so this mostly returns the user's own sockets. Callers must still check
/// the owner with [`Processes::inspect`].
pub fn listening_tcp() -> Result<Vec<ListeningSocket>, ListError> {
    let all = listeners::get_all().map_err(|err| ListError(err.to_string()))?;
    Ok(all
        .into_iter()
        .filter(|l| l.protocol == listeners::Protocol::TCP && l.state == listeners::SocketState::Listen)
        .map(|l| ListeningSocket {
            pid: l.process.pid,
            process_name: l.process.name,
            executable: l.process.path,
            addr: l.socket,
        })
        .collect())
}

/// Owner and working directory of a process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessInfo {
    pub uid: Option<u32>,
    pub cwd: Option<PathBuf>,
}

/// Reads process details, reusing buffers between calls.
pub struct Processes {
    system: System,
}

impl Default for Processes {
    fn default() -> Self {
        Self::new()
    }
}

impl Processes {
    pub fn new() -> Self {
        Self {
            system: System::new(),
        }
    }

    /// Reads the owner and working directory of `pids`. Processes that have
    /// exited are missing from the result.
    pub fn inspect(&mut self, pids: &[u32]) -> HashMap<u32, ProcessInfo> {
        let pids: Vec<Pid> = pids.iter().map(|&pid| Pid::from_u32(pid)).collect();
        let kind = ProcessRefreshKind::nothing()
            .with_user(UpdateKind::Always)
            .with_cwd(UpdateKind::Always);
        self.system
            .refresh_processes_specifics(ProcessesToUpdate::Some(&pids), true, kind);
        pids.iter()
            .filter_map(|pid| {
                let process = self.system.process(*pid)?;
                let info = ProcessInfo {
                    uid: process.user_id().map(|uid| **uid),
                    cwd: process.cwd().map(PathBuf::from),
                };
                Some((pid.as_u32(), info))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_socket_this_process_listens_on() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let sockets = listening_tcp().unwrap();
        let ours = sockets
            .iter()
            .find(|s| s.addr == addr)
            .expect("own listener is listed");
        assert_eq!(ours.pid, std::process::id());
    }

    #[test]
    fn reads_the_owner_and_working_directory_of_this_process() {
        let pid = std::process::id();
        let info = Processes::new().inspect(&[pid]).remove(&pid).unwrap();
        assert_eq!(info.uid, Some(crate::current_uid()));
        assert_eq!(info.cwd, Some(std::env::current_dir().unwrap()));
    }
}
