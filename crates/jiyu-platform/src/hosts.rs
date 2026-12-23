//! jiyu's lines in the hosts file: the last way to make its names resolve,
//! on a machine where neither the OS nor the resolver file does (ADR 0003).
//!
//! Each line carries its own mark, so taking jiyu's lines out never needs
//! to trust a block the user may have edited, and every other line of the
//! file is left as it was.
//!
//! Writing goes through `sudo`, like the resolver file, and only from a
//! command the user just ran (requirements: 権限境界). Reading needs
//! nothing.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::TEE;

#[derive(Debug, thiserror::Error)]
pub enum HostsError {
    #[error("reading {0}: {1}")]
    Read(PathBuf, #[source] std::io::Error),
    #[error("writing {0}: {1}")]
    Write(PathBuf, #[source] std::io::Error),
    #[error("running `{0}` failed: {1}")]
    Spawn(&'static str, #[source] std::io::Error),
    #[error(
        "`sudo {0}` did not succeed ({1}); sudo needs your password here, so run the command again to retry"
    )]
    Refused(&'static str, std::process::ExitStatus),
    #[error("{0:?} is not a host name, so jiyu will not write it into the hosts file")]
    NotAName(String),
}

pub const PATH: &str = "/etc/hosts";

pub const MARK: &str = "# added by jiyu hosts add";

/// Both loopbacks, because the proxy listens on both and which one a
/// client asks for first depends on how it asks (ADR 0003).
const ADDRESSES: [&str; 2] = ["127.0.0.1", "::1"];

pub struct HostsFile {
    path: PathBuf,
    as_root: bool,
}

impl HostsFile {
    pub fn system() -> Self {
        Self {
            path: PathBuf::from(PATH),
            as_root: true,
        }
    }

    /// A hosts file the current user may write without `sudo`.
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            as_root: false,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn registered(&self) -> Result<BTreeSet<String>, HostsError> {
        Ok(registered(&self.read()?))
    }

    /// Adds the names that are not there yet. Nothing is written, and no
    /// password asked for, when every name already is.
    pub fn add(&self, names: &BTreeSet<String>) -> Result<(), HostsError> {
        if let Some(bad) = names.iter().find(|name| !crate::resolver::is_domain(name)) {
            return Err(HostsError::NotAName(bad.clone()));
        }
        let text = self.read()?;
        let have = registered(&text);
        let new: Vec<&String> = names.iter().filter(|name| !have.contains(*name)).collect();
        if new.is_empty() {
            return Ok(());
        }
        let mut text = text;
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        for name in new {
            text.push_str(&lines(name));
        }
        self.write(&text)
    }

    /// Takes out every line jiyu added, and only those.
    pub fn remove(&self) -> Result<(), HostsError> {
        let text = self.read()?;
        if registered(&text).is_empty() {
            return Ok(());
        }
        let kept: String = text
            .split_inclusive('\n')
            .filter(|line| !is_jiyus(line))
            .collect();
        self.write(&kept)
    }

    fn read(&self) -> Result<String, HostsError> {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => Ok(text),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            Err(err) => Err(HostsError::Read(self.path.clone(), err)),
        }
    }

    /// `tee` rather than a redirection, so that no shell sees the names:
    /// the contents go over its standard input, and the one argument is the
    /// path.
    fn write(&self, text: &str) -> Result<(), HostsError> {
        if !self.as_root {
            return std::fs::write(&self.path, text).map_err(|err| HostsError::Write(self.path.clone(), err));
        }
        let status = crate::feed(&mut write_command(&self.path), text.as_bytes())
            .map_err(|err| HostsError::Spawn(TEE, err))?;
        if status.success() {
            Ok(())
        } else {
            Err(HostsError::Refused(TEE, status))
        }
    }
}

/// The lines one name is written as, for showing before asking as well as
/// for writing.
pub fn lines(name: &str) -> String {
    let [v4, v6] = ADDRESSES;
    format!("{v4}\t{name}\t{MARK}\n{v6}\t{name}\t{MARK}\n")
}

fn is_jiyus(line: &str) -> bool {
    line.trim_end().ends_with(MARK)
}

fn registered(text: &str) -> BTreeSet<String> {
    text.lines()
        .filter(|line| is_jiyus(line))
        .flat_map(|line| {
            let entry = line.split('#').next().unwrap_or_default();
            entry
                .split_whitespace()
                .skip(1)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .collect()
}

fn write_command(path: &Path) -> Command {
    crate::sudo_tee(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    const THEIRS: &str = "##\n# Host Database\n##\n127.0.0.1\tlocalhost\n255.255.255.255\tbroadcasthost\n::1             localhost\n";

    fn names(list: &[&str]) -> BTreeSet<String> {
        list.iter().map(|name| (*name).to_owned()).collect()
    }

    fn file(text: &str) -> (tempfile::TempDir, HostsFile) {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join("hosts");
        std::fs::write(&path, text).expect("writing the hosts file");
        (dir, HostsFile::at(path))
    }

    fn text(hosts: &HostsFile) -> String {
        std::fs::read_to_string(hosts.path()).expect("reading the hosts file")
    }

    #[test]
    fn adding_and_removing_leaves_the_rest_of_the_file_as_it_was() {
        let (_dir, hosts) = file(THEIRS);

        hosts
            .add(&names(&["main.shop.localhost", "web.main.shop.localhost"]))
            .expect("adding");
        let added = text(&hosts);
        assert!(added.starts_with(THEIRS), "{added}");
        assert!(added.contains("127.0.0.1\tmain.shop.localhost\t"), "{added}");
        assert!(added.contains("::1\tweb.main.shop.localhost\t"), "{added}");
        assert_eq!(
            hosts.registered().expect("reading"),
            names(&["main.shop.localhost", "web.main.shop.localhost"])
        );

        hosts
            .add(&names(&["main.shop.localhost", "fix.shop.localhost"]))
            .expect("adding again");
        let again = text(&hosts);
        assert_eq!(again.matches("\tmain.shop.localhost\t").count(), 2, "{again}");
        assert!(again.contains("\tfix.shop.localhost\t"), "{again}");

        hosts.remove().expect("removing");
        assert_eq!(text(&hosts), THEIRS);
        assert!(hosts.registered().expect("reading").is_empty());
    }

    #[test]
    fn nothing_is_written_when_there_is_nothing_to_change() {
        let (_dir, hosts) = file(THEIRS);
        std::fs::remove_file(hosts.path()).expect("removing the file");
        // A write would create the file again; neither of these writes.
        hosts.remove().expect("removing nothing");
        hosts.add(&BTreeSet::new()).expect("adding nothing");
        assert!(!hosts.path().exists());
    }

    #[test]
    fn a_file_that_cannot_be_read_is_an_error_not_an_empty_file() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let hosts = HostsFile::at(dir.path());
        assert!(matches!(hosts.registered(), Err(HostsError::Read(..))));
    }

    #[test]
    fn a_name_that_could_carry_a_line_of_its_own_is_refused() {
        let (_dir, hosts) = file(THEIRS);
        for bad in [
            "evil.localhost\n1.2.3.4 bank.example",
            "a b.localhost",
            "x.localhost#",
            "",
        ] {
            let refused = hosts.add(&names(&[bad])).expect_err("not a host name");
            assert!(matches!(refused, HostsError::NotAName(_)), "{refused}");
        }
        assert_eq!(text(&hosts), THEIRS);
    }

    #[test]
    fn a_hosts_file_that_cannot_be_read_is_named_and_nothing_is_written() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let hosts = HostsFile::at(dir.path());

        let err = hosts.registered().unwrap_err();
        assert!(
            matches!(&err, HostsError::Read(path, _) if path == dir.path()),
            "{err}"
        );
        assert!(matches!(
            hosts.add(&names(&["main.shop.localhost"])),
            Err(HostsError::Read(..))
        ));
        assert!(matches!(hosts.remove(), Err(HostsError::Read(..))));
    }

    #[test]
    fn a_missing_hosts_file_holds_no_names() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let hosts = HostsFile::at(dir.path().join("hosts"));
        assert!(hosts.registered().unwrap().is_empty());
    }

    #[test]
    fn a_file_without_a_last_newline_gets_one_before_jiyus_lines() {
        let (_dir, hosts) = file("127.0.0.1 localhost");
        hosts.add(&names(&["main.shop.localhost"])).expect("adding");
        assert!(
            text(&hosts).starts_with("127.0.0.1 localhost\n127.0.0.1\tmain.shop.localhost"),
            "{}",
            text(&hosts)
        );
    }

    #[test]
    fn writes_the_system_file_as_root() {
        let command = write_command(Path::new(PATH));
        assert_eq!(command.get_program(), "/usr/bin/sudo");
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(args, ["/usr/bin/tee", "/etc/hosts"]);
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::*;

    fn name() -> impl Strategy<Value = String> {
        "[a-z0-9-]{1,12}(\\.[a-z0-9-]{1,12}){0,3}"
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

        #[test]
        fn the_names_jiyu_wrote_are_read_back_whatever_else_the_file_holds(
            names in prop::collection::btree_set(name(), 0..4),
            others in prop::collection::vec("[ -~\t]{0,40}", 0..4),
        ) {
            let others: Vec<String> = others.into_iter().filter(|line| !is_jiyus(line)).collect();
            let mut text: String = others.iter().flat_map(|line| [line.as_str(), "\n"]).collect();
            for name in &names {
                text.push_str(&lines(name));
            }
            prop_assert_eq!(registered(&text), names);
        }

        #[test]
        fn any_hosts_file_is_read_without_panicking(text in "(\\PC|\\n|\\t){0,120}") {
            for name in registered(&text) {
                prop_assert!(!name.contains(char::is_whitespace));
                prop_assert!(!name.contains('#'));
            }
        }
    }
}
