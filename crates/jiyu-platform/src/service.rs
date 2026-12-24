//! Registering the daemon to start at login (ADR 0010), as a user
//! `LaunchAgent` on macOS. No sudo is involved: `launchctl bootstrap gui/$UID`
//! loads a plist from `~/Library/LaunchAgents`.

use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};
#[cfg(any(not(target_os = "linux"), test))]
use std::process::Command;

use crate::escape_xml as escape;

pub const LABEL: &str = "dev.jiyu.daemon";

pub const MANAGER: &str = if cfg!(target_os = "linux") {
    "systemd"
} else {
    "launchd"
};

/// launchd binds the sockets of the `Sockets` entry while it loads a job
/// and never again, and it refuses to bootstrap a job it already holds, so
/// the way back runs through `bootout` and `bootstrap`. Whoever runs those
/// two has to outlive the daemon between them, and the daemon cannot:
/// booting its own job out is what stops it. So it asks launchd for a
/// second job, which launchd runs in a life of its own, and that job loads
/// the daemon again.
pub const RELOAD_LABEL: &str = "dev.jiyu.reload";

/// It has to be a failing status: `KeepAlive` below starts the daemon
/// again after a failed exit and not after a clean one, so a handover that
/// exited zero would leave nothing running — and zero is already spoken
/// for, as what a daemon says when it has found itself in a crash loop and
/// wants launchd to stop.
/// cannot otherwise tell a handover from a panic, and reports it as `last
/// exit code` for as long as the job is loaded. What keeps the handover
/// out of jiyu's own count of crashes is not this, though — that count is
/// of starts, not exits, and the daemon marks the start it is about to
/// cause (`jiyu::daemon::starts::note_handover`). This is what anyone
/// reading launchd rather than jiyu has to go on.
///
/// A handover cannot be the crash loop it might be mistaken for: it
/// happens only after the bundle has been rebuilt from the binary that
/// changed, so the daemon that comes back finds nothing to do.
pub const HANDOVER_EXIT: u8 = 75;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ports {
    Loopback,
    Ipv4Only,
    None,
}

#[derive(Clone, Debug)]
pub struct Agent {
    pub program: PathBuf,
    pub ports: Ports,
    pub log: PathBuf,
    /// Variables the daemon must see as the CLI does, such as `XDG_DATA_HOME`,
    /// because a `LaunchAgent` does not inherit the user's shell environment.
    pub environment: Vec<(String, String)>,
}

/// The one-shot job that loads the daemon's job again, so that launchd
/// binds the standard-port sockets afresh ([`RELOAD_LABEL`]).
///
/// It is the daemon's own binary under `daemon reload`, because what it has
/// to do — write the plist, ask launchd for the ports, fall back to none if
/// they are gone again — is what `jiyu init` already does.
#[derive(Clone, Debug)]
pub struct Reload {
    /// The jiyu binary launchd runs, which is the copy inside jiyu.app,
    /// exactly as for the daemon itself (ADR 0019).
    pub program: PathBuf,
    /// Where its stdout and stderr go: the daemon's log, so that a reload
    /// that failed is read where the daemon that asked for it is read.
    pub log: PathBuf,
    pub environment: Vec<(String, String)>,
}

pub fn plist_path(home: &Path) -> PathBuf {
    home.join("Library/LaunchAgents").join(format!("{LABEL}.plist"))
}

const PLIST_MODE: u32 = 0o644;

pub fn write_plist(path: &Path, contents: &str) -> io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};

    let dir = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "a plist path names no file"))?;
    let mut temporary_name = std::ffi::OsString::from(".");
    temporary_name.push(name);
    temporary_name.push(format!(".jiyu-{}", std::process::id()));
    let temporary = dir.join(temporary_name);
    match std::fs::remove_file(&temporary) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
        _ => {}
    }
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(PLIST_MODE)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&temporary)
        .and_then(|mut file| {
            file.set_permissions(std::fs::Permissions::from_mode(PLIST_MODE))?;
            file.write_all(contents.as_bytes())?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&temporary, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

pub fn definition_path(home: &Path) -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        crate::systemd::unit_path(home)
    }
    #[cfg(not(target_os = "linux"))]
    {
        plist_path(home)
    }
}

pub fn started_by_service() -> bool {
    #[cfg(target_os = "linux")]
    let variable = crate::systemd::MARK;
    #[cfg(not(target_os = "linux"))]
    let variable = "XPC_SERVICE_NAME";
    std::env::var(variable).as_deref() == Ok(LABEL)
}

