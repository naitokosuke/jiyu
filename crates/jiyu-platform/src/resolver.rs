//! The supplemental resolver file that sends one domain to jiyu's own DNS
//! (ADR 0003).
//!
//! macOS reads `/etc/resolver/<domain>` and asks the name server it gives
//! for every name under that domain, and for no other name. The file takes
//! a port, which is what lets jiyu answer from an unprivileged one.
//!
//! Only writing it needs privilege, and only once, so it goes through
//! `sudo` and only from a command the user just ran — `jiyu init`, `jiyu
//! doctor --fix`, or `jiyu uninstall` (requirements: 権限境界). Reading it
//! needs nothing, and the daemon reads it at every start to decide whether
//! to answer at all.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, thiserror::Error)]
pub enum ResolverError {
    #[error("a supplemental resolver file is a macOS thing; this OS has no /etc/resolver")]
    Unsupported,
    #[error("running `{0}` failed: {1}")]
    Spawn(&'static str, #[source] std::io::Error),
    #[error("`sudo {0}` did not succeed ({1})")]
    Refused(&'static str, std::process::ExitStatus),
    #[error("{0:?} is not a domain name, so jiyu will not write a file named after it under /etc")]
    NotADomain(String),
}

/// Where macOS looks for per-domain resolvers. The directory does not exist
/// on a machine that has never had one.
pub const DIR: &str = "/etc/resolver";

const MKDIR: &str = "/bin/mkdir";
const TEE: &str = "/usr/bin/tee";
const RM: &str = "/bin/rm";

/// The loopback address jiyu's DNS answers on, and the only one this file
/// ever names.
const NAMESERVER: &str = "127.0.0.1";

/// Whether this OS reads `/etc/resolver` at all.
pub fn is_supported() -> bool {
    cfg!(target_os = "macos")
}

pub fn path(domain: &str) -> PathBuf {
    Path::new(DIR).join(domain)
}

/// Whether `domain` is a domain name, and so safe to name a file after.
///
/// [`path`] joins it onto `/etc/resolver`, and what is written there is
/// written as root. Today the only caller passes the TLD, which is a
/// constant — but the requirements have it becoming a setting
/// (割り当てる名前の TLD), and on the day it does, anything that reaches
/// this from a file the user edits would otherwise choose a path for a
/// root write: `../../..` and a name of its own is all it would take.
///
/// So the check is here, where the path is built, rather than at the
/// caller that does not exist yet. Labels of letters, digits and hyphens,
/// separated by dots, which is what a resolver file may be named after
/// (resolver(5)) and which cannot contain a separator or a `..`.
fn is_domain(domain: &str) -> bool {
    !domain.is_empty()
        && domain.len() <= 253
        && domain.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

/// What jiyu writes for `domain`: one name server on loopback, and the
/// port its DNS listens on (resolver(5)).
///
/// The comment is for whoever finds the file later — it is under `/etc`,
/// where nothing else explains itself, and the machine it was written on
/// is one where the names do not resolve without it.
pub fn contents(domain: &str, port: u16) -> String {
    format!(
        "# Written by jiyu, so that *.{domain} resolves to loopback on a machine\n\
         # whose resolver does not do it by itself.\n\
         # jiyu's DNS answers for {domain} and for nothing else, always with a\n\
         # loopback address, and never forwards a query anywhere.\n\
         # `jiyu uninstall` removes this file.\n\
         nameserver {NAMESERVER}\n\
         port {port}\n"
    )
}

/// Whether the file for `domain` is there and sends queries to jiyu's DNS
/// on `port`.
///
/// The contents decide, not the file's existence: a resolver file someone
/// else wrote for the same domain points somewhere else, and jiyu must
/// neither count it as its own nor answer on a port nothing asks.
pub fn points_at(domain: &str, port: u16) -> bool {
    let Ok(text) = std::fs::read_to_string(path(domain)) else {
        return false;
    };
    names_jiyu(&text, port)
}

fn names_jiyu(text: &str, port: u16) -> bool {
    let mut nameserver = false;
    let mut on_port = false;
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or_default().trim();
        let Some((key, value)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        match key {
            "nameserver" => nameserver |= value.trim() == NAMESERVER,
            "port" => on_port |= value.trim().parse() == Ok(port),
            _ => {}
        }
    }
    nameserver && on_port
}

/// Writes the resolver file for `domain`, creating `/etc/resolver` when
/// this machine has never had one.
///
/// `tee` rather than a redirection, because a redirection would need a
/// shell and the domain would travel through it. Nothing here is
/// interpreted: the contents go over `tee`'s standard input, and the only
/// argument is a path jiyu built itself.
pub fn install(domain: &str, port: u16) -> Result<(), ResolverError> {
    // Before anything else, including the question of which OS this is: a
    // name that is not a domain is refused everywhere, so that the refusal
    // does not depend on where the code happens to be running.
    if !is_domain(domain) {
        return Err(ResolverError::NotADomain(domain.to_owned()));
    }
    if !is_supported() {
        return Err(ResolverError::Unsupported);
    }
    if !Path::new(DIR).is_dir() {
        let status = mkdir_command()
            .status()
            .map_err(|err| ResolverError::Spawn(MKDIR, err))?;
        if !status.success() {
            return Err(ResolverError::Refused(MKDIR, status));
        }
    }
    // `tee` writes the file and echoes it; only the writing is wanted, and
    // `jiyu init` has its own thing to say about what it just did.
    let mut child = write_command(domain)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .map_err(|err| ResolverError::Spawn(TEE, err))?;
    child
        .stdin
        .take()
        .expect("tee was given a pipe for its standard input")
        .write_all(contents(domain, port).as_bytes())
        .map_err(|err| ResolverError::Spawn(TEE, err))?;
    let status = child.wait().map_err(|err| ResolverError::Spawn(TEE, err))?;
    if status.success() {
        Ok(())
    } else {
        Err(ResolverError::Refused(TEE, status))
    }
}

/// Takes the resolver file away. `/etc/resolver` itself stays: another
/// tool may have put its own file there, and an empty directory costs
/// nothing.
///
/// A file that is not there is not a failure, so an uninstall after a
/// half-finished install still gets to the end.
pub fn remove(domain: &str) -> Result<(), ResolverError> {
    if !is_domain(domain) {
        return Err(ResolverError::NotADomain(domain.to_owned()));
    }
    if !is_supported() {
        return Err(ResolverError::Unsupported);
    }
    let status = remove_command(domain)
        .status()
        .map_err(|err| ResolverError::Spawn(RM, err))?;
    if status.success() {
        Ok(())
    } else {
        Err(ResolverError::Refused(RM, status))
    }
}

fn mkdir_command() -> Command {
    let mut command = Command::new("/usr/bin/sudo");
    command.arg(MKDIR).args(["-p", "-m", "755", DIR]);
    command
}

fn write_command(domain: &str) -> Command {
    let mut command = Command::new("/usr/bin/sudo");
    command.arg(TEE).arg(path(domain));
    command
}

fn remove_command(domain: &str) -> Command {
    let mut command = Command::new("/usr/bin/sudo");
    command.arg(RM).arg("-f").arg(path(domain));
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(command: &Command) -> Vec<String> {
        command
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    /// resolver(5): one name server, and the port it answers on. The
    /// address has to be loopback — the whole point is that these names
    /// never leave the machine.
    #[test]
    fn names_one_loopback_server_and_its_port() {
        let file = contents("localhost", 8453);
        assert!(file.contains("\nnameserver 127.0.0.1\n"), "{file}");
        assert!(file.contains("\nport 8453\n"), "{file}");
        assert!(file.starts_with('#'), "the file says who wrote it: {file}");
    }

    /// What is in the file decides whether jiyu's DNS is being asked
    /// anything, so a file pointing at something else — another tool's
    /// resolver, or a jiyu that listened on another port — is not jiyu's.
    #[test]
    fn a_resolver_file_pointing_elsewhere_is_not_jiyus() {
        assert!(names_jiyu(&contents("localhost", 8453), 8453));
        assert!(!names_jiyu(&contents("localhost", 8453), 5353));
        assert!(!names_jiyu("nameserver 8.8.8.8\nport 8453\n", 8453));
        // Without a port the resolver would ask 53, where jiyu is not.
        assert!(!names_jiyu("nameserver 127.0.0.1\n", 8453));
        assert!(!names_jiyu("", 8453));
        // A comment is not a setting.
        assert!(!names_jiyu("# nameserver 127.0.0.1\n# port 8453\n", 8453));
    }

    #[test]
    fn writes_and_removes_the_file_as_root() {
        let write = write_command("localhost");
        assert_eq!(write.get_program(), "/usr/bin/sudo");
        assert_eq!(args(&write), ["/usr/bin/tee", "/etc/resolver/localhost"]);

        assert_eq!(
            args(&mkdir_command()),
            ["/bin/mkdir", "-p", "-m", "755", "/etc/resolver"]
        );

        let remove = remove_command("localhost");
        assert_eq!(remove.get_program(), "/usr/bin/sudo");
        assert_eq!(args(&remove), ["/bin/rm", "-f", "/etc/resolver/localhost"]);
    }

    /// The name decides a path written as root. The only caller passes a
    /// constant today, and the requirements have that constant becoming a
    /// setting, so what is refused is refused here rather than there.
    #[test]
    fn only_a_domain_name_may_name_a_file_under_etc() {
        for domain in ["localhost", "test", "jiyu-dev.localhost", "a.b.c"] {
            assert!(is_domain(domain), "{domain}");
        }
        for domain in [
            "../../../etc/sudoers",
            "..",
            ".",
            "with/slash",
            "",
            "trailing.",
            "-lead",
            "trail-",
            "with space",
            "nul\0byte",
        ] {
            assert!(!is_domain(domain), "{domain}");
        }

        let refused = install("../../etc/sudoers", 8453).expect_err("a path is not a domain");
        assert!(matches!(refused, ResolverError::NotADomain(_)), "{refused}");
        let refused = remove("../../etc/sudoers").expect_err("a path is not a domain");
        assert!(matches!(refused, ResolverError::NotADomain(_)), "{refused}");
    }
}
