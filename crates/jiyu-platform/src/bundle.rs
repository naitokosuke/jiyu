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

pub const IDENTIFIER: &str = "dev.jiyu.app";

const EXECUTABLE: &str = "jiyu";

/// The `Info.plist` keys under which the bundle records the binary it was
/// built from. macOS reads neither; jiyu does, to tell whether the bundle
/// still holds a copy of that binary, and to know where to look for it.
const DIGEST_KEY: &str = "JiyuSourceDigest";
const PATH_KEY: &str = "JiyuSourcePath";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    /// Where that binary is: the jiyu on the user's `PATH`, not the copy
    /// inside the bundle. The daemon runs the copy and has no other way
    /// back to the original, so this is what it watches (ADR 0019).
    pub path: PathBuf,
    pub digest: String,
}

impl Source {
    pub fn of(binary: &Path) -> io::Result<Self> {
        Ok(Self {
            path: binary.to_path_buf(),
            digest: digest(binary)?,
        })
    }
}

pub fn path(data_dir: &Path) -> PathBuf {
    data_dir.join("jiyu.app")
}

pub fn executable(bundle: &Path) -> PathBuf {
    bundle.join("Contents/MacOS").join(EXECUTABLE)
}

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
            // What macOS shows when it asks to let jiyu use the local
            // network, which sharing the URLs needs (ADR 0012).
            "  <key>NSLocalNetworkUsageDescription</key><string>jiyu shares your dev servers' URLs \
             with the other devices on this network, because the config asks it to.</string>\n",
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

/// The new bundle is built beside the old one and swapped in by renaming,
/// so a daemon running from the old bundle keeps its executable intact.
pub fn install(binary: &Path, bundle: &Path, version: &str) -> io::Result<()> {
    let _lock = lock(bundle)?;
    build(binary, bundle, version)
}

fn build(binary: &Path, bundle: &Path, version: &str) -> io::Result<()> {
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
    let _lock = lock(bundle)?;
    if is_built_from(bundle, binary)? {
        return Ok(false);
    }
    build(binary, bundle, version)?;
    Ok(true)
}

fn lock(bundle: &Path) -> io::Result<fs::File> {
    if let Some(parent) = bundle.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(bundle.with_extension("app.lock"))?;
    file.lock()?;
    Ok(file)
}

/// The two executables cannot be compared with each other: `install` signs
/// the copy it makes, so `codesign` rewrites it and it never matches the
/// source byte for byte. The version does not answer it either — every
/// build of one working tree calls itself the same, which is how a daemon
/// four merges out of date went unnoticed while the version-skew check was
/// written. What does distinguish them is the digest of the source binary
/// the bundle records for itself, and that is what is compared here.
pub fn is_built_from(bundle: &Path, binary: &Path) -> io::Result<bool> {
    let Some(recorded) = source(bundle)? else {
        return Ok(false);
    };
    Ok(recorded.digest == digest(binary)?)
}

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

fn value_of<'a>(plist: &'a str, key: &str) -> Option<&'a str> {
    let (_, rest) = plist.split_once(&format!("<key>{key}</key><string>"))?;
    rest.split_once("</string>").map(|(value, _)| value)
}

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

    #[test]
    fn the_digest_is_the_length_and_fnv_1a() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        for (bytes, expected) in [
            (&b""[..], "0-cbf29ce484222325"),
            (b"a", "1-af63dc4c8601ec8c"),
            (b"foobar", "6-85944171f73967e8"),
        ] {
            fs::write(&file, bytes).unwrap();
            assert_eq!(digest(&file).unwrap(), expected);
        }
    }

    #[test]
    fn a_plist_that_cannot_be_read_is_an_error_not_a_missing_source() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("Contents/Info.plist")).unwrap();
        assert!(source(dir.path()).is_err());
    }

    #[test]
    fn removing_a_directory_already_gone_is_fine_and_other_failures_are_not() {
        let dir = tempfile::tempdir().unwrap();
        remove_dir_if_exists(&dir.path().join("gone")).unwrap();
        let file = dir.path().join("file");
        fs::write(&file, b"").unwrap();
        assert!(remove_dir_if_exists(&file).is_err());
    }

    #[test]
    fn a_stale_check_waits_for_a_build_in_progress_and_reads_the_bundle_again() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = path(dir.path());
        let binary = dir.path().join("jiyu");
        fs::write(&binary, b"jiyu daemon run").unwrap();

        let held = lock(&bundle).unwrap();
        let checking = std::thread::spawn({
            let (binary, bundle) = (binary.clone(), bundle.clone());
            move || install_if_stale(&binary, &bundle, "0.1.0")
        });
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(
            !checking.is_finished(),
            "the check did not wait for the build that holds the lock"
        );

        fs::create_dir_all(bundle.join("Contents")).unwrap();
        fs::write(
            bundle.join("Contents/Info.plist"),
            info_plist("0.1.0", &Source::of(&binary).unwrap()),
        )
        .unwrap();
        drop(held);

        assert!(
            !checking.join().unwrap().unwrap(),
            "the bundle the other build finished is current, so nothing is built again"
        );
    }

    #[test]
    fn the_lock_sits_beside_the_bundle_and_makes_its_directory() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("Applications").join("jiyu.app");
        drop(lock(&bundle).unwrap());
        assert!(dir.path().join("Applications/jiyu.app.lock").is_file());
        assert!(!bundle.exists());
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

    #[cfg(target_os = "macos")]
    #[test]
    fn the_bundle_is_built_again_only_when_the_binary_behind_it_changed() {
        let dir = tempfile::tempdir().unwrap();
        let bundle = path(dir.path());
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

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

        #[test]
        fn the_binary_a_bundle_records_is_read_back_from_its_info_plist(
            version in "[0-9]{1,3}\\.[0-9]{1,3}\\.[0-9]{1,3}",
            path in "(\\PC|</string>|<key>|&lt;|&amp;){0,30}",
            digest in "[0-9a-f]{16}",
        ) {
            let source = Source { path: PathBuf::from(&path), digest: digest.clone() };
            let plist = info_plist(&version, &source);
            prop_assert_eq!(value_of(&plist, DIGEST_KEY), Some(digest.as_str()));
            prop_assert_eq!(value_of(&plist, PATH_KEY).map(crate::unescape_xml), Some(path));
        }

        #[test]
        fn any_info_plist_is_read_without_panicking(plist in "(\\PC|<key>JiyuSourcePath</key><string>|</string>){0,40}") {
            let _ = value_of(&plist, PATH_KEY);
            let _ = value_of(&plist, DIGEST_KEY);
        }
    }
}
