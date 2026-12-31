use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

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
    #[error("editing {0} as root failed ({1}); the error above says why")]
    AsRoot(PathBuf, std::process::ExitStatus),
    #[error("{0:?} is not a host name, so jiyu will not write it into the hosts file")]
    NotAName(String),
    #[error("{0} kept changing while jiyu was writing it, so jiyu left it as it was; run the command again")]
    KeptChanging(PathBuf),
    #[error(
        "{0} is a symbolic link, and jiyu will not replace the link with a file; edit the file it points to by hand"
    )]
    Link(PathBuf),
}

pub const PATH: &str = "/etc/hosts";

pub const MARK: &str = "# added by jiyu hosts add";

const ADDRESSES: [&str; 2] = ["127.0.0.1", "::1"];

const SUDO: &str = "/usr/bin/sudo";

const SH: &str = "/bin/sh";

const CHANGED: i32 = 3;

const LINK: i32 = 4;

const ATTEMPTS: usize = 5;

const REPLACE: &str = r#"set -eu
PATH=/usr/bin:/bin:/usr/sbin:/sbin
export PATH
hosts=$1
expected=$2
tmp=$(mktemp "$hosts.jiyu.XXXXXX")
trap 'rm -f "$tmp"' EXIT
trap 'exit 130' HUP INT TERM
if [ -e "$hosts" ]; then cp -p "$hosts" "$tmp"; else chmod 644 "$tmp"; fi
cat > "$tmp"
sync
if [ -L "$hosts" ]; then exit 4; fi
if [ -e "$hosts" ]; then
  cmp -s "$expected" "$hosts" || exit 3
elif [ -s "$expected" ]; then
  exit 3
fi
mv -f "$tmp" "$hosts"
"#;

#[derive(Debug, PartialEq, Eq)]
enum Replaced {
    Done,
    Changed,
}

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

    pub fn add(&self, names: &BTreeSet<String>) -> Result<(), HostsError> {
        if let Some(bad) = names.iter().find(|name| !crate::resolver::is_domain(name)) {
            return Err(HostsError::NotAName(bad.clone()));
        }
        self.update(|text| with_names(text, names))
    }

    pub fn remove(&self) -> Result<(), HostsError> {
        self.update(without_jiyus)
    }

    fn update(&self, edit: impl Fn(&[u8]) -> Option<Vec<u8>>) -> Result<(), HostsError> {
        if edit(&self.read()?).is_none() {
            return Ok(());
        }
        if std::fs::symlink_metadata(&self.path).is_ok_and(|meta| meta.file_type().is_symlink()) {
            return Err(HostsError::Link(self.path.clone()));
        }
        if self.as_root {
            Self::authenticate()?;
        }
        for _ in 0..ATTEMPTS {
            let text = self.read()?;
            let Some(edited) = edit(&text) else {
                return Ok(());
            };
            if self.replace(&text, &edited)? == Replaced::Done {
                return Ok(());
            }
        }
        Err(HostsError::KeptChanging(self.path.clone()))
    }

    fn read(&self) -> Result<Vec<u8>, HostsError> {
        match std::fs::read(&self.path) {
            Ok(text) => Ok(text),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(err) => Err(HostsError::Read(self.path.clone(), err)),
        }
    }

    fn authenticate() -> Result<(), HostsError> {
        let status = Command::new(SUDO)
            .arg("-v")
            .status()
            .map_err(|err| HostsError::Spawn(SUDO, err))?;
        if status.success() {
            Ok(())
        } else {
            Err(HostsError::Refused("-v", status))
        }
    }

    fn replace(&self, expected: &[u8], text: &[u8]) -> Result<Replaced, HostsError> {
        let write_error = |err| HostsError::Write(self.path.clone(), err);
        let mut original = tempfile::NamedTempFile::new().map_err(write_error)?;
        original
            .write_all(expected)
            .and_then(|()| original.flush())
            .map_err(write_error)?;
        let status = crate::feed(&mut self.replace_command(original.path()), text)
            .map_err(|err| HostsError::Spawn(SH, err))?;
        self.replaced(status)
    }

    fn replaced(&self, status: std::process::ExitStatus) -> Result<Replaced, HostsError> {
        match status.code() {
            Some(0) => Ok(Replaced::Done),
            Some(CHANGED) => Ok(Replaced::Changed),
            Some(LINK) => Err(HostsError::Link(self.path.clone())),
            _ if self.as_root => Err(HostsError::AsRoot(self.path.clone(), status)),
            _ => Err(HostsError::Write(
                self.path.clone(),
                std::io::Error::other(format!("{SH} exited with {status}")),
            )),
        }
    }

    fn replace_command(&self, expected: &Path) -> Command {
        let mut command = if self.as_root {
            let mut sudo = Command::new(SUDO);
            sudo.arg(SH);
            sudo
        } else {
            Command::new(SH)
        };
        command
            .arg("-c")
            .arg(REPLACE)
            .arg("jiyu-hosts")
            .arg(&self.path)
            .arg(expected);
        command
    }
}

