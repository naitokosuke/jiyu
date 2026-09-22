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

use std::path::{Path, PathBuf};
use std::time::Duration;

/// The size the log may reach before what it holds is moved aside.
///
/// The question this answers is what a person wants to find when they run
/// `jiyu logs` after something went wrong, not how much disk a megabyte
/// costs. Ordinary use writes on the order of 70 KB a day (202 KB over
/// three days on the machine in the report), so a megabyte is roughly two
/// weeks: a problem noticed days after it started is still answered by the
/// current file alone, which is the case that matters, while the file stays
/// small enough to open and search at once. One previous file is kept, so
/// the log costs at most twice this on disk.
///
/// This is not yet what the requirements ask for. They give a default of
/// 100 MB and seven days, oldest deleted first, and a setting to change it
/// (docs/requirements.md, 観測性) — written for a log that also carries
/// every proxied request, which this one does not yet. What is here bounds
/// the growth and nothing more: there is no retention by age and no
/// setting, and both are still owed.
const ROTATE_AT: u64 = 1024 * 1024;

/// How often the log's size is looked at.
///
/// Looking only at startup would miss the case the limit exists for: a
/// daemon that has been running since a login weeks ago is exactly the one
/// whose log has grown. Looking costs one `stat`, and at 70 KB a day five
/// minutes of overshoot is nothing; even a daemon writing as fast as it can
/// passes the limit by minutes rather than by days.
const CHECK_INTERVAL: Duration = Duration::from_mins(5);

/// Rotates the daemon's log whenever it has passed [`ROTATE_AT`], for as
/// long as the daemon runs.
pub async fn watch(path: PathBuf) {
    let mut tick = tokio::time::interval(CHECK_INTERVAL);
    loop {
        tick.tick().await;
        let path = path.clone();
        match tokio::task::spawn_blocking(move || rotate_if_large(&path, ROTATE_AT)).await {
            Ok(Ok(Some(bytes))) => tracing::info!(bytes, "rotated the daemon's log"),
            Ok(Ok(None)) => {}
            Ok(Err(err)) => tracing::warn!(%err, "rotating the daemon's log failed"),
            Err(err) => {
                tracing::error!(%err, "rotating the daemon's log panicked");
                return;
            }
        }
    }
}

/// Rotates `path` if it has grown past `limit`, and answers with how much
/// it held when it did.
fn rotate_if_large(path: &Path, limit: u64) -> std::io::Result<Option<u64>> {
    let size = match std::fs::metadata(path) {
        Ok(meta) => meta.len(),
        // There is no log when the daemon was started by hand: its output
        // is on a terminal, and there is nothing here to keep in hand.
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    if size < limit {
        return Ok(None);
    }
    rotate(path)?;
    Ok(Some(size))
}

/// Moves what the log holds into the one previous file and empties the log
/// in place.
///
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
    let previous = crate::logs::previous_path(path);
    let mut current = std::fs::OpenOptions::new().read(true).write(true).open(path)?;
    let mut kept = std::fs::File::create(&previous)?;
    std::io::copy(&mut current, &mut kept)?;
    std::io::copy(&mut current, &mut kept)?;
    // What the log held is on disk before the log itself is emptied, so a
    // power cut between the two loses neither copy.
    kept.sync_all()?;
    current.set_len(0)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    /// Stands in for launchd: a descriptor opened once, appending, and kept
    /// across the rotation.
    fn appending(path: &Path) -> std::fs::File {
        let mut open = std::fs::OpenOptions::new();
        open.create(true).append(true);
        open.open(path).unwrap()
    }

    /// How long the file beside the log is, or `None` when there is none.
    fn previous_len(path: &Path) -> Option<u64> {
        let meta = std::fs::metadata(crate::logs::previous_path(path));
        meta.ok().map(|it| it.len())
    }

    /// What the file beside the log holds.
    fn previous(path: &Path) -> String {
        std::fs::read_to_string(crate::logs::previous_path(path)).unwrap()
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
    fn there_is_nothing_to_rotate_without_a_log() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.log");

        assert_eq!(rotate_if_large(&path, 1024).unwrap(), None);
    }
}
