//! The minimal macOS app bundle the daemon runs as, so that it can post
//! desktop notifications in jiyu's name (ADR 0019).
//!
//! jiyu ships as a single binary; `jiyu init` builds the bundle from a copy
//! of it. The copy is a regular file because `codesign` refuses to sign a
//! bundle whose executable is a symbolic link.

use std::fs;
use std::io;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The bundle's identifier. Notification permission is kept under it.
pub const IDENTIFIER: &str = "dev.jiyu.app";

const EXECUTABLE: &str = "jiyu";

/// The `Info.plist` keys under which the bundle records the binary it was
/// built from. macOS reads neither; jiyu does, to tell whether the bundle
/// still holds a copy of that binary, and to know where to look for it.
const DIGEST_KEY: &str = "JiyuSourceDigest";
const PATH_KEY: &str = "JiyuSourcePath";

/// The binary a bundle was built from, as the bundle records it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    /// Where that binary is: the jiyu on the user's `PATH`, not the copy
    /// inside the bundle. The daemon runs the copy and has no other way
    /// back to the original, so this is what it watches (ADR 0019).
    pub path: PathBuf,
    /// A [`digest`] of what the binary held when the bundle was built.
    pub digest: String,
}

impl Source {
    /// Reads `binary` and describes it as the bundle will record it.
    pub fn of(binary: &Path) -> io::Result<Self> {
        Ok(Self {
            path: binary.to_path_buf(),
            digest: digest(binary)?,
        })
    }
}

/// Where the bundle lives: `<data dir>/jiyu.app`.
pub fn path(data_dir: &Path) -> PathBuf {
    data_dir.join("jiyu.app")
}

/// The executable inside the bundle, which launchd runs as the daemon.
pub fn executable(bundle: &Path) -> PathBuf {
    bundle.join("Contents/MacOS").join(EXECUTABLE)
}

/// The bundle's `Info.plist`. `LSUIElement` keeps it out of the Dock and
/// the app switcher; `source` says which binary the bundle was built from,
/// which [`source`] reads back.
pub fn info_plist(version: &str, source: &Source) -> String {
    format!(
        concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
            "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
            "<plist version=\"1.0\">\n<dict>\n",
            "  <key>CFBundleIdentifier</key><string>{id}</string>\n",
            "  <key>CFBundleName</key><string>jiyu</string>\n",
            "  <key>CFBundleExecutable</key><string>{exe}</string>\n",
            "  <key>CFBundlePackageType</key><string>APPL</string>\n",
            "  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>\n",
            "  <key>CFBundleShortVersionString</key><string>{version}</string>\n",
            "  <key>CFBundleVersion</key><string>{version}</string>\n",
            "  <key>{digest_key}</key><string>{digest}</string>\n",
            "  <key>{path_key}</key><string>{path}</string>\n",
            "  <key>LSUIElement</key><true/>\n",
            "</dict>\n</plist>\n",
        ),
        id = IDENTIFIER,
        exe = EXECUTABLE,
        version = version,
        digest_key = DIGEST_KEY,
        digest = source.digest,
        path_key = PATH_KEY,
        path = crate::escape_xml(&source.path.to_string_lossy()),
    )
}

/// Builds the bundle at `bundle` from `binary` and signs it ad hoc.
///
/// The new bundle is built beside the old one and swapped in by renaming,
/// so a daemon running from the old bundle keeps its executable intact.
pub fn install(binary: &Path, bundle: &Path, version: &str) -> io::Result<()> {
    let staging = bundle.with_extension("app.new");
    let old = bundle.with_extension("app.old");
    remove_dir_if_exists(&staging)?;
    remove_dir_if_exists(&old)?;

    let source = Source::of(binary)?;
    let exe = executable(&staging);
    fs::create_dir_all(exe.parent().expect("the executable has a directory"))?;
    fs::write(staging.join("Contents/Info.plist"), info_plist(version, &source))?;
    fs::copy(binary, &exe)?;
    sign(&staging)?;

    if bundle.exists() {
        fs::rename(bundle, &old)?;
    }
    fs::rename(&staging, bundle)?;
    remove_dir_if_exists(&old)
}