pub fn binary_binds_low_ports(program: &Path) -> Option<bool> {
    #[cfg(target_os = "linux")]
    {
        crate::systemd::binds_low_ports(program).ok()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = program;
        None
    }
}

pub fn unregister() -> io::Result<Result<(), String>> {
    #[cfg(target_os = "linux")]
    {
        crate::systemd::disable()
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok(Ok(()))
    }
}

impl Agent {
    pub fn plist(&self) -> String {
        job(&Job {
            label: LABEL,
            program: &self.program,
            arguments: &["daemon", "run"],
            log: &self.log,
            environment: &self.environment,
            // Restart after a crash, not after a clean stop. A daemon
            // handing itself over to a new binary exits with
            // [`HANDOVER_EXIT`] to be started again by this rule.
            restart_after_a_failure: true,
            ports: self.ports,
        })
    }
}

impl Reload {
    pub fn plist(&self) -> String {
        job(&Job {
            label: RELOAD_LABEL,
            program: &self.program,
            arguments: &["daemon", "reload"],
            log: &self.log,
            environment: &self.environment,
            // It does its one thing and ends. Starting it again after a
            // failure would be launchd retrying the very thing jiyu keeps
            // to a rate of its own (`jiyu::daemon::retake`).
            restart_after_a_failure: false,
            // The sockets belong to the daemon's job, and only the process
            // launchd started for that job may take them.
            ports: Ports::None,
        })
    }
}

struct Job<'a> {
    label: &'a str,
    program: &'a Path,
    arguments: &'a [&'a str],
    log: &'a Path,
    environment: &'a [(String, String)],
    restart_after_a_failure: bool,
    ports: Ports,
}

fn job(job: &Job) -> String {
    let mut out = String::new();
    out.push_str(concat!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
        "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
        "<plist version=\"1.0\">\n<dict>\n",
    ));
    let _ = writeln!(out, "  <key>Label</key><string>{}</string>", job.label);
    out.push_str("  <key>ProgramArguments</key>\n  <array>\n");
    for arg in std::iter::once(job.program.to_string_lossy().as_ref()).chain(job.arguments.iter().copied()) {
        let _ = writeln!(out, "    <string>{}</string>", escape(arg));
    }
    out.push_str("  </array>\n");
    out.push_str("  <key>RunAtLoad</key><true/>\n");
    if job.restart_after_a_failure {
        out.push_str("  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>\n");
        out.push_str("  <key>ThrottleInterval</key><integer>10</integer>\n");
    }
    out.push_str("  <key>ProcessType</key><string>Interactive</string>\n");
    let log = escape(&job.log.to_string_lossy());
    let _ = writeln!(out, "  <key>StandardOutPath</key><string>{log}</string>");
    let _ = writeln!(out, "  <key>StandardErrorPath</key><string>{log}</string>");
    if !job.environment.is_empty() {
        out.push_str("  <key>EnvironmentVariables</key>\n  <dict>\n");
        for (key, value) in job.environment {
            let _ = writeln!(
                out,
                "    <key>{}</key><string>{}</string>",
                escape(key),
                escape(value)
            );
        }
        out.push_str("  </dict>\n");
    }
    if job.ports != Ports::None {
        out.push_str("  <key>Sockets</key>\n  <dict>\n");
        for (name, port) in [("http", "80"), ("https", "443")] {
            let _ = writeln!(out, "    <key>{name}</key>\n    <array>");
            out.push_str(&socket("127.0.0.1", port, "IPv4"));
            if job.ports == Ports::Loopback {
                out.push_str(&socket("::1", port, "IPv6"));
            }
            out.push_str("    </array>\n");
        }
        out.push_str("  </dict>\n");
    }
    out.push_str("</dict>\n</plist>\n");
    out
}

fn socket(node: &str, port: &str, family: &str) -> String {
    format!(
        "      <dict><key>SockNodeName</key><string>{node}</string><key>SockServiceName</key><string>{port}</string><key>SockType</key><string>stream</string><key>SockFamily</key><string>{family}</string></dict>\n"
    )
}

#[cfg(not(target_os = "linux"))]
fn domain() -> String {
    format!("gui/{}", crate::current_uid())
}

#[cfg(not(target_os = "linux"))]
fn service(label: &str) -> String {
    format!("{}/{label}", domain())
}

