//! Registering the daemon to start at login (ADR 0010), as a user
//! `LaunchAgent` on macOS. No sudo is involved: `launchctl bootstrap gui/$UID`
//! loads a plist from `~/Library/LaunchAgents`.

use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::escape_xml as escape;

pub const LABEL: &str = "dev.jiyu.daemon";

/// The status the daemon exits with when it is handing itself over to a
/// new binary rather than stopping or failing (ADR 0019).
///
/// It has to be a failing status: `KeepAlive` below starts the daemon
/// again after a failed exit and not after a clean one, so a handover that
/// exited zero would leave nothing running — and zero is already spoken
/// for, as what a daemon says when it has found itself in a crash loop and
/// wants launchd to stop.
///
/// It is a status of its own rather than any failure because launchd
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

/// Which standard-port sockets launchd binds for the daemon (ADR 0006).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ports {
    /// Ports 80 and 443 on `127.0.0.1` and `::1`.
    Loopback,
    /// Ports 80 and 443 on `127.0.0.1` only, if launchd cannot bind `::1`.
    Ipv4Only,
    /// No sockets; the daemon listens on its unprivileged fallback ports.
    None,
}

#[derive(Clone, Debug)]
pub struct Agent {
    /// The jiyu binary launchd runs.
    pub program: PathBuf,
    pub ports: Ports,
    /// Where the daemon's stdout and stderr go.
    pub log: PathBuf,
    /// Variables the daemon must see as the CLI does, such as `XDG_DATA_HOME`,
    /// because a `LaunchAgent` does not inherit the user's shell environment.
    pub environment: Vec<(String, String)>,
}

pub fn plist_path(home: &Path) -> PathBuf {
    home.join("Library/LaunchAgents").join(format!("{LABEL}.plist"))
}

impl Agent {
    pub fn plist(&self) -> String {
        let mut out = String::new();
        out.push_str(concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
            "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
            "<plist version=\"1.0\">\n<dict>\n",
        ));
        let _ = writeln!(out, "  <key>Label</key><string>{LABEL}</string>");
        out.push_str("  <key>ProgramArguments</key>\n  <array>\n");
        for arg in [self.program.to_string_lossy().as_ref(), "daemon", "run"] {
            let _ = writeln!(out, "    <string>{}</string>", escape(arg));
        }
        out.push_str("  </array>\n");
        out.push_str("  <key>RunAtLoad</key><true/>\n");
        // Restart after a crash, not after a clean stop. A daemon handing
        // itself over to a new binary exits with [`HANDOVER_EXIT`] to be
        // started again by this rule.
        out.push_str("  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>\n");
        out.push_str("  <key>ThrottleInterval</key><integer>10</integer>\n");
        out.push_str("  <key>ProcessType</key><string>Interactive</string>\n");
        let log = escape(&self.log.to_string_lossy());
        let _ = writeln!(out, "  <key>StandardOutPath</key><string>{log}</string>");
        let _ = writeln!(out, "  <key>StandardErrorPath</key><string>{log}</string>");
        if !self.environment.is_empty() {
            out.push_str("  <key>EnvironmentVariables</key>\n  <dict>\n");
            for (key, value) in &self.environment {
                let _ = writeln!(
                    out,
                    "    <key>{}</key><string>{}</string>",
                    escape(key),
                    escape(value)
                );
            }
            out.push_str("  </dict>\n");
        }
        if self.ports != Ports::None {
            out.push_str("  <key>Sockets</key>\n  <dict>\n");
            for (name, port) in [("http", "80"), ("https", "443")] {
                let _ = writeln!(out, "    <key>{name}</key>\n    <array>");
                out.push_str(&socket("127.0.0.1", port, "IPv4"));
                if self.ports == Ports::Loopback {
                    out.push_str(&socket("::1", port, "IPv6"));
                }
                out.push_str("    </array>\n");
            }
            out.push_str("  </dict>\n");
        }
        out.push_str("</dict>\n</plist>\n");
        out
    }
}

fn socket(node: &str, port: &str, family: &str) -> String {
    format!(
        "      <dict><key>SockNodeName</key><string>{node}</string><key>SockServiceName</key><string>{port}</string><key>SockType</key><string>stream</string><key>SockFamily</key><string>{family}</string></dict>\n"
    )
}

fn domain() -> String {
    format!("gui/{}", crate::current_uid())
}

fn service() -> String {
    format!("{}/{LABEL}", domain())
}

/// Loads the agent's plist, which starts the daemon.
pub fn bootstrap(plist: &Path) -> io::Result<Result<(), String>> {
    run(Command::new("/bin/launchctl")
        .arg("bootstrap")
        .arg(domain())
        .arg(plist))
}

/// Unloads the agent, which stops the daemon. The plist stays, so it loads
/// again at the next login.
pub fn bootout() -> io::Result<Result<(), String>> {
    run(Command::new("/bin/launchctl").arg("bootout").arg(service()))
}

pub fn is_loaded() -> bool {
    Command::new("/bin/launchctl")
        .arg("print")
        .arg(service())
        .output()
        .is_ok_and(|out| out.status.success())
}

fn run(command: &mut Command) -> io::Result<Result<(), String>> {
    let output = command.output()?;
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
    fn the_plist_parses_as_a_property_list() {
        let dir = std::env::temp_dir().join(format!("jiyu-plist-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("agent.plist");
        std::fs::write(&path, agent(Ports::Loopback).plist()).unwrap();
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
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
