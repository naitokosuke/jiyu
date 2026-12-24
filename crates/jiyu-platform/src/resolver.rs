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
    #[error(
        "{file} is already there and is not the file jiyu writes, so jiyu will not replace it; if *.{domain} should go to jiyu's DNS, move it out of /etc/resolver (`sudo mv {file} /etc/resolver.{domain}.bak`) and run the command again",
        file = path(.domain).display()
    )]
    Foreign { domain: String },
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
    std::fs::read(path(domain)).is_ok_and(|text| names_jiyu(&text, domain, port))
}

fn names_jiyu(text: &[u8], domain: &str, port: u16) -> bool {
    text == contents(domain, port).as_bytes()
}

fn foreign(read: std::io::Result<Vec<u8>>, domain: &str, port: u16) -> bool {
    match read {
        Ok(text) => !names_jiyu(&text, domain, port),
        Err(err) => err.kind() != std::io::ErrorKind::NotFound,
    }
}

pub fn may_write(domain: &str, port: u16) -> Result<(), ResolverError> {
    if !is_domain(domain) {
        return Err(ResolverError::NotADomain(domain.to_owned()));
    }
    if foreign(std::fs::read(path(domain)), domain, port) {
        return Err(ResolverError::Foreign {
            domain: domain.to_owned(),
        });
    }
    Ok(())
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
    may_write(domain, port)?;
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
    fn the_bytes_jiyu_writes_stay_what_files_on_disk_already_hold() {
        assert_eq!(
            contents("localhost", 8453),
            "# Written by jiyu, so that *.localhost resolves to loopback on a machine\n\
             # whose resolver does not do it by itself.\n\
             # jiyu's DNS answers for localhost and for nothing else, always with a\n\
             # loopback address, and never forwards a query anywhere.\n\
             # `jiyu uninstall` removes this file.\n\
             nameserver 127.0.0.1\n\
             port 8453\n"
        );
    }

    #[test]
    fn a_resolver_file_pointing_elsewhere_is_not_jiyus() {
        let ours = contents("localhost", 8453);
        assert!(names_jiyu(ours.as_bytes(), "localhost", 8453));
        assert!(!names_jiyu(ours.as_bytes(), "localhost", 5353));
        assert!(!names_jiyu(b"nameserver 8.8.8.8\nport 8453\n", "localhost", 8453));
        assert!(!names_jiyu(b"nameserver 127.0.0.1\n", "localhost", 8453));
        assert!(!names_jiyu(b"", "localhost", 8453));
        assert!(!names_jiyu(
            b"# nameserver 127.0.0.1\n# port 8453\n",
            "localhost",
            8453
        ));
    }

    #[test]
    fn a_file_naming_another_server_beside_jiyus_is_not_jiyus() {
        let mixed = b"nameserver 8.8.8.8\nnameserver 127.0.0.1\nport 8453\n";
        assert!(!names_jiyu(mixed, "localhost", 8453));
    }

    #[test]
    fn jiyus_file_with_a_line_added_by_hand_is_not_jiyus() {
        let edited = format!("{}nameserver 192.168.1.53\n", contents("test", 8453));
        assert!(!names_jiyu(edited.as_bytes(), "test", 8453));
    }

    #[test]
    fn jiyus_file_followed_by_another_port_is_not_jiyus() {
        let edited = format!("{}port 5353\n", contents("test", 8453));
        assert!(!names_jiyu(edited.as_bytes(), "test", 8453));
    }

    #[test]
    fn a_bare_file_with_jiyus_two_lines_is_not_jiyus() {
        assert!(!names_jiyu(b"nameserver 127.0.0.1\nport 8453\n", "test", 8453));
    }

    #[test]
    fn the_file_jiyu_writes_for_another_tld_is_not_jiyus_for_this_one() {
        let other = contents("localhost", 8453);
        assert!(!names_jiyu(other.as_bytes(), "test", 8453));
    }

    #[test]
    fn jiyu_writes_the_file_where_there_is_none() {
        let missing = Err(std::io::Error::from(std::io::ErrorKind::NotFound));
        assert!(!foreign(missing, "test", 8453));
    }

    #[test]
    fn jiyu_may_write_again_the_file_it_wrote_itself() {
        assert!(!foreign(Ok(contents("test", 8453).into_bytes()), "test", 8453));
    }

    #[test]
    fn jiyu_refuses_to_replace_a_resolver_file_it_did_not_write() {
        assert!(foreign(Ok(b"nameserver 10.0.0.53\n".to_vec()), "test", 8453));
        assert!(foreign(Ok(Vec::new()), "test", 8453));
    }

    #[test]
    fn jiyu_refuses_to_replace_its_own_file_once_a_line_was_added_by_hand() {
        let edited = format!("{}nameserver 192.168.1.53\n", contents("test", 8453));
        assert!(foreign(Ok(edited.into_bytes()), "test", 8453));
    }

    #[test]
    fn jiyu_refuses_to_replace_its_file_for_another_port() {
        assert!(foreign(Ok(contents("test", 5353).into_bytes()), "test", 8453));
    }

    #[test]
    fn jiyu_refuses_to_replace_a_resolver_file_it_cannot_read() {
        let denied = Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        assert!(foreign(denied, "test", 8453));
        let directory = Err(std::io::Error::from(std::io::ErrorKind::IsADirectory));
        assert!(foreign(directory, "test", 8453));
        let mut not_text = contents("test", 8453).into_bytes();
        not_text.extend_from_slice(&[0xff, 0xfe, b'\n']);
        assert!(foreign(Ok(not_text), "test", 8453));
    }

    #[test]
    fn the_refusal_names_the_file_and_how_to_move_it_out_of_the_directory() {
        let refusal = ResolverError::Foreign {
            domain: "test".to_owned(),
        };
        assert_eq!(
            refusal.to_string(),
            "/etc/resolver/test is already there and is not the file jiyu writes, so jiyu will not \
             replace it; if *.test should go to jiyu's DNS, move it out of /etc/resolver \
             (`sudo mv /etc/resolver/test /etc/resolver.test.bak`) and run the command again"
        );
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
        let refused = may_write("../../etc/sudoers", 8453).expect_err("a path is not a domain");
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
            prop_assert!(names_jiyu(text.as_bytes(), &domain, port));
            prop_assert_eq!(names_jiyu(text.as_bytes(), &domain, other), other == port);
            prop_assert!(!foreign(Ok(text.into_bytes()), &domain, port));
        }

        #[test]
        fn any_line_added_to_the_file_jiyu_writes_makes_it_not_jiyus(
            domain in domain(),
            port in any::<u16>(),
            line in "\\PC{0,40}",
            at in any::<prop::sample::Index>(),
        ) {
            let ours = contents(&domain, port);
            let mut lines: Vec<&str> = ours.lines().collect();
            lines.insert(at.index(lines.len() + 1), &line);
            let edited = format!("{}\n", lines.join("\n"));
            prop_assert!(!names_jiyu(edited.as_bytes(), &domain, port));
            prop_assert!(foreign(Ok(edited.into_bytes()), &domain, port));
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
            let _ = names_jiyu(text.as_bytes(), "localhost", port);
        }
    }
}
