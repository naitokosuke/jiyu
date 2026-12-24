//! Keeping the daemon's own log from growing without bound.
//!
//! launchd points both `StandardOutPath` and `StandardErrorPath` at
//! `~/.local/state/jiyu/daemon.log` (`jiyu_platform::service`), opens that
//! file once at login, and appends to it for as long as the daemon lives.
//! Nothing in launchd ever shortens it, and nothing else does either:
//! `jiyu logs` only reads it and `jiyu uninstall` only removes the whole
//! state directory. So the file is the daemon's own to keep in hand.
//!
//! The shape of the rotation is copy-then-truncate, not rename. launchd
//! holds an appending descriptor to the inode rather than to the name, so
//! renaming the file takes the descriptor with it: the daemon would go on
//! writing into `daemon.log.1` and the fresh `daemon.log` would stay empty
//! until the next login. Emptying the file in place is the one change that
//! descriptor follows, because an appending write then lands at offset
//! zero of the same path.

use std::fs::{File, Metadata, OpenOptions, Permissions};
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use jiyu_platform::private::FILE_MODE;

/// Looking only at startup would miss the case the limit exists for: a
/// daemon that has been running since a login weeks ago is exactly the one
/// whose log has grown. Looking costs one `stat`, and at 70 KB a day five
/// minutes of overshoot is nothing; even a daemon writing as fast as it can
/// passes the limit by minutes rather than by days.
const CHECK_INTERVAL: Duration = Duration::from_mins(5);

pub async fn watch(path: PathBuf, config: crate::config::Watched) {
    let mut tick = tokio::time::interval(CHECK_INTERVAL);
    loop {
        tick.tick().await;
        // Read at every check rather than once at the start, as the rest of
        // the daemon follows the settings file, so that a limit the user
        // lowers takes effect without a restart.
        let limit = config.borrow().logs.max_size.bytes();
        let log = path.clone();
        match tokio::task::spawn_blocking(move || rotate_if_large(&log, limit)).await {
            Ok(Ok(Some(bytes))) => tracing::info!(bytes, "rotated the daemon's log"),
            Ok(Ok(None)) => {}
            Ok(Err(err)) => tracing::warn!(
                %err,
                file = %path.display(),
                previous = %crate::daemon::logfile::previous_path(&path).display(),
                "rotating the daemon's log failed, so it keeps growing; check that the disk has room and that both files are yours"
            ),
            Err(err) => {
                tracing::error!(%err, "rotating the daemon's log panicked");
                return;
            }
        }
    }
}

fn rotate_if_large(path: &Path, limit: u64) -> std::io::Result<Option<u64>> {
    let file = match File::open(path) {
        Ok(file) => file,
        // There is no log when the daemon was started by hand: its output
        // is on a terminal, and there is nothing here to keep in hand.
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    let meta = file.metadata()?;
    keep_private(&file, &meta)?;
    let size = meta.len();
    if size < limit {
        return Ok(None);
    }
    rotate(path)?;
    Ok(Some(size))
}

/// The daemon keeps writing while this runs, and the truncate at the end
/// drops whatever arrived after the copy read it. `current` keeps its read
/// position between the two copies, so the second one carries over the
/// lines written while the first was running, which is the part that takes
/// real time. What is left is the window between that second read and the
/// truncate: no file I/O, so a line is lost only if the daemon writes one
/// in those microseconds. Closing that window entirely would need a lock
/// over the file that launchd does not take, so the loss is bounded here
/// rather than removed.
fn rotate(path: &Path) -> std::io::Result<()> {
    let previous = crate::daemon::logfile::previous_path(path);
    let mut current = OpenOptions::new().read(true).write(true).open(path)?;
    let mut kept = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(FILE_MODE)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&previous)?;
    keep_private(&kept, &kept.metadata()?)?;
    std::io::copy(&mut current, &mut kept)?;
    std::io::copy(&mut current, &mut kept)?;
    // What the log held is on disk before the log itself is emptied, so a
    // power cut between the two loses neither copy.
    kept.sync_all()?;
    current.set_len(0)?;
    Ok(())
}