/// Builds the bundle only when it does not already hold a copy of `binary`
/// as it is now. Returns whether it built one.
///
/// This is what `jiyu daemon start` calls before it asks launchd to start
/// the daemon, so that replacing the jiyu binary reaches the daemon too
/// (ADR 0019). Building unconditionally would be simpler, but signing a
/// bundle costs a few hundred milliseconds and replaces a file the running
/// daemon may still be executing, which is too much for a start that has
/// nothing to bring.
pub fn install_if_stale(binary: &Path, bundle: &Path, version: &str) -> io::Result<bool> {
    if is_built_from(bundle, binary)? {
        return Ok(false);
    }
    install(binary, bundle, version)?;
    Ok(true)
}

/// Whether the bundle at `bundle` holds a copy of `binary` as it is now.
///
/// The two executables cannot be compared with each other: `install` signs
/// the copy it makes, so `codesign` rewrites it and it never matches the
/// source byte for byte. The version does not answer it either — every
/// build of one working tree calls itself the same, which is how a daemon
/// four merges out of date went unnoticed while the version-skew check was
/// written. What does distinguish them is the digest of the source binary
/// the bundle records for itself, and that is what is compared here.
///
/// False when there is no bundle yet, and false for one built before jiyu
/// recorded where its binary came from: that costs a single rebuild and
/// then settles.
pub fn is_built_from(bundle: &Path, binary: &Path) -> io::Result<bool> {
    let Some(recorded) = source(bundle)? else {
        return Ok(false);
    };
    Ok(recorded.digest == digest(binary)?)
}

/// The binary the bundle recorded when it was built, if it recorded one.
///
/// A bundle that names only part of its source is treated as naming none:
/// the daemon watches the path and decides on the digest, and one without
/// the other leaves it with nothing to do. Answering `None` sends the next
/// `jiyu daemon start` through a rebuild, which writes both.
pub fn source(bundle: &Path) -> io::Result<Option<Source>> {
    let plist = match fs::read_to_string(bundle.join("Contents/Info.plist")) {
        Ok(plist) => plist,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    let (Some(digest), Some(path)) = (value_of(&plist, DIGEST_KEY), value_of(&plist, PATH_KEY)) else {
        return Ok(None);
    };
    Ok(Some(Source {
        path: PathBuf::from(crate::unescape_xml(path)),
        digest: digest.to_owned(),
    }))
}

/// The string under `key` in a plist this module wrote, where every key
/// shares its line with its value.
fn value_of<'a>(plist: &'a str, key: &str) -> Option<&'a str> {
    let (_, rest) = plist.split_once(&format!("<key>{key}</key><string>"))?;
    rest.split_once("</string>").map(|(value, _)| value)
}

/// A digest of the bytes of `binary`, as `<length>-<hash>`.
///
/// FNV-1a, written out here rather than taken from a crate. The question
/// is whether this is the same file, not whether someone tampered with it:
/// a jiyu binary another program can overwrite is lost whatever this
/// answers, and a dependency jiyu can do without is one it does not take
/// (docs/tech-notes/dependencies-2026-09.md). Reading a binary of 24 MB
/// through this takes about 35 ms in a release build, which only `jiyu
/// daemon start` and `jiyu doctor` pay, and both wait on far slower things.
fn digest(binary: &Path) -> io::Result<String> {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;

    let mut file = fs::File::open(binary)?;
    let mut chunk = vec![0u8; 64 * 1024];
    let mut hash = OFFSET;
    let mut length: u64 = 0;
    loop {
        let read = file.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        length += read as u64;
        for byte in &chunk[..read] {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(PRIME);
        }
    }
    Ok(format!("{length:x}-{hash:016x}"))
}

fn sign(bundle: &Path) -> io::Result<()> {
    let output = Command::new("/usr/bin/codesign")
        .args(["--force", "--sign", "-"])
        .arg(bundle)
        .stdin(Stdio::null())
        .output()?;
    if output.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "codesign failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    }
}

