use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub const LIMIT: u64 = 64 * 1024;

const NAMES: [&str; 2] = ["jiyu.toml", "jiyu.json"];

#[derive(Debug)]
pub enum Reason {
    Symlink,
    NotRegular,
    TooLarge,
    Io(io::Error),
}

impl std::fmt::Display for Reason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Symlink => {
                f.write_str("it is a symbolic link, and jiyu reads a project config only from a regular file")
            }
            Self::NotRegular => f.write_str("it is not a regular file"),
            Self::TooLarge => write!(
                f,
                "it is larger than {} KiB, the most jiyu reads of a project config",
                LIMIT / 1024
            ),
            Self::Io(err) => write!(f, "{err}"),
        }
    }
}

impl From<io::Error> for Reason {
    fn from(err: io::Error) -> Self {
        if err.raw_os_error() == Some(libc::ELOOP) {
            Self::Symlink
        } else {
            Self::Io(err)
        }
    }
}

#[derive(Debug)]
pub struct Refused {
    pub path: PathBuf,
    pub reason: Reason,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "jiyu does not read {}: {}", self.path.display(), self.reason)
    }
}

impl std::error::Error for Refused {}

#[derive(Debug)]
pub struct NotWritten {
    pub path: PathBuf,
    pub reason: Reason,
}

impl std::fmt::Display for NotWritten {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "jiyu did not write {}: {}", self.path.display(), self.reason)
    }
}

impl std::error::Error for NotWritten {}

pub fn path(root: &Path) -> Option<PathBuf> {
    NAMES
        .iter()
        .map(|name| root.join(name))
        .find(|path| path.symlink_metadata().is_ok())
}

pub fn read(root: &Path) -> Result<Option<(PathBuf, Vec<u8>)>, Refused> {
    let Some(path) = path(root) else {
        return Ok(None);
    };
    match read_file(&path) {
        Ok(bytes) => Ok(Some((path, bytes))),
        Err(reason) => Err(Refused { path, reason }),
    }
}

pub fn load(root: &Path) -> Option<(PathBuf, Vec<u8>)> {
    read(root)
        .inspect_err(|refused| {
            tracing::warn!(
                file = %refused.path.display(),
                reason = %refused.reason,
                "the project config is not read"
            );
        })
        .ok()
        .flatten()
}

fn read_file(path: &Path) -> Result<Vec<u8>, Reason> {
    let file = open(path, OpenOptions::new().read(true))?;
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(Reason::TooLarge);
    }
    Ok(bytes)
}

pub fn write(path: &Path, bytes: &[u8]) -> Result<(), NotWritten> {
    if bytes.len() as u64 > LIMIT {
        return Err(NotWritten {
            path: path.to_owned(),
            reason: Reason::TooLarge,
        });
    }
    replace(path, bytes).map_err(|reason| NotWritten {
        path: path.to_owned(),
        reason,
    })
}

