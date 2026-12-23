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

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::TEE;

#[derive(Debug, thiserror::Error)]
pub enum ResolverError {
    #[error("a supplemental resolver file is a macOS thing; this OS has no /etc/resolver")]
    Unsupported,
    #[error("running `{0}` failed: {1}")]
    Spawn(&'static str, #[source] std::io::Error),
    #[error(
        "`sudo {0}` did not succeed ({1}); sudo needs your password here, so run the command again to retry"
    )]
    Refused(&'static str, std::process::ExitStatus),
    #[error("{0:?} is not a domain name, so jiyu will not write a file named after it under /etc")]
    NotADomain(String),
}

pub const DIR: &str = "/etc/resolver";

const MKDIR: &str = "/bin/mkdir";
const RM: &str = "/bin/rm";

const NAMESERVER: &str = "127.0.0.1";

const MAX_DOMAIN_LEN: usize = 253;

pub fn is_supported() -> bool {
    cfg!(target_os = "macos")
}

pub fn path(domain: &str) -> PathBuf {
    Path::new(DIR).join(domain)
}

/// [`path`] joins it onto `/etc/resolver`, and what is written there is
/// written as root. The caller passes the TLD, which comes from a file the
/// user edits (ADR 0032); a value that reached this unchecked would choose
/// a path for a root write: `../../..` and a name of its own is all it
/// would take. The setting only takes three names, and this is checked
/// again here, where the path is built. Labels of letters, digits and hyphens,
/// separated by dots, which is what a resolver file may be named after
/// (resolver(5)) and which cannot contain a separator or a `..`.
pub(crate) fn is_domain(domain: &str) -> bool {
    domain.len() <= MAX_DOMAIN_LEN && jiyu_core::label::count_labels(domain).is_some()
}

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
    let status = crate::feed(&mut write_command(domain), contents(domain, port).as_bytes())
        .map_err(|err| ResolverError::Spawn(TEE, err))?;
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
    crate::sudo_tee(&path(domain))
}

fn remove_command(domain: &str) -> Command {
    let mut command = Command::new("/usr/bin/sudo");
    command.arg(RM).arg("-f").arg(path(domain));
    command
}

#[cfg(kani)]
mod verification {
    use super::*;

    const DOMAIN: usize = 12;

    #[kani::proof]
    #[kani::unwind(14)]
    fn a_domain_is_one_path_component_that_is_not_a_dot() {
        let bytes: [u8; DOMAIN] = kani::any();
        let len: usize = kani::any();
        kani::assume(len <= DOMAIN);
        let Ok(domain) = std::str::from_utf8(&bytes[..len]) else {
            return;
        };
        if is_domain(domain) {
            assert!(!domain.is_empty());
            assert!(domain != "." && domain != "..");
            assert!(
                domain
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args;

    #[test]
    fn names_one_loopback_server_and_its_port() {
        let file = contents("localhost", 8453);
        assert!(file.contains("\nnameserver 127.0.0.1\n"), "{file}");
        assert!(file.contains("\nport 8453\n"), "{file}");
        assert!(file.starts_with('#'), "the file says who wrote it: {file}");
    }

    #[test]
    fn a_resolver_file_pointing_elsewhere_is_not_jiyus() {
        assert!(names_jiyu(&contents("localhost", 8453), 8453));
        assert!(!names_jiyu(&contents("localhost", 8453), 5353));
        assert!(!names_jiyu("nameserver 8.8.8.8\nport 8453\n", 8453));
        assert!(!names_jiyu("nameserver 127.0.0.1\n", 8453));
        assert!(!names_jiyu("", 8453));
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
            "Localhost",
            "a--b.localhost",
        ] {
            assert!(!is_domain(domain), "{domain}");
        }

        let longest = [
            &"a".repeat(63)[..],
            &"b".repeat(63),
            &"c".repeat(63),
            &"d".repeat(61),
        ]
        .join(".");
        assert_eq!(longest.len(), MAX_DOMAIN_LEN);
        assert!(is_domain(&longest));
        assert!(!is_domain(&format!("{longest}d")));

        let refused = install("../../etc/sudoers", 8453).expect_err("a path is not a domain");
        assert!(matches!(refused, ResolverError::NotADomain(_)), "{refused}");
        let refused = remove("../../etc/sudoers").expect_err("a path is not a domain");
        assert!(matches!(refused, ResolverError::NotADomain(_)), "{refused}");
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::*;

    fn domain() -> impl Strategy<Value = String> {
        "[a-z0-9](-?[a-z0-9]){0,9}(\\.[a-z0-9](-?[a-z0-9]){0,9}){0,2}"
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

        #[test]
        fn the_file_jiyu_writes_names_jiyu_on_its_port_and_no_other(
            domain in domain(),
            port in any::<u16>(),
            other in any::<u16>(),
        ) {
            prop_assert!(is_domain(&domain));
            let text = contents(&domain, port);
            prop_assert!(names_jiyu(&text, port));
            prop_assert_eq!(names_jiyu(&text, other), other == port);
        }

        #[test]
        fn a_domain_that_passes_is_one_file_directly_in_the_resolver_directory(domain in "(\\PC|\\.\\.|/){0,20}") {
            if is_domain(&domain) {
                let path = path(&domain);
                prop_assert_eq!(path.parent(), Some(Path::new(DIR)));
                prop_assert_eq!(path.file_name().and_then(|name| name.to_str()), Some(domain.as_str()));
            }
        }

        #[test]
        fn any_resolver_file_is_read_without_panicking(text in "(\\PC|\\n|nameserver |port ){0,80}", port in any::<u16>()) {
            let _ = names_jiyu(&text, port);
        }
    }
}
