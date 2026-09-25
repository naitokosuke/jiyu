//! Replacing the daemon when the binary behind it changes (ADR 0019).
//!
//! The daemon does not run the jiyu that Homebrew or the install script
//! put on `PATH`; it runs the copy of it inside `jiyu.app`, because only a
//! process in a bundle may post notifications. Replacing that jiyu
//! therefore reaches nothing by itself: `brew upgrade` knows about the
//! binary and nothing about the bundle, and there is no hook to hang a
//! rebuild on. The ADR's answer is that the only party who can notice is
//! jiyu, so the daemon watches the binary it was built from and, when it
//! changes, builds the bundle again and hands itself over to the version
//! inside it. The requirement it serves is in docs/requirements.md
//! (常駐と管理): バイナリが更新されたら、利用者の操作なしに稼働中のデーモンを
//! 新しい版へ入れ替える.
//!
//! What the handover costs, deliberately:
//!
//! A request already travelling through the proxy is cut, exactly as it is
//! by `jiyu daemon stop`. Draining instead was considered and dropped: the
//! connections most worth keeping are the ones that never end on their own
//! — a framework's HMR socket, `jiyu watch`'s event stream — so a drain
//! would either wait forever or end in the same cut after a made-up
//! deadline. What a new request meets is better than a stop, though: with
//! the standard ports it is launchd that holds the listening sockets
//! (ADR 0006), and it holds them across the restart, so connections that
//! arrive while the daemon is away wait in the backlog rather than being
//! refused. Only on the fallback ports, which the daemon binds itself, is
//! there a moment that refuses.
//!
//! The leaf certificates go, since the resolver's cache lives in memory
//! (`jiyu_pki::resolver`). Nothing is lost by it: the CA that signed them
//! is on disk and still trusted, so the successor issues each name again
//! at its first handshake, which is what every start already does.
//!
//! The URLs, the ties, the health history, and the declined checks are on
//! disk, written whole by a temporary file and a rename (`crate::store`),
//! so the handover finds either the old contents or the new ones. A change
//! published in the last instant before the exit can be lost; the running
//! dev server behind it is found again by the next round of detection, and
//! its URL is the one already kept for that worktree.

use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use jiyu_platform::bundle;
use tokio::sync::Notify;

/// How often the binary is looked at.
///
/// The ADR allows one detection cycle of delay between the update and the
/// replacement, and means a cycle of seconds rather than a login. A round
/// is one `stat` unless the binary really changed, so the price of asking
/// this often is far below the idle processor budget (docs/requirements.md,
/// 常駐時の資源); what sets the number is instead that an upgrade is not
/// urgent to the second, while an old daemon still serving an hour later
/// is the whole of what the requirement forbids.
const EVERY: Duration = Duration::from_secs(5);

/// The daemon's way of asking itself to go.
///
/// The watcher does not stop the daemon itself: it says that it wants the
/// handover, and [`super::run`] ends the way it ends for SIGTERM and then
/// exits with [`jiyu_platform::service::HANDOVER_EXIT`] instead of zero.
/// Going through the same path keeps one shutdown in the daemon rather
/// than two.
#[derive(Clone, Default)]
pub struct Handover {
    wanted: Arc<AtomicBool>,
    asked: Arc<Notify>,
}

impl Handover {
    /// Asks the daemon to stop serving and let launchd start its successor.
    fn ask(&self) {
        self.wanted.store(true, Ordering::Release);
        // `notify_one` leaves a permit behind when nobody is waiting yet,
        // so a handover decided in the moment before the control API
        // started listening is acted on rather than missed.
        self.asked.notify_one();
    }

    /// Resolves once the handover has been asked for.
    pub async fn asked(&self) {
        self.asked.notified().await;
    }

    /// Whether the daemon is ending because a new binary is waiting, as
    /// against having been stopped.
    pub fn wanted(&self) -> bool {
        self.wanted.load(Ordering::Acquire)
    }
}

/// Watches the binary the bundle was built from, for as long as the daemon
/// runs, and asks for the handover once it has built the bundle again.
///
/// Only the daemon launchd started may do this. One started by hand runs
/// the binary directly, so there is no bundle in the way and nothing to
/// replace — and, more to the point, nothing would start it again.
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

/// Where the bundle says its binary came from, or `None` when there is
/// nothing to watch.
///
/// A bundle records this when it is built, because the daemon runs the
/// copy inside it and has no other way back to the original. A bundle
/// built by an older jiyu records nothing, and then the daemon leaves the
/// watching alone: the next `jiyu daemon start` rebuilds it, since a
/// bundle that names no source counts as stale (`bundle::is_built_from`).
fn source_to_watch(bundle: &Path) -> Option<PathBuf> {
    match bundle::source(bundle) {
        Ok(Some(source)) => Some(source.path),
        Ok(None) => {
            tracing::debug!("jiyu.app does not say which binary it was built from");
            None
        }
        Err(err) => {
            tracing::warn!(%err, "reading jiyu.app's Info.plist failed");
            None
        }
    }
}