fn remove_dir_if_exists(dir: &Path) -> io::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_plist_names_the_bundle_and_hides_it_from_the_dock() {
        let plist = info_plist("0.1.0", &source_of("/opt/homebrew/bin/jiyu"));
        assert!(plist.contains("<key>CFBundleIdentifier</key><string>dev.jiyu.app</string>"));
        assert!(plist.contains("<key>CFBundleExecutable</key><string>jiyu</string>"));
        assert!(plist.contains("<key>LSUIElement</key><true/>"));
        assert_eq!(value_of(&plist, DIGEST_KEY), Some("2a-0123456789abcdef"));
        assert_eq!(value_of(&plist, PATH_KEY), Some("/opt/homebrew/bin/jiyu"));
        assert_eq!(value_of(&plist, "CFBundleVersion"), Some("0.1.0"));
        assert_eq!(value_of(&plist, "LSUIElement"), None);
    }

    fn source_of(path: &str) -> Source {
        Source {
            path: PathBuf::from(path),
            digest: "2a-0123456789abcdef".to_owned(),
        }
    }

    /// The daemon reads the path out of the plist to know what to watch,
    /// so a path that had to be escaped going in has to come back whole.
    #[test]
    fn the_recorded_path_survives_the_plist() {
        let dir = tempfile::tempdir().unwrap();
        let recorded = source_of("/Users/a/R&D/<src>/jiyu");
        fs::create_dir_all(dir.path().join("Contents")).unwrap();
        fs::write(
            dir.path().join("Contents/Info.plist"),
            info_plist("0.1.0", &recorded),
        )
        .unwrap();
        assert_eq!(source(dir.path()).unwrap(), Some(recorded));
    }

    /// Nothing is recorded before there is a bundle, and a bundle that
    /// names no source is one to build again rather than one to trust.
    #[test]
    fn a_bundle_without_a_recorded_source_has_none() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(source(&path(dir.path())).unwrap(), None);
        fs::create_dir_all(dir.path().join("Contents")).unwrap();
        fs::write(dir.path().join("Contents/Info.plist"), "<plist/>").unwrap();
        assert_eq!(source(dir.path()).unwrap(), None);
        assert!(!is_built_from(dir.path(), Path::new("/usr/bin/true")).unwrap());
    }

    #[test]
    fn the_digest_follows_the_bytes_and_the_length() {
        let dir = tempfile::tempdir().unwrap();
        let one = dir.path().join("one");
        let other = dir.path().join("other");
        fs::write(&one, b"jiyu daemon run").unwrap();
        fs::write(&other, b"jiyu daemon run\n").unwrap();
        assert_eq!(digest(&one).unwrap(), digest(&one).unwrap());
        assert_ne!(digest(&one).unwrap(), digest(&other).unwrap());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn builds_a_signed_bundle_and_replaces_it() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = path(dir.path());
        let binary = Path::new("/usr/bin/true");
        install(binary, &bundle, "0.1.0").unwrap();
        install(binary, &bundle, "0.1.1").unwrap();
        assert!(executable(&bundle).is_file());
        let plist = fs::read_to_string(bundle.join("Contents/Info.plist")).unwrap();
        assert!(plist.contains("0.1.1"));
        let verify = Command::new("/usr/bin/codesign")
            .arg("--verify")
            .arg(&bundle)
            .status()
            .unwrap();
        assert!(verify.success());
        assert!(!bundle.with_extension("app.new").exists());
        assert!(!bundle.with_extension("app.old").exists());
    }

    /// The daemon runs the copy inside the bundle, so replacing the jiyu
    /// binary reaches it only if the bundle is built again. It must be
    /// built again exactly then: a start that has nothing to bring stays a
    /// start.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_bundle_is_built_again_only_when_the_binary_behind_it_changed() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = path(dir.path());
        // Stands in for the jiyu on PATH: the same path throughout, holding
        // a different binary after the upgrade. The two are the same length,
        // so only their contents tell them apart.
        let binary = dir.path().join("jiyu");
        fs::copy("/usr/bin/true", &binary).unwrap();

        assert!(
            install_if_stale(&binary, &bundle, "0.1.0").unwrap(),
            "no bundle yet"
        );
        assert!(is_built_from(&bundle, &binary).unwrap());
        assert_eq!(
            source(&bundle).unwrap().map(|it| it.path),
            Some(binary.clone()),
            "the daemon finds what to watch here"
        );
        let built = fs::metadata(executable(&bundle)).unwrap().modified().unwrap();

        assert!(
            !install_if_stale(&binary, &bundle, "0.1.0").unwrap(),
            "the binary did not change, so the bundle must be left alone"
        );
        assert_eq!(
            fs::metadata(executable(&bundle)).unwrap().modified().unwrap(),
            built
        );

        fs::copy("/usr/bin/false", &binary).unwrap();
        assert!(
            !is_built_from(&bundle, &binary).unwrap(),
            "the upgrade must be seen"
        );
        assert!(
            install_if_stale(&binary, &bundle, "0.1.0").unwrap(),
            "the upgraded binary must reach the bundle"
        );
        assert!(is_built_from(&bundle, &binary).unwrap());
        assert_ne!(
            fs::metadata(executable(&bundle)).unwrap().modified().unwrap(),
            built
        );
    }
}
