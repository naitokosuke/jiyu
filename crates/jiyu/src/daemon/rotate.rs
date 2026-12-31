use std::fs::{File, Metadata, OpenOptions, Permissions};
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use jiyu_platform::private::FILE_MODE;

const CHECK_INTERVAL: Duration = Duration::from_mins(5);

pub async fn watch(path: PathBuf, config: crate::config::Watched) {
    let mut tick = tokio::time::interval(CHECK_INTERVAL);
    loop {
        tick.tick().await;
        let limit = config.borrow().logs.max_size.bytes();
        let log = path.clone();
        match crate::blocking::off_the_runtime(move || rotate_if_large(&log, limit)).await {
            Ok(Some(bytes)) => tracing::info!(bytes, "rotated the daemon's log"),
            Ok(None) => {}
            Err(err) => tracing::warn!(
                %err,
                file = %path.display(),
                previous = %crate::daemon::logfile::previous_path(&path).display(),
                "rotating the daemon's log failed, so it keeps growing; check that the disk has room and that both files are yours"
            ),
        }
    }
}

fn rotate_if_large(path: &Path, limit: u64) -> std::io::Result<Option<u64>> {
    let file = match File::open(path) {
        Ok(file) => file,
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

        assert_eq!(
            rotate_if_large(&path, 4).unwrap(),
            Some(4),
            "the limit itself is too much"
        );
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

        std::fs::write(&path, "").unwrap();
        assert!(rotate_if_large(&path.join("inside-a-file"), 1024).is_err());
    }
}
