//! Replacing the daemon when the binary behind it changes (ADR 0019).
//!
//! The daemon runs the copy of jiyu inside `jiyu.app`, not the one on
//! `PATH`, because only a process in a bundle may post notifications. So
//! `brew upgrade` reaches nothing by itself, and the only party who can
//! notice is jiyu: it watches the binary it was built from and hands
//! itself over to the new version (requirements: 常駐と管理).

use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use jiyu_platform::bundle;
use tokio::sync::Notify;

const EVERY: Duration = Duration::from_secs(5);

#[derive(Clone, Default)]
pub struct Handover {
    wanted: Arc<AtomicBool>,
    asked: Arc<Notify>,
}

impl Handover {
    pub(super) fn ask(&self) {
        self.wanted.store(true, Ordering::Release);
        // `notify_one` leaves a permit behind when nobody is waiting yet,
        // so a handover decided in the moment before the control API
        // started listening is acted on rather than missed.
        self.asked.notify_one();
    }

    pub async fn asked(&self) {
        self.asked.notified().await;
    }

    pub fn wanted(&self) -> bool {
        self.wanted.load(Ordering::Acquire)
    }
}

pub async fn watch(bundle: PathBuf, version: String, handover: Handover) {
    let Some(source) = source_to_watch(&bundle) else {
        return;
    };
    tracing::debug!(binary = %source.display(), "watching the binary behind this daemon");
    let mut watcher = Watcher {
        source,
        bundle,
        version,
        seen: None,
        settling: None,
    };
    loop {
        tokio::time::sleep(EVERY).await;
        // Hashing reads the whole binary and building the bundle runs
        // `codesign`, so a round that finds something belongs off the
        // runtime's worker threads.
        let (returned, round) = match tokio::task::spawn_blocking(move || {
            let round = watcher.round();
            (watcher, round)
        })
        .await
        {
            Ok(done) => done,
            Err(err) => {
                tracing::error!(%err, "watching the binary behind this daemon panicked");
                return;
            }
        };
        watcher = returned;
        match round {
            Ok(true) => {
                tracing::info!(
                    binary = %watcher.source.display(),
                    "the binary behind this daemon changed; jiyu.app was built again and this daemon is handing over to it"
                );
                handover.ask();
                return;
            }
            Ok(false) => {}
            // Expected while an upgrade is halfway through replacing the
            // binary, and for a binary moved away for good. Neither is the
            // daemon's to fix, and both leave `seen` untouched, so the next
            // round looks again.
            Err(err) => tracing::debug!(%err, "the binary behind this daemon could not be read"),
        }
    }
}

fn source_to_watch(bundle: &Path) -> Option<PathBuf> {
    match bundle::source(bundle) {
        Ok(Some(source)) => Some(source.path),
        Ok(None) => {
            tracing::debug!("jiyu.app does not say which binary it was built from");
            None
        }
        Err(err) => {
            tracing::warn!(
                %err,
                file = %bundle.join("Contents/Info.plist").display(),
                "reading jiyu.app's Info.plist failed, so this daemon does not follow upgrades of its binary; `jiyu init` builds jiyu.app again"
            );
            None
        }
    }
}

struct Watcher {
    source: PathBuf,
    bundle: PathBuf,
    version: String,
    seen: Option<Fingerprint>,
    settling: Option<Fingerprint>,
}

impl Watcher {
    fn round(&mut self) -> io::Result<bool> {
        let now = Fingerprint::of(&self.source)?;
        if self.seen == Some(now) {
            self.settling = None;
            return Ok(false);
        }
        if self.seen.is_some() && self.settling != Some(now) {
            self.settling = Some(now);
            return Ok(false);
        }
        self.settling = None;
        let stale = !bundle::is_built_from(&self.bundle, &self.source)?;
        if stale {
            // The bundle has to hold the new binary before the daemon
            // goes; otherwise launchd starts the old copy again and the
            // upgrade is exactly where it was.
            bundle::install_if_stale(&self.source, &self.bundle, &self.version)?;
            if Fingerprint::of(&self.source)? != now {
                return Ok(false);
            }
        }
        self.seen = Some(now);
        Ok(stale)
    }
}

/// Inode and device because `brew upgrade` moves the symbolic link rather
/// than rewriting the binary; change time because `cp -p` and `ditto`
/// write new contents under the old modification time, and the kernel
/// will not let the change time be preserved with them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Fingerprint {
    length: u64,
    modified: (i64, i64),
    changed: (i64, i64),
    inode: u64,
    device: u64,
}