fn replace(path: &Path, bytes: &[u8]) -> Result<(), Reason> {
    let kept = match open(path, OpenOptions::new().read(true)) {
        Ok(file) => Some(file.metadata()?.permissions().mode() & 0o7777),
        Err(Reason::Io(err)) if err.kind() == io::ErrorKind::NotFound => None,
        Err(reason) => return Err(reason),
    };
    let dir = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    let name = path.file_name().ok_or(Reason::NotRegular)?;
    let mut temporary_name = std::ffi::OsString::from(".");
    temporary_name.push(name);
    temporary_name.push(format!(".jiyu-{}", std::process::id()));
    let temporary = dir.join(temporary_name);
    match std::fs::remove_file(&temporary) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err.into()),
        _ => {}
    }
    let written = fill(&temporary, kept, bytes).and_then(|()| std::fs::rename(&temporary, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written?;
    File::open(dir)?.sync_all()?;
    Ok(())
}

fn fill(temporary: &Path, mode: Option<u32>, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(temporary)?;
    if let Some(mode) = mode {
        file.set_permissions(std::fs::Permissions::from_mode(mode))?;
    }
    file.write_all(bytes)?;
    file.sync_all()
}

fn open(path: &Path, options: &mut OpenOptions) -> Result<File, Reason> {
    let file = options
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(Reason::NotRegular);
    }
    if meta.len() > LIMIT {
        return Err(Reason::TooLarge);
    }
    Ok(file)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn a_file_at_the_limit_is_read_to_its_last_byte() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jiyu.toml");
        let mut whole = vec![b'#'; usize::try_from(LIMIT).unwrap()];
        *whole.last_mut().unwrap() = b'\n';
        std::fs::write(&path, &whole).unwrap();
        assert!(read_file(&path).unwrap() == whole);
    }

    #[test]
    fn a_temporary_file_that_cannot_be_taken_away_leaves_the_file_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jiyu.toml");
        std::fs::write(&path, "kept").unwrap();
        std::fs::create_dir(dir.path().join(format!(".jiyu.toml.jiyu-{}", std::process::id()))).unwrap();

        let Err(Reason::Io(err)) = replace(&path, b"new") else {
            panic!("a directory is in the way");
        };
        assert_ne!(err.kind(), io::ErrorKind::AlreadyExists, "{err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "kept");
    }

    pub(crate) fn outside_secret() -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(
            home.path().join("credentials"),
            "aws_secret_access_key = hunter2\n",
        )
        .unwrap();
        home
    }

    pub(crate) fn link_to(root: &Path, name: &str, target: &Path) {
        std::os::unix::fs::symlink(target, root.join(name)).unwrap();
    }

    pub(crate) fn fifo(path: &Path) {
        let status = std::process::Command::new("mkfifo").arg(path).status().unwrap();
        assert!(status.success());
    }

    pub(crate) fn oversized(path: &Path) {
        std::fs::write(path, "#".repeat(usize::try_from(LIMIT).unwrap() + 1)).unwrap();
    }

    #[test]
    fn a_regular_file_is_read() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("jiyu.toml"), "[services]\n").unwrap();
        let (path, bytes) = read(root.path()).unwrap().unwrap();
        assert_eq!(path, root.path().join("jiyu.toml"));
        assert_eq!(bytes, b"[services]\n");
        assert!(read(tempfile::tempdir().unwrap().path()).unwrap().is_none());
    }

    #[test]
    fn a_symlink_out_of_the_worktree_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let home = outside_secret();
        link_to(root.path(), "jiyu.toml", &home.path().join("credentials"));
        let refused = read(root.path()).unwrap_err();
        assert!(matches!(refused.reason, Reason::Symlink), "{refused}");
        assert!(!refused.to_string().contains("hunter2"));
    }

    #[test]
    fn a_dangling_symlink_is_refused_rather_than_skipped() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("jiyu.json"), "{}").unwrap();
        link_to(root.path(), "jiyu.toml", Path::new("/nonexistent/jiyu"));
        assert!(matches!(read(root.path()).unwrap_err().reason, Reason::Symlink));
    }

    #[test]
    fn a_fifo_is_refused_without_blocking() {
        let root = tempfile::tempdir().unwrap();
        fifo(&root.path().join("jiyu.toml"));
        assert!(matches!(
            read(root.path()).unwrap_err().reason,
            Reason::NotRegular
        ));
    }

    #[test]
    fn a_directory_is_refused() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("jiyu.toml")).unwrap();
        assert!(matches!(
            read(root.path()).unwrap_err().reason,
            Reason::NotRegular
        ));
    }

    #[test]
    fn a_file_above_the_limit_is_refused() {
        let root = tempfile::tempdir().unwrap();
        oversized(&root.path().join("jiyu.toml"));
        assert!(matches!(read(root.path()).unwrap_err().reason, Reason::TooLarge));
        std::fs::write(
            root.path().join("jiyu.toml"),
            "#".repeat(usize::try_from(LIMIT).unwrap()),
        )
        .unwrap();
        assert!(read(root.path()).is_ok(), "the limit itself is allowed");
    }

    #[test]
    fn writing_more_than_the_limit_is_refused_and_keeps_the_file() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("jiyu.toml");
        std::fs::write(&path, "[services]\n").unwrap();
        let too_much = "#".repeat(usize::try_from(LIMIT).unwrap() + 1);
        let refused = write(&path, too_much.as_bytes()).unwrap_err();
        assert!(matches!(refused.reason, Reason::TooLarge));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[services]\n");

        let at_the_limit = "#".repeat(usize::try_from(LIMIT).unwrap());
        write(&path, at_the_limit.as_bytes()).unwrap();
        assert!(read(root.path()).is_ok(), "what is written can be read back");
    }

    #[test]
    fn writing_never_follows_a_symlink() {
        let root = tempfile::tempdir().unwrap();
        let home = outside_secret();
        let target = home.path().join("credentials");
        link_to(root.path(), "jiyu.toml", &target);
        let refused = write(&root.path().join("jiyu.toml"), b"[rewrite]\n").unwrap_err();
        assert!(matches!(refused.reason, Reason::Symlink));
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "aws_secret_access_key = hunter2\n"
        );
    }

    #[test]
    fn writing_replaces_a_regular_file() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("jiyu.toml");
        std::fs::write(&path, "a much longer old content\n").unwrap();
        write(&path, b"new\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new\n");
    }

    #[test]
    fn a_failed_write_says_it_did_not_write() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("jiyu.toml");
        std::fs::create_dir(&path).unwrap();
        let said = write(&path, b"new\n").unwrap_err().to_string();
        assert!(
            said.starts_with(&format!("jiyu did not write {}: ", path.display())),
            "{said}"
        );
        assert!(!said.contains("does not read"), "{said}");
    }

    #[test]
    fn writing_replaces_the_file_rather_than_rewriting_it_in_place() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("jiyu.toml");
        let old = root.path().join("old");
        std::fs::write(&path, "[services]\n").unwrap();
        std::fs::hard_link(&path, &old).unwrap();
        write(&path, b"[rewrite]\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[rewrite]\n");
        assert_eq!(std::fs::read_to_string(&old).unwrap(), "[services]\n");
        let mut left: Vec<_> = std::fs::read_dir(root.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        left.sort();
        assert_eq!(left, ["jiyu.toml", "old"]);
    }

    #[test]
    fn writing_keeps_the_permissions_of_the_file_it_replaces() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("jiyu.toml");
        std::fs::write(&path, "[services]\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        write(&path, b"[rewrite]\n").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn writing_makes_a_file_where_there_was_none() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("jiyu.toml");
        write(&path, b"[rewrite]\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[rewrite]\n");
        assert!(std::fs::metadata(&path).unwrap().is_file());
    }

    #[test]
    fn writing_over_something_that_is_not_a_file_changes_nothing() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("jiyu.toml");
        std::fs::create_dir(&path).unwrap();
        let refused = write(&path, b"[rewrite]\n").unwrap_err();
        assert!(matches!(refused.reason, Reason::NotRegular), "{refused}");
        assert!(path.is_dir());
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
    }
}
