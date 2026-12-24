//! Listing TCP listeners and inspecting the processes behind them.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ListeningSocket {
    pub pid: u32,
    pub process_name: String,
    pub executable: String,
    pub addr: SocketAddr,
}

#[derive(Debug, thiserror::Error)]
#[error("listing listening sockets failed: {0}")]
pub struct ListError(String);

pub fn listening_tcp() -> Result<Vec<ListeningSocket>, ListError> {
    #[cfg(target_os = "macos")]
    {
        Ok(macos::listening_tcp())
    }
    #[cfg(not(target_os = "macos"))]
    {
        linux::listening_tcp()
    }
}

pub fn processes_of_this_user() -> Option<Vec<u32>> {
    #[cfg(target_os = "macos")]
    {
        Some(
            macos::pids_of_this_user()
                .iter()
                .map(|pid| pid.unsigned_abs())
                .collect(),
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

pub fn activity_summary(watched: &[u32]) -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        Some(macos::activity_summary(watched))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = watched;
        None
    }
}

#[derive(Debug, Default)]
pub struct PeerOwners {
    last: std::sync::Mutex<HashMap<SocketAddr, u32>>,
}

impl PeerOwners {
    pub fn owner(&self, local: SocketAddr, peer: SocketAddr) -> Option<u32> {
        let mut last = self
            .last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let found = owner_of_peer(local, peer, last.get(&peer).copied(), Side::Server);
        match found {
            Some(pid) => last.insert(peer, pid),
            None => last.remove(&peer),
        };
        found
    }
}

#[derive(Debug, Default)]
pub struct ClientOwners {
    last: std::sync::Mutex<Option<u32>>,
}

impl ClientOwners {
    pub fn owner(&self, local: SocketAddr, peer: SocketAddr) -> Option<u32> {
        let mut last = self
            .last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let found = owner_of_peer(local, peer, *last, Side::Client);
        if found.is_some() {
            *last = found;
        }
        found
    }

    pub fn is_this_user(&self, local: SocketAddr, peer: SocketAddr) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.owner(local, peer).is_some()
        }
        #[cfg(not(target_os = "macos"))]
        {
            procnet::connecting_uid(local, peer) == Some(crate::current_uid())
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Server,
    Client,
}

pub fn owner_of_peer(local: SocketAddr, peer: SocketAddr, hint: Option<u32>, side: Side) -> Option<u32> {
    #[cfg(target_os = "macos")]
    {
        let serves = |pid: i32| macos::serves_peer(pid, local, peer, side);
        if let Some(hinted) = hint.and_then(|pid| i32::try_from(pid).ok())
            && macos::owned_by_this_user(hinted)
            && serves(hinted)
        {
            return u32::try_from(hinted).ok();
        }
        macos::pids_of_this_user()
            .into_iter()
            .find(|pid| serves(*pid))
            .and_then(|pid| u32::try_from(pid).ok())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = hint;
        linux::owner_of_peer(local, peer, side)
    }
}

fn covers(listening: SocketAddr, peer: SocketAddr) -> bool {
    listening.port() == peer.port() && (listening.ip() == peer.ip() || listening.ip().is_unspecified())
}

#[cfg(not(target_os = "macos"))]
mod procnet;

#[cfg(target_os = "macos")]
#[allow(
    clippy::struct_field_names,
    dead_code,
    reason = "the structs are the header's, field for field, so that the ones jiyu reads sit where the kernel writes them"
)]
mod macos;

#[cfg(not(target_os = "macos"))]
mod linux;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProcessInfo {
    pub uid: Option<u32>,
    pub cwd: Option<PathBuf>,
    /// When it started, as [`started_at`] reads it, so that this process
    /// can be told from a later one wearing the same pid; `None` where the
    /// platform cannot say.
    pub started_at: Option<u64>,
}

/// The environment variable `jiyu run` sets, which its children inherit
/// (ADR 0023).
pub const RUN_MARKER: &str = "JIYU_RUN";

fn is_the_run_marker(entry: &[u8]) -> bool {
    entry.split(|byte| *byte == b'=').next() == Some(RUN_MARKER.as_bytes())
}

/// How far up the process tree to read. A dev server is a few levels below
/// the shell that started it.
const MAX_ANCESTORS: usize = 16;