fn keep_private(file: &File, meta: &Metadata) -> std::io::Result<()> {
    if meta.permissions().mode() & 0o777 == FILE_MODE {
        return Ok(());
    }
    file.set_permissions(Permissions::from_mode(FILE_MODE))
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn appending(path: &Path) -> std::fs::File {
        let mut open = std::fs::OpenOptions::new();
        open.create(true).append(true);
        open.open(path).unwrap()
    }

    fn previous_len(path: &Path) -> Option<u64> {
        let meta = std::fs::metadata(crate::daemon::logfile::previous_path(path));
        meta.ok().map(|it| it.len())
    }

    fn previous(path: &Path) -> String {
        std::fs::read_to_string(crate::daemon::logfile::previous_path(path)).unwrap()
    }

    #[test]
    fn an_open_appending_descriptor_keeps_writing_to_the_same_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.log");
        let mut launchd = appending(&path);
        launchd.write_all(b"before\n").unwrap();

        rotate(&path).unwrap();
        launchd.write_all(b"after\n").unwrap();

        // This is the property launchd depends on and the one a rename
        // would break: the descriptor is bound to the inode, so the log has
        // to stay the same inode under the same name.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "after\n");
        assert_eq!(previous(&path), "before\n");
    }

    #[test]
    fn a_log_under_the_limit_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.log");
        std::fs::write(&path, "one\n").unwrap();

        assert_eq!(rotate_if_large(&path, 1024).unwrap(), None);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\n");
        assert_eq!(previous_len(&path), None);
    }

    #[test]
    fn a_log_past_the_limit_is_emptied_into_the_previous_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.log");
        std::fs::write(&path, "x".repeat(2048)).unwrap();

        assert_eq!(rotate_if_large(&path, 1024).unwrap(), Some(2048));
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 0);
        assert_eq!(previous_len(&path), Some(2048));
    }

    #[test]
    fn only_one_previous_log_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.log");
        let mut launchd = appending(&path);

        launchd.write_all(b"older\n").unwrap();
        rotate(&path).unwrap();
        launchd.write_all(b"newer\n").unwrap();
        rotate(&path).unwrap();

        // The second rotation replaces the previous file rather than
        // adding a third: what jiyu keeps is the log and the one before it.
        assert_eq!(previous(&path), "newer\n");
        assert!(!dir.path().join("daemon.log.2").exists());
    }

    #[test]
    fn the_limit_comes_from_the_settings() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("config.toml"), "[logs]\nmax_size = \"2 KB\"\n").unwrap();
        let limit = crate::config::load(dir.path()).unwrap().logs.max_size.bytes();

        let path = dir.path().join("daemon.log");
        std::fs::write(&path, "x".repeat(1536)).unwrap();
        assert_eq!(rotate_if_large(&path, limit).unwrap(), None);

        std::fs::write(&path, "x".repeat(4096)).unwrap();
        assert_eq!(rotate_if_large(&path, limit).unwrap(), Some(4096));
        assert_eq!(previous_len(&path), Some(4096));
    }

    fn mode(path: &Path) -> u32 {
        std::fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn a_log_other_users_could_read_is_made_the_owners_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.log");
        std::fs::write(&path, "one\n").unwrap();
        std::fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();

        assert_eq!(rotate_if_large(&path, 1024).unwrap(), None);
        assert_eq!(mode(&path), 0o600);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\n");
    }

    #[test]
    fn the_previous_log_is_the_owners_alone_even_when_it_was_not() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.log");
        let previous_path = crate::daemon::logfile::previous_path(&path);

        std::fs::write(&path, "first\n").unwrap();
        rotate(&path).unwrap();
        assert_eq!(mode(&previous_path), 0o600);

        std::fs::set_permissions(&previous_path, Permissions::from_mode(0o644)).unwrap();
        std::fs::write(&path, "second\n").unwrap();
        rotate(&path).unwrap();
        assert_eq!(mode(&previous_path), 0o600);
        assert_eq!(previous(&path), "second\n");
    }

    #[test]
    fn a_previous_log_that_is_a_link_is_not_written_through() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.log");
        let elsewhere = dir.path().join("elsewhere");
        std::fs::write(&elsewhere, "theirs\n").unwrap();
        std::os::unix::fs::symlink(&elsewhere, crate::daemon::logfile::previous_path(&path)).unwrap();
        std::fs::write(&path, "x".repeat(2048)).unwrap();

        assert!(rotate_if_large(&path, 1024).is_err());
        assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "theirs\n");
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 2048);
    }

    #[test]
    fn there_is_nothing_to_rotate_without_a_log() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.log");

        assert_eq!(rotate_if_large(&path, 1024).unwrap(), None);
    }
}