impl Fingerprint {
    fn of(path: &Path) -> io::Result<Self> {
        let meta = std::fs::metadata(path)?;
        Ok(Self {
            length: meta.len(),
            modified: (meta.mtime(), meta.mtime_nsec()),
            changed: (meta.ctime(), meta.ctime_nsec()),
            inode: meta.ino(),
            device: meta.dev(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    fn watcher(dir: &Path) -> Watcher {
        let source = dir.join("jiyu");
        std::fs::copy("/usr/bin/true", &source).unwrap();
        let bundle = bundle::path(dir);
        bundle::install(&source, &bundle, "0.1.0").unwrap();
        Watcher {
            source,
            bundle,
            version: "0.1.0".to_owned(),
            seen: None,
            settling: None,
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_replaced_binary_is_built_into_the_bundle_and_asks_for_the_handover() {
        let dir = tempfile::tempdir().unwrap();
        let mut watcher = watcher(dir.path());
        assert!(
            !watcher.round().unwrap(),
            "the bundle already holds this binary, so nothing is owed"
        );

        // `fs::copy` on macOS keeps the source's timestamps, and these two
        // binaries are of the same length and are overwritten in place, so
        // this is the adversarial case for the cheap check: the same name,
        // the same inode, the same modification time, other contents.
        std::fs::copy("/usr/bin/false", &watcher.source).unwrap();
        assert!(
            !watcher.round().unwrap(),
            "a binary that just changed is given a round to finish being written"
        );
        assert!(watcher.round().unwrap(), "the upgrade must be seen");
        assert!(
            bundle::is_built_from(&watcher.bundle, &watcher.source).unwrap(),
            "the daemon that comes back must be the new binary"
        );
        assert!(
            !watcher.round().unwrap(),
            "the successor must find nothing to do, or the handover is a loop"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_binary_that_has_not_moved_is_not_read_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut watcher = watcher(dir.path());
        assert!(!watcher.round().unwrap());

        std::fs::write(watcher.bundle.join("Contents/Info.plist"), "<plist/>").unwrap();
        assert!(
            !watcher.round().unwrap(),
            "the round stopped at the fingerprint, so it never looked at the bundle"
        );
        assert_eq!(
            std::fs::read_to_string(watcher.bundle.join("Contents/Info.plist")).unwrap(),
            "<plist/>"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn rewriting_a_binary_with_the_same_contents_replaces_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut watcher = watcher(dir.path());
        assert!(!watcher.round().unwrap());
        let built = std::fs::metadata(bundle::executable(&watcher.bundle))
            .unwrap()
            .modified()
            .unwrap();

        let same = std::fs::read(&watcher.source).unwrap();
        std::fs::write(&watcher.source, same).unwrap();
        watcher.seen = None;
        assert!(!watcher.round().unwrap(), "same contents, same daemon");
        assert_eq!(
            std::fs::metadata(bundle::executable(&watcher.bundle))
                .unwrap()
                .modified()
                .unwrap(),
            built
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_binary_that_is_gone_for_a_moment_is_not_a_new_version() {
        let dir = tempfile::tempdir().unwrap();
        let mut watcher = watcher(dir.path());
        assert!(!watcher.round().unwrap());
        let seen = watcher.seen;

        std::fs::remove_file(&watcher.source).unwrap();
        assert!(watcher.round().is_err());
        assert_eq!(watcher.seen, seen, "nothing was learned, so nothing is kept");

        std::fs::copy("/usr/bin/false", &watcher.source).unwrap();
        assert!(!watcher.round().unwrap());
        assert!(watcher.round().unwrap(), "the upgrade must still be seen");
    }

    #[test]
    fn a_binary_still_being_written_is_never_built_into_the_bundle() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("jiyu");
        std::fs::write(&source, b"jiyu 0.1.0").unwrap();
        let not_a_bundle = dir.path().join("jiyu.app");
        std::fs::write(&not_a_bundle, b"").unwrap();
        let mut watcher = Watcher {
            seen: Some(Fingerprint::of(&source).unwrap()),
            source,
            bundle: not_a_bundle,
            version: "0.1.0".to_owned(),
            settling: None,
        };
        for written in 1..=5 {
            std::fs::write(&watcher.source, "x".repeat(written * 1000)).unwrap();
            assert!(
                !watcher.round().expect("the bundle was never read"),
                "round {written} of a binary that keeps changing"
            );
        }
        assert!(
            watcher.round().is_err(),
            "once the binary holds still, the next round goes on to the bundle"
        );
    }

    #[test]
    fn a_symbolic_link_is_fingerprinted_by_what_it_points_at() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("0.1.0");
        let new = dir.path().join("0.2.0");
        let on_path = dir.path().join("jiyu");
        std::fs::write(&old, b"jiyu 0.1.0").unwrap();
        std::fs::write(&new, b"jiyu 0.2.0").unwrap();
        std::os::unix::fs::symlink(&old, &on_path).unwrap();

        let before = Fingerprint::of(&on_path).unwrap();
        assert_eq!(before, Fingerprint::of(&old).unwrap());

        std::fs::remove_file(&on_path).unwrap();
        std::os::unix::fs::symlink(&new, &on_path).unwrap();
        assert_ne!(before, Fingerprint::of(&on_path).unwrap());
    }

    #[tokio::test]
    async fn the_handover_is_remembered_even_if_nobody_is_waiting_yet() {
        let handover = Handover::default();
        assert!(!handover.wanted());
        handover.ask();
        assert!(handover.wanted());
        tokio::time::timeout(Duration::from_secs(5), handover.asked())
            .await
            .expect("the daemon is told to go");
    }
}