struct Watcher {
    /// The jiyu on the user's `PATH`, which an upgrade replaces.
    source: PathBuf,
    bundle: PathBuf,
    version: String,
    /// The binary as the last round that finished cleanly saw it.
    seen: Option<Fingerprint>,
}

impl Watcher {
    /// Looks once, and answers whether the bundle was built again — which
    /// is to say, whether it is time to hand over.
    ///
    /// The fingerprint is a gate, never the answer: what decides is the
    /// digest the bundle recorded, so a binary rewritten with the same
    /// contents costs one hash and no rebuild. That is what being wrong in
    /// the generous direction costs — `touch` and `chmod` are the whole of
    /// it. Being wrong in the other direction would need a file whose
    /// length, inode, modification time and change time were all left as
    /// they were while its contents changed, which no ordinary write can
    /// do, and it is the direction that would hurt: the daemon would go on
    /// serving the old version until something else touched the file.
    /// Against both stands the reason for the gate: the hash reads 24 MB
    /// and takes about 35 ms in a release build, which is nothing once but
    /// not something to spend every few seconds forever.
    ///
    /// `seen` is left alone unless the round finishes, so a failure to
    /// read the binary or to build the bundle is tried again rather than
    /// swallowed. It starts empty, so the first round always hashes: a
    /// binary replaced while the user was logged out is one nobody has
    /// compared yet.
    fn round(&mut self) -> io::Result<bool> {
        let now = Fingerprint::of(&self.source)?;
        if self.seen == Some(now) {
            return Ok(false);
        }
        let stale = !bundle::is_built_from(&self.bundle, &self.source)?;
        if stale {
            // The bundle has to hold the new binary before the daemon
            // goes; otherwise launchd starts the old copy again and the
            // upgrade is exactly where it was.
            //
            // The version written here is this daemon's, not the new
            // binary's, which is the one thing the handover cannot get
            // right: asking the new binary would mean running it. It is
            // only ever read by macOS for display — what tells the two
            // binaries apart is the digest, as `bundle::is_built_from`
            // says — and the next `jiyu init` writes it afresh.
            bundle::install(&self.source, &self.bundle, &self.version)?;
        }
        self.seen = Some(now);
        Ok(stale)
    }
}

/// Enough of a file's metadata to say that it is not the file seen last
/// time: one `stat`, against the 35 ms of reading the whole binary.
///
/// The inode and device are in it because the usual upgrade does not
/// rewrite the binary at all — `brew upgrade` unpacks the new version
/// beside the old one and moves the symbolic link on `PATH` over to it, so
/// the path leads to a different file with a modification time of its own.
///
/// The change time is in it because the modification time can be made to
/// lie. A copy that keeps the timestamps — `cp -p`, `ditto`, and the
/// `copyfile` that Rust's own `fs::copy` uses on macOS — writes new
/// contents under the old modification time, and a binary of the same
/// length written that way would otherwise pass for the one already seen.
/// The change time cannot be preserved along with them: the kernel sets it
/// whenever the inode is touched at all, timestamps included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Fingerprint {
    length: u64,
    modified: (i64, i64),
    changed: (i64, i64),
    inode: u64,
    device: u64,
}

impl Fingerprint {
    /// Reads `path`, following symbolic links, so that the fingerprint is
    /// of the binary the path leads to rather than of the link.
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

    /// Stands in for jiyu on `PATH` and the bundle built from it, without
    /// a daemon or launchd anywhere: `/usr/bin/true` and `/usr/bin/false`
    /// are two binaries of the same length, so only their contents tell
    /// them apart.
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
        }
    }

    /// The point of the whole module: a binary replaced under a running
    /// daemon reaches the bundle, and the daemon is told to go.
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

    /// The expensive half is gated on the cheap one: a binary whose
    /// metadata has not moved is not read again. Emptying the bundle's
    /// plist would make any round that hashed rebuild it, so the bundle
    /// left untouched is the proof that no hashing happened.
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

    /// The fingerprint only decides whether to look; the digest decides
    /// whether to build. A binary written again with what it already held
    /// is therefore not a new version, however new its modification time.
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
        // As if the binary had never been looked at, so that the round
        // gets past the gate and it is the digest that has to answer.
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

    /// A binary that cannot be read is what a half-finished upgrade looks
    /// like. The round has to leave the daemon alone and forget nothing,
    /// so that the round after it sees the change.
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
        assert!(watcher.round().unwrap(), "the upgrade must still be seen");
    }

    /// Following the link rather than reading it is what lets the watcher
    /// see a `brew upgrade`, which never touches the file on `PATH`: it
    /// points the name at a different file.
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
        // Already asked for before anything waits, and still seen.
        tokio::time::timeout(Duration::from_secs(5), handover.asked())
            .await
            .expect("the daemon is told to go");
    }
}