/// Loads a plist, which starts the job it describes.
///
/// The path may be anywhere: launchd reads `~/Library/LaunchAgents` at
/// login, and takes any path here. The one-shot reloader's plist is kept
/// out of that directory for that reason — it is to run when jiyu asks and
/// at no other time.
pub fn bootstrap(plist: &Path) -> io::Result<Result<(), String>> {
    #[cfg(target_os = "linux")]
    {
        let _ = plist;
        crate::systemd::start()
    }
    #[cfg(not(target_os = "linux"))]
    {
        run(Command::new("/bin/launchctl")
            .arg("bootstrap")
            .arg(domain())
            .arg(plist))
    }
}

/// Unloads the agent, which stops the daemon. The plist stays, so it loads
/// again at the next login.
pub fn bootout() -> io::Result<Result<(), String>> {
    #[cfg(target_os = "linux")]
    {
        crate::systemd::stop()
    }
    #[cfg(not(target_os = "linux"))]
    {
        bootout_label(LABEL)
    }
}

/// Unloads the one-shot reloader, so that the next one can be loaded: a
/// job that has run and exited is still a job launchd holds, and it would
/// refuse to bootstrap a second one under the same label.
pub fn bootout_reload() -> io::Result<Result<(), String>> {
    #[cfg(target_os = "linux")]
    {
        Ok(Ok(()))
    }
    #[cfg(not(target_os = "linux"))]
    {
        bootout_label(RELOAD_LABEL)
    }
}

#[cfg(not(target_os = "linux"))]
fn bootout_label(label: &str) -> io::Result<Result<(), String>> {
    run(Command::new("/bin/launchctl").arg("bootout").arg(service(label)))
}

pub fn is_loaded() -> bool {
    #[cfg(target_os = "linux")]
    {
        crate::systemd::is_active()
    }
    #[cfg(not(target_os = "linux"))]
    {
        loaded(LABEL)
    }
}

pub fn reload_is_loaded() -> bool {
    #[cfg(target_os = "linux")]
    {
        false
    }
    #[cfg(not(target_os = "linux"))]
    {
        loaded(RELOAD_LABEL)
    }
}

/// Asks the daemon at `pid` to stop, for a daemon launchd does not hold:
/// one the user started with `jiyu daemon run` (#173).
///
/// SIGTERM, because that is what the daemon already shuts down on
/// (`jiyu::daemon::api::shutdown_signal`) and what launchd sends a job it
/// boots out, so a daemon started by hand ends the same way as one
/// launchd started — its listeners closed and its control socket removed.
pub fn terminate(pid: u32) -> io::Result<()> {
    let pid = libc::pid_t::try_from(pid)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, format!("{pid} is not a process id")))?;
    // SAFETY: kill has no preconditions; a pid that is gone is reported as
    // ESRCH rather than signalling anything.
    if unsafe { libc::kill(pid, libc::SIGTERM) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "linux"))]
fn loaded(label: &str) -> bool {
    Command::new("/bin/launchctl")
        .arg("print")
        .arg(service(label))
        .output()
        .is_ok_and(|out| out.status.success())
}