pub fn lines(name: &str) -> String {
    let [v4, v6] = ADDRESSES;
    format!("{v4}\t{name}\t{MARK}\n{v6}\t{name}\t{MARK}\n")
}

fn with_names(text: &[u8], names: &BTreeSet<String>) -> Option<Vec<u8>> {
    let have = registered(text);
    let new: Vec<&String> = names.iter().filter(|name| !have.contains(*name)).collect();
    if new.is_empty() {
        return None;
    }
    let mut text = text.to_owned();
    if !text.is_empty() && !text.ends_with(b"\n") {
        text.push(b'\n');
    }
    for name in new {
        text.extend_from_slice(lines(name).as_bytes());
    }
    Some(text)
}

fn without_jiyus(text: &[u8]) -> Option<Vec<u8>> {
    if registered(text).is_empty() {
        return None;
    }
    Some(
        text.split_inclusive(|byte| *byte == b'\n')
            .filter(|line| !is_jiyus(line))
            .flatten()
            .copied()
            .collect(),
    )
}

fn is_jiyus(line: &[u8]) -> bool {
    line.trim_ascii_end().ends_with(MARK.as_bytes())
}

fn registered(text: &[u8]) -> BTreeSet<String> {
    text.split(|byte| *byte == b'\n')
        .filter(|line| is_jiyus(line))
        .flat_map(|line| {
            let line = String::from_utf8_lossy(line);
            let entry = line.split('#').next().unwrap_or_default();
            entry
                .split_whitespace()
                .skip(1)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn with_names(text: &str, names: &BTreeSet<String>) -> Option<String> {
        super::with_names(text.as_bytes(), names).map(|edited| String::from_utf8(edited).unwrap())
    }

    fn without_jiyus(text: &str) -> Option<String> {
        super::without_jiyus(text.as_bytes()).map(|edited| String::from_utf8(edited).unwrap())
    }

    const THEIRS: &str = "##\n# Host Database\n##\n127.0.0.1\tlocalhost\n255.255.255.255\tbroadcasthost\n::1             localhost\n";

    fn names(list: &[&str]) -> BTreeSet<String> {
        list.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn a_failed_edit_as_root_is_not_put_down_to_the_password() {
        use std::os::unix::process::ExitStatusExt as _;
        let failed = std::process::ExitStatus::from_raw(1 << 8);
        let hosts = HostsFile {
            as_root: true,
            ..HostsFile::at(PathBuf::from(PATH))
        };
        let said = hosts
            .replaced(failed)
            .expect_err("exit status 1 is a failure")
            .to_string();
        assert!(said.contains(PATH), "{said}");
        assert!(said.contains("exit status: 1"), "{said}");
        assert!(!said.contains("password"), "{said}");
        assert!(!said.contains("again"), "{said}");
        assert!(
            HostsError::Refused("-v", failed).to_string().contains("password"),
            "a failed `sudo -v` still asks for the password"
        );
    }

    #[test]
    fn a_failed_edit_names_root_only_when_it_ran_as_root() {
        use std::os::unix::process::ExitStatusExt as _;
        let failed = std::process::ExitStatus::from_raw(1 << 8);
        for as_root in [true, false] {
            let hosts = HostsFile {
                as_root,
                ..HostsFile::at(PathBuf::from("/tmp/hosts"))
            };
            let err = hosts.replaced(failed).err().unwrap();
            assert_eq!(matches!(err, HostsError::AsRoot(..)), as_root, "{err}");
            assert_eq!(matches!(err, HostsError::Write(..)), !as_root, "{err}");
        }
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

    fn entries(dir: &Path) -> Vec<String> {
        let mut entries: Vec<String> = std::fs::read_dir(dir)
            .expect("listing the directory")
            .map(|entry| {
                entry
                    .expect("an entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        entries.sort();
        entries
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
    fn adding_keeps_every_other_line_and_is_idempotent() {
        let wanted = names(&["main.shop.localhost"]);
        let added = with_names(THEIRS, &wanted).expect("a name to add");
        assert_eq!(added, format!("{THEIRS}{}", lines("main.shop.localhost")));
        assert_eq!(with_names(&added, &wanted), None);
        assert_eq!(with_names(THEIRS, &BTreeSet::new()), None);
    }

    #[test]
    fn a_name_the_user_wrote_without_the_mark_is_not_jiyus() {
        let theirs = "127.0.0.1 main.shop.localhost\n";
        let added = with_names(theirs, &names(&["main.shop.localhost"])).expect("jiyu's own line");
        assert!(added.starts_with(theirs), "{added}");
        assert_eq!(without_jiyus(theirs), None);
        assert_eq!(without_jiyus(&added).as_deref(), Some(theirs));
    }

    #[test]
    fn removing_takes_every_marked_line_and_only_those() {
        let mixed = format!(
            "{}127.0.0.1 a.localhost # added by jiyu hosts add, said the user\n{THEIRS}{}127.0.0.1\tb.localhost\t{MARK}  \n",
            lines("main.shop.localhost"),
            lines("main.shop.localhost"),
        );
        let kept = without_jiyus(&mixed).expect("lines to remove");
        assert_eq!(
            kept,
            format!("127.0.0.1 a.localhost # added by jiyu hosts add, said the user\n{THEIRS}")
        );
        assert_eq!(without_jiyus(&kept), None);
        assert_eq!(without_jiyus(THEIRS), None);
        assert_eq!(without_jiyus(""), None);
    }

    #[test]
    fn nothing_is_written_when_there_is_nothing_to_change() {
        let (_dir, hosts) = file(THEIRS);
        std::fs::remove_file(hosts.path()).expect("removing the file");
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
    fn replacing_swaps_the_whole_file_in_and_keeps_its_mode() {
        let (dir, hosts) = file(THEIRS);
        std::fs::set_permissions(hosts.path(), std::fs::Permissions::from_mode(0o640))
            .expect("setting the mode");

        let replaced = hosts.replace(THEIRS.as_bytes(), b"new\n").expect("replacing");
        assert_eq!(replaced, Replaced::Done);
        assert_eq!(text(&hosts), "new\n");
        let mode = std::fs::metadata(hosts.path())
            .expect("metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o640);
        assert_eq!(entries(dir.path()), ["hosts"]);
    }

    #[test]
    fn replacing_runs_the_systems_tools_whatever_the_callers_path_holds() {
        let (dir, hosts) = file(THEIRS);
        let planted = tempfile::tempdir().expect("a temporary directory");
        let ran = planted.path().join("ran");
        for tool in ["mktemp", "cp", "chmod", "cat", "sync", "cmp", "mv", "rm"] {
            let path = planted.path().join(tool);
            std::fs::write(
                &path,
                format!("#!/bin/sh\necho {tool} >> \"{}\"\n", ran.display()),
            )
            .expect("planting a tool");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                .expect("making it executable");
        }
        let mut expected = tempfile::NamedTempFile::new().expect("a temporary file");
        expected
            .write_all(THEIRS.as_bytes())
            .expect("writing what was read");
        let mut command = hosts.replace_command(expected.path());
        command.env("PATH", planted.path());

        let status = crate::feed(&mut command, b"new\n").expect("running the script");
        assert_eq!(hosts.replaced(status).expect("replacing"), Replaced::Done);
        assert_eq!(text(&hosts), "new\n");
        assert!(!ran.exists(), "{:?}", std::fs::read_to_string(&ran));
        assert_eq!(entries(dir.path()), ["hosts"]);
    }

    #[test]
    fn replacing_a_file_that_changed_since_it_was_read_leaves_it_alone() {
        let (dir, hosts) = file(THEIRS);
        let theirs_now = format!("{THEIRS}10.0.0.1\tvpn.corp\n");
        std::fs::write(hosts.path(), &theirs_now).expect("another tool writing");

        let replaced = hosts.replace(THEIRS.as_bytes(), b"new\n").expect("replacing");
        assert_eq!(replaced, Replaced::Changed);
        assert_eq!(text(&hosts), theirs_now);
        assert_eq!(entries(dir.path()), ["hosts"]);
    }

    #[test]
    fn a_hosts_file_that_is_a_link_is_refused_and_left_a_link() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let target = dir.path().join("real-hosts");
        std::fs::write(&target, THEIRS).expect("writing the target");
        let link = dir.path().join("hosts");
        std::os::unix::fs::symlink(&target, &link).expect("linking");
        let hosts = HostsFile::at(&link);

        let refused = hosts.add(&names(&["main.shop.localhost"])).unwrap_err();
        assert!(
            matches!(refused, HostsError::Link(ref path) if *path == link),
            "{refused}"
        );
        assert!(
            refused.to_string().contains(&link.display().to_string()),
            "{refused}"
        );
        assert!(matches!(
            hosts.replace(THEIRS.as_bytes(), b"new\n"),
            Err(HostsError::Link(_))
        ));
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), THEIRS);
        assert_eq!(entries(dir.path()), ["hosts", "real-hosts"]);
    }

    #[test]
    fn replacing_a_missing_file_creates_it_readable_by_everyone() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let hosts = HostsFile::at(dir.path().join("hosts"));
        assert_eq!(hosts.replace(b"", b"new\n").expect("replacing"), Replaced::Done);
        assert_eq!(text(&hosts), "new\n");
        let mode = std::fs::metadata(hosts.path())
            .expect("metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o644);

        let gone = HostsFile::at(dir.path().join("gone"));
        assert_eq!(
            gone.replace(b"old\n", b"new\n").expect("replacing"),
            Replaced::Changed
        );
        assert!(!gone.path().exists());
    }

    #[test]
    fn an_edit_made_between_reading_and_writing_survives() {
        let (_dir, hosts) = file(THEIRS);
        let vpn = "10.0.0.1\tvpn.corp\n";
        let calls = Cell::new(0);
        let wanted = names(&["main.shop.localhost"]);

        hosts
            .update(|text| {
                let edited = super::with_names(text, &wanted);
                calls.set(calls.get() + 1);
                if calls.get() == 2 {
                    let mut file = std::fs::OpenOptions::new()
                        .append(true)
                        .open(hosts.path())
                        .expect("opening the hosts file");
                    file.write_all(vpn.as_bytes()).expect("another tool writing");
                }
                edited
            })
            .expect("adding");

        let now = text(&hosts);
        assert!(now.starts_with(&format!("{THEIRS}{vpn}")), "{now}");
        assert!(now.ends_with(&lines("main.shop.localhost")), "{now}");
    }

    #[test]
    fn a_file_that_never_stops_changing_is_left_as_it_was() {
        let (_dir, hosts) = file(THEIRS);
        let writes = Cell::new(0);
        let refused = hosts
            .update(|text| {
                writes.set(writes.get() + 1);
                std::fs::write(hosts.path(), format!("{THEIRS}# {}\n", writes.get()))
                    .expect("another tool writing");
                Some([text, lines("main.shop.localhost").as_bytes()].concat())
            })
            .expect_err("the file kept changing");
        assert!(matches!(refused, HostsError::KeptChanging(_)), "{refused}");
        assert!(!text(&hosts).contains(MARK), "{}", text(&hosts));
    }

    #[test]
    fn a_file_that_is_not_utf8_is_edited_and_given_back_byte_for_byte() {
        let original: &[u8] = b"# caf\xe9\n127.0.0.1\tlocalhost\n# \xff\xfe no newline";
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = dir.path().join("hosts");
        std::fs::write(&path, original).expect("writing the hosts file");
        let hosts = HostsFile::at(&path);

        hosts.add(&names(&["main.shop.localhost"])).expect("adding");
        let added = std::fs::read(&path).expect("reading");
        assert!(added.starts_with(original));
        assert_eq!(
            hosts.registered().expect("reading"),
            names(&["main.shop.localhost"])
        );

        hosts.remove().expect("removing");
        let mut expected = original.to_vec();
        expected.push(b'\n');
        assert_eq!(std::fs::read(&path).expect("reading"), expected);
        assert!(hosts.registered().expect("reading").is_empty());
    }

    #[test]
    fn writes_the_system_file_as_root_in_one_step() {
        let command = HostsFile::system().replace_command(Path::new("/tmp/expected"));
        assert_eq!(command.get_program(), SUDO);
        let args = crate::args(&command);
        assert_eq!(args[..2], [SH, "-c"]);
        assert_eq!(args[2], REPLACE);
        assert_eq!(args[3..], ["jiyu-hosts", PATH, "/tmp/expected"]);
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
            let others: Vec<String> = others.into_iter().filter(|line| !is_jiyus(line.as_bytes())).collect();
            let mut text: String = others.iter().flat_map(|line| [line.as_str(), "\n"]).collect();
            for name in &names {
                text.push_str(&lines(name));
            }
            prop_assert_eq!(registered(text.as_bytes()), names);
        }

        #[test]
        fn adding_and_removing_keeps_every_other_line_in_order(
            text in "(\\PC|\n|\t| |# added by jiyu hosts add|127.0.0.1\tx\t){0,40}",
            names in prop::collection::btree_set(name(), 1..4),
        ) {
            fn content(line: &[u8]) -> &[u8] {
                line.strip_suffix(b"\n").unwrap_or(line)
            }
            let is_newline = |byte: &u8| *byte == b'\n';
            let text = text.as_bytes();
            let added = with_names(text, &names).unwrap_or_else(|| text.to_vec());
            prop_assert_eq!(registered(&added), registered(text).union(&names).cloned().collect());
            let removed = without_jiyus(&added).unwrap_or(added);
            let kept: Vec<&[u8]> = text.split_inclusive(is_newline).filter(|line| !is_jiyus(line)).map(content).collect();
            prop_assert_eq!(removed.split_inclusive(is_newline).map(content).collect::<Vec<_>>(), kept);
        }

        #[test]
        fn any_hosts_file_is_read_without_panicking(text in prop::collection::vec(any::<u8>(), 0..160)) {
            for name in registered(&text) {
                prop_assert!(!name.contains(char::is_whitespace));
                prop_assert!(!name.contains('#'));
            }
        }
    }
}