pub fn started_at(pid: u32) -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        macos::bsd_info(i32::try_from(pid).ok()?).map(|info| macos::started_at(&info))
    }
    #[cfg(not(target_os = "macos"))]
    {
        linux::started_at(pid)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lineage {
    /// The process itself first, then its ancestors. A process that does
    /// not say what it ran is left out, except an ancestor that wrote a
    /// title over its command line, which is there as its title's words.
    pub commands: Vec<Vec<String>>,
    /// The pid each of `commands` was read from, in the same order, so that
    /// the ancestor a registered command matched can be asked where it
    /// runs — which is where the user started the server (#147).
    pub command_pids: Vec<u32>,
    /// The process itself first, then its ancestors, whether or not each
    /// said what it ran. What a mark from `jiyu run` is looked up by.
    pub pids: Vec<u32>,
    pub marked: bool,
    /// The process wrote a title of its own over the region that held its
    /// command line, so there is nothing left to read; this is the title
    /// (#127). Puma does this, and Unicorn, gunicorn and Sidekiq with it.
    pub renamed: Option<String>,
}

pub struct Processes {
    system: System,
}

impl Default for Processes {
    fn default() -> Self {
        Self::new()
    }
}

/// A process table with nothing read into it yet. `sysinfo` fails this only
/// on a platform it does not support, and macOS and Linux, the only ones jiyu
/// builds for, are not that.
fn empty_system() -> System {
    System::new().expect("sysinfo supports macOS and Linux")
}

impl Processes {
    pub fn new() -> Self {
        Self {
            system: empty_system(),
        }
    }

    /// Reads the owner and working directory of `pids`. Processes that have
    /// exited are missing from the result.
    pub fn inspect(&mut self, pids: &[u32]) -> HashMap<u32, ProcessInfo> {
        let pids: Vec<Pid> = pids.iter().map(|&pid| Pid::from_u32(pid)).collect();
        let kind = ProcessRefreshKind::nothing()
            .with_user(UpdateKind::Always)
            .with_cwd(UpdateKind::Always);
        // A table of its own for every call. One kept across scans answers
        // for a pid with what it read the last time that pid was asked
        // about, and a pid comes round again: the daemon would then name a
        // dev server after another process's directory
        // (docs/design/README.md, 観測の写真).
        let mut system = empty_system();
        system.refresh_processes_specifics(ProcessesToUpdate::Some(&pids), true, kind);
        pids.iter()
            .filter_map(|pid| {
                let process = system.process(*pid)?;
                let info = ProcessInfo {
                    uid: process.user_id().map(|uid| **uid),
                    cwd: process.cwd().map(PathBuf::from),
                    // The kernel's own microsecond, not the seconds
                    // `sysinfo` reports: it is what names one process and
                    // no other (#127, #135).
                    started_at: started_at(pid.as_u32()),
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
    ///
    /// macOS reads this from the kernel itself, so that the arguments are
    /// counted the way the kernel counts them (see `macos::parse_proc_args`);
    /// the buffers `sysinfo` keeps are for [`Processes::inspect`] there.
    pub fn lineage(&mut self, pid: u32) -> Lineage {
        #[cfg(target_os = "macos")]
        {
            let _ = &mut self.system;
            macos::lineage(pid)
        }
        #[cfg(not(target_os = "macos"))]
        {
            linux::lineage(&mut self.system, pid)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_far_end_of_a_connection_to_this_process_is_this_process() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let peer = listener.local_addr().unwrap();
        let stream = std::net::TcpStream::connect(peer).unwrap();
        let local = stream.local_addr().unwrap();
        let own = Some(std::process::id());

        assert_eq!(
            owner_of_peer(local, peer, None, Side::Server),
            own,
            "before accept"
        );
        let (_accepted, _) = listener.accept().unwrap();
        assert_eq!(
            owner_of_peer(local, peer, None, Side::Server),
            own,
            "after accept"
        );
        assert_eq!(
            owner_of_peer(local, peer, Some(1), Side::Server),
            own,
            "a wrong hint"
        );

        let owners = PeerOwners::default();
        assert_eq!(owners.owner(local, peer), own);
        assert_eq!(owners.owner(local, peer), own, "from the hint");

        drop(listener);
        let free = SocketAddr::from(([127, 0, 0, 1], peer.port()));
        let elsewhere = SocketAddr::from(([127, 0, 0, 1], local.port().wrapping_add(1)));
        assert_eq!(
            owner_of_peer(elsewhere, free, own, Side::Server),
            None,
            "nobody listens there now"
        );
    }

    #[test]
    fn the_near_end_of_a_connection_from_this_process_is_this_process() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let _stream = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (accepted, client) = listener.accept().unwrap();
        let local = accepted.local_addr().unwrap();
        let own = Some(std::process::id());

        assert_eq!(owner_of_peer(local, client, None, Side::Client), own);
        assert_eq!(
            owner_of_peer(local, client, Some(1), Side::Client),
            own,
            "a wrong hint"
        );

        let owners = ClientOwners::default();
        assert_eq!(owners.owner(local, client), own);
        assert_eq!(owners.owner(local, client), own, "from the hint");

        let gone = SocketAddr::from(([127, 0, 0, 1], client.port().wrapping_add(1)));
        assert_eq!(owners.owner(local, gone), None, "nobody connects from there");
        assert_eq!(
            owners.owner(local, client),
            own,
            "a stranger changes nothing for the next client"
        );
    }

    #[cfg(target_os = "linux")]
    const UNDUMPABLE_CONNECT: &str = "JIYU_TEST_UNDUMPABLE_CONNECT";

    #[cfg(target_os = "linux")]
    #[test]
    #[allow(
        clippy::undocumented_unsafe_blocks,
        reason = "prctl with PR_SET_DUMPABLE takes plain integers and touches no memory of this process"
    )]
    fn helper_undumpable_client() {
        let Some(target) = std::env::var_os(UNDUMPABLE_CONNECT) else {
            return;
        };
        let target: SocketAddr = target.to_str().unwrap().parse().unwrap();
        assert_eq!(unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) }, 0);
        let _stream = std::net::TcpStream::connect(target).unwrap();
        std::thread::sleep(std::time::Duration::from_secs(30));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_client_of_this_user_that_is_not_dumpable_is_still_this_user() {
        use std::os::unix::fs::MetadataExt;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "listen::tests::helper_undumpable_client"])
            .env(UNDUMPABLE_CONNECT, listener.local_addr().unwrap().to_string())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        listener.set_nonblocking(true).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let accepted = loop {
            match listener.accept() {
                Ok(accepted) => break Ok(accepted),
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(error) => break Err(error),
            }
        };
        let (accepted, client) = accepted.unwrap_or_else(|error| {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("the helper never connected: {error}");
        });
        let local = accepted.local_addr().unwrap();
        let fds_owner = std::fs::metadata(format!("/proc/{}/fd", child.id())).map(|meta| meta.uid());
        let owners = ClientOwners::default();
        let this_user = owners.is_this_user(local, client);
        let stranger = SocketAddr::from(([127, 0, 0, 1], client.port().wrapping_add(1)));
        let nobody = owners.is_this_user(local, stranger);
        child.kill().unwrap();
        child.wait().unwrap();

        assert_eq!(fds_owner.unwrap(), 0, "the client is not dumpable");
        assert!(this_user);
        assert!(!nobody, "no row connects from there");
    }

    #[test]
    fn a_listener_of_this_process_does_not_vouch_for_a_client_on_its_port() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap();
        let local = SocketAddr::from(([127, 0, 0, 1], 8481));
        let own = Some(std::process::id());

        assert_eq!(owner_of_peer(local, port, None, Side::Server), own);
        assert_eq!(owner_of_peer(local, port, None, Side::Client), None);
        assert_eq!(
            owner_of_peer(local, port, own, Side::Client),
            None,
            "with this process as the hint"
        );
        assert_eq!(ClientOwners::default().owner(local, port), None);
    }

    #[test]
    fn a_listener_covers_its_own_address_and_any_on_its_port() {
        let peer: SocketAddr = "127.0.0.1:3000".parse().unwrap();
        assert!(covers(peer, peer));
        assert!(covers("0.0.0.0:3000".parse().unwrap(), peer));
        assert!(covers("[::]:3000".parse().unwrap(), peer));
        assert!(!covers("[::1]:3000".parse().unwrap(), peer));
        assert!(!covers("127.0.0.1:3001".parse().unwrap(), peer));
    }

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
    fn the_summary_changes_when_a_watched_process_opens_a_listener() {
        let watched = [std::process::id()];
        let Some(before) = activity_summary(&watched) else {
            return; // Not implemented on this OS; the daemon lists every time.
        };
        // Only the change is asserted: tests run side by side in one
        // process, so another test may have moved the summary already.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        assert_ne!(
            Some(before),
            activity_summary(&watched),
            "a new listener in a watched process changes the summary"
        );
        drop(listener);
    }

    #[test]
    fn a_process_the_summary_was_not_given_does_not_change_it() {
        if activity_summary(&[]).is_none() {
            return; // Not implemented on this OS; the daemon lists every time.
        }
        // The watched process is a `sleep`, not this one: the tests of this
        // crate run side by side in one process and open sockets of their
        // own, which would move a summary taken over it.
        let mut watched_child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let watched = [watched_child.id()];
        let before = activity_summary(&watched);
        let mut other = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        assert_eq!(
            before,
            activity_summary(&watched),
            "a process that is not watched does not change the summary"
        );
        other.kill().unwrap();
        other.wait().unwrap();
        watched_child.kill().unwrap();
        watched_child.wait().unwrap();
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

    const IDLE: &str = "JIYU_TEST_IDLE";

    #[test]
    fn helper_idle() {
        if std::env::var_os(IDLE).is_some() {
            std::thread::sleep(std::time::Duration::from_secs(30));
        }
    }

    /// The process does not listen, so no daemon on this machine takes it
    /// for a dev server (#233).
    #[test]
    fn only_a_variable_named_exactly_like_the_marker_is_the_marker() {
        assert!(is_the_run_marker(b"JIYU_RUN=1"));
        assert!(is_the_run_marker(b"JIYU_RUN="));
        for entry in [
            &b"JIYU_RUNNER=1"[..],
            b"JIYU_RUN_ID=42",
            b"XJIYU_RUN=1",
            b"JIYU_RU=1",
            b"",
        ] {
            assert!(!is_the_run_marker(entry), "{}", String::from_utf8_lossy(entry));
        }
    }

    #[test]
    fn reads_the_marker_a_process_was_started_with() {
        assert!(lineage_started_with(RUN_MARKER).marked);
    }

    #[test]
    fn a_variable_that_only_starts_like_the_marker_does_not_mark_a_process() {
        assert!(!lineage_started_with("JIYU_RUNNER").marked);
    }

    fn lineage_started_with(variable: &str) -> Lineage {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "listen::tests::helper_idle"])
            .env(IDLE, "1")
            .env_remove(RUN_MARKER)
            .env(variable, "1")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // `spawn` returns once the exec has closed the child's descriptors,
        // which on Linux is before the new image's arguments and environment
        // can be read: until then the child reads as this test binary with
        // no arguments and no marker.
        let mut processes = Processes::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let lineage = loop {
            let lineage = processes.lineage(child.id());
            let execed = lineage
                .commands
                .first()
                .is_some_and(|command| command.iter().any(|word| word == "--exact"));
            if execed || std::time::Instant::now() > deadline {
                break lineage;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(
            lineage
                .commands
                .first()
                .is_some_and(|command| command.iter().any(|word| word == "--exact")),
            "the child was read after its exec: {:?}",
            lineage.commands.first()
        );
        lineage
    }

    #[test]
    fn a_start_time_names_one_process_and_stays_the_same_across_exec() {
        let own = started_at(std::process::id()).expect("this process has a start time");
        assert_eq!(started_at(std::process::id()), Some(own), "read twice, the same");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_micros();
        assert!(u128::from(own) <= now, "{own} is not in the future of {now}");

        std::thread::sleep(std::time::Duration::from_millis(50));
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "read -r line; exec /bin/sleep 30"])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let before = started_at(child.id()).expect("the child has a start time");
        assert!(before > own, "a later process starts later: {before} after {own}");
        std::io::Write::write_all(child.stdin.as_mut().unwrap(), b"go\n").unwrap();
        let mut processes = Processes::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let execed = loop {
            let execed = processes
                .lineage(child.id())
                .commands
                .first()
                .is_some_and(|command| command.iter().any(|word| word.ends_with("sleep")));
            if execed || std::time::Instant::now() > deadline {
                break execed;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        let after = started_at(child.id());
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(execed, "the child was read after its exec");
        assert_eq!(after, Some(before), "exec keeps the start time");
        assert_eq!(started_at(child.id()), None, "a process that is gone has none");
    }

    #[test]
    fn reads_the_owner_and_working_directory_of_this_process() {
        let pid = std::process::id();
        let info = Processes::new().inspect(&[pid]).remove(&pid).unwrap();
        assert_eq!(info.uid, Some(crate::current_uid()));
        assert_eq!(info.cwd, Some(std::env::current_dir().unwrap()));
    }
}