#[cfg(not(target_os = "linux"))]
fn run(command: &mut Command) -> io::Result<Result<(), String>> {
    let output = command.output().map_err(|err| {
        io::Error::new(
            err.kind(),
            format!("running {}: {err}", command.get_program().display()),
        )
    })?;
    Ok(if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(ports: Ports) -> Agent {
        Agent {
            program: PathBuf::from("/opt/homebrew/bin/jiyu"),
            ports,
            log: PathBuf::from("/Users/a/.local/state/jiyu/daemon.log"),
            environment: vec![("XDG_DATA_HOME".into(), "/Users/a/data".into())],
        }
    }

    fn reload() -> Reload {
        Reload {
            program: PathBuf::from("/Users/a/.local/share/jiyu/jiyu.app/Contents/MacOS/jiyu"),
            log: PathBuf::from("/Users/a/.local/state/jiyu/daemon.log"),
            environment: vec![("XDG_DATA_HOME".into(), "/Users/a/data".into())],
        }
    }

    #[test]
    fn terminating_asks_a_process_of_this_users_to_stop() {
        let mut child = Command::new("/bin/sh")
            .args(["-c", "sleep 30"])
            .spawn()
            .expect("starting a process to stop");
        terminate(child.id()).expect("sending SIGTERM");
        let status = child.wait().expect("waiting for it to stop");
        assert!(!status.success(), "{status}");
        assert_eq!(
            std::os::unix::process::ExitStatusExt::signal(&status),
            Some(libc::SIGTERM)
        );
    }

    #[test]
    fn terminating_a_process_that_is_gone_says_so() {
        let mut child = Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .spawn()
            .expect("starting a process");
        let pid = child.id();
        child.wait().unwrap();
        // The pid is this process's own zombie child until it is reaped, so
        // the signal lands nowhere once `wait` has taken it.
        let err = terminate(pid).expect_err("a pid that is gone");
        assert_eq!(err.raw_os_error(), Some(libc::ESRCH));
    }

    #[test]
    fn a_pid_past_what_the_os_numbers_is_refused_rather_than_signalling_every_process() {
        let err = terminate(u32::MAX).expect_err("u32::MAX is -1 as a pid_t");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("is not a process id"), "{err}");
    }

    #[test]
    fn the_agent_is_written_where_launchd_looks_for_a_users_agents() {
        assert_eq!(
            plist_path(Path::new("/Users/a")),
            Path::new("/Users/a/Library/LaunchAgents/dev.jiyu.daemon.plist")
        );
    }

    #[test]
    fn runs_the_daemon_at_login_and_after_a_crash() {
        let plist = agent(Ports::Loopback).plist();
        assert!(plist.contains(
            "<string>/opt/homebrew/bin/jiyu</string>\n    <string>daemon</string>\n    <string>run</string>"
        ));
        assert!(plist.contains("<key>RunAtLoad</key><true/>"));
        assert!(plist.contains("<key>SuccessfulExit</key><false/>"));
        assert!(plist.contains("<key>XDG_DATA_HOME</key><string>/Users/a/data</string>"));
    }

    #[test]
    fn asks_launchd_for_the_standard_ports_on_both_loopbacks() {
        let plist = agent(Ports::Loopback).plist();
        for port in ["80", "443"] {
            assert!(plist.contains(&format!(
                "<string>127.0.0.1</string><key>SockServiceName</key><string>{port}</string>"
            )));
            assert!(plist.contains(&format!(
                "<string>::1</string><key>SockServiceName</key><string>{port}</string>"
            )));
        }
        assert!(plist.contains("<key>http</key>") && plist.contains("<key>https</key>"));
    }

    #[test]
    fn can_leave_out_ipv6_or_all_sockets() {
        let v4 = agent(Ports::Ipv4Only).plist();
        assert!(v4.contains("127.0.0.1") && !v4.contains("::1"));
        assert!(!agent(Ports::None).plist().contains("<key>Sockets</key>"));
    }

    #[test]
    fn the_reloader_runs_once_and_takes_no_sockets() {
        let plist = reload().plist();
        assert!(plist.contains(&format!("<key>Label</key><string>{RELOAD_LABEL}</string>")));
        assert!(plist.contains("<string>daemon</string>\n    <string>reload</string>"));
        assert!(plist.contains("<key>RunAtLoad</key><true/>"));
        assert!(
            !plist.contains("<key>KeepAlive</key>"),
            "a reloader launchd restarts would retry at launchd's pace, not jiyu's"
        );
        assert!(!plist.contains("<key>Sockets</key>"));
    }

    #[test]
    fn the_plists_parse_as_property_lists() {
        let dir = std::env::temp_dir().join(format!("jiyu-plist-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, contents) in [
            ("agent.plist", agent(Ports::Loopback).plist()),
            ("reload.plist", reload().plist()),
        ] {
            let path = dir.join(name);
            std::fs::write(&path, contents).unwrap();
            if cfg!(target_os = "macos") {
                let status = Command::new("/usr/bin/plutil")
                    .arg("-lint")
                    .arg(&path)
                    .output()
                    .unwrap();
                assert!(
                    status.status.success(),
                    "{}",
                    String::from_utf8_lossy(&status.stdout)
                );
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn a_service_is_its_label_in_this_users_gui_domain() {
        assert_eq!(
            service(RELOAD_LABEL),
            format!("gui/{}/dev.jiyu.reload", crate::current_uid())
        );
    }

    #[test]
    fn a_plist_is_written_whole_and_writable_by_its_owner_alone() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(format!("{LABEL}.plist"));
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o7777;

        write_plist(&path, "<plist>new</plist>").unwrap();
        assert_eq!(mode(&path), 0o644);

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o664)).unwrap();
        write_plist(&path, "<plist>again</plist>").unwrap();
        assert_eq!(mode(&path), 0o644);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "<plist>again</plist>");

        let left: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left, [path.file_name().unwrap()]);
    }
}
