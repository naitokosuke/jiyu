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

/// The environment variable `jiyu run` sets, which its children inherit
/// (ADR 0023).
pub const RUN_MARKER: &str = "JIYU_RUN";

/// How far up the process tree to read. A dev server is a few levels below
/// the shell that started it.
const MAX_ANCESTORS: usize = 16;

/// A process's command line and those of its ancestors.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lineage {
    /// The process itself first, then its ancestors.
    pub commands: Vec<Vec<String>>,
    /// Started under `jiyu run`.
    pub marked: bool,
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

    /// Reads the command line of `pid` and of its ancestors, and whether it
    /// runs under `jiyu run`.
    ///
    /// Only the marker is read from the environment; the rest of a process's
    /// environment may hold secrets and is not kept.
    pub fn lineage(&mut self, pid: u32) -> Lineage {
        let mut lineage = Lineage::default();
        let mut next = Some(Pid::from_u32(pid));
        for step in 0..MAX_ANCESTORS {
            let Some(current) = next.take() else { break };
            // The environment is only read for the process itself; children
            // inherit the marker, so an ancestor cannot add one it lacks.
            let mut kind = ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always);
            if step == 0 {
                kind = kind.with_environ(UpdateKind::Always);
            }
            self.system
                .refresh_processes_specifics(ProcessesToUpdate::Some(&[current]), true, kind);
            let Some(process) = self.system.process(current) else {
                break;
            };
            if step == 0 {
                lineage.marked = process
                    .environ()
                    .iter()
                    .any(|entry| entry.as_encoded_bytes().starts_with(RUN_MARKER.as_bytes()));
            }
            let command: Vec<String> = process
                .cmd()
                .iter()
                .map(|word| word.to_string_lossy().into_owned())
                .collect();
            if !command.is_empty() {
                lineage.commands.push(command);
            }
            next = process.parent().filter(|parent| parent.as_u32() > 1);
        }
        lineage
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
    fn reads_the_command_lines_of_this_process_and_its_ancestors() {
        let lineage = Processes::new().lineage(std::process::id());
        let own = lineage.commands.first().expect("the process itself is read");
        assert!(
            own[0].contains("jiyu_platform") || own[0].contains("deps"),
            "the test binary names itself: {own:?}"
        );
        assert!(
            lineage.commands.len() > 1,
            "the test runner is an ancestor: {:?}",
            lineage.commands
        );
        // The marker is only set by `jiyu run`.
        assert!(!lineage.marked);
    }

    #[test]
    fn reads_the_owner_and_working_directory_of_this_process() {
        let pid = std::process::id();
        let info = Processes::new().inspect(&[pid]).remove(&pid).unwrap();
        assert_eq!(info.uid, Some(crate::current_uid()));
        assert_eq!(info.cwd, Some(std::env::current_dir().unwrap()));
    }
}
