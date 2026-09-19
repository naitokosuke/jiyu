//! The minimal macOS app bundle the daemon runs as, so that it can post
//! desktop notifications in jiyu's name (ADR 0019).
//!
//! jiyu ships as a single binary; `jiyu init` builds the bundle from a copy
//! of it. The copy is a regular file because `codesign` refuses to sign a
//! bundle whose executable is a symbolic link.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The bundle's identifier. Notification permission is kept under it.
pub const IDENTIFIER: &str = "dev.jiyu.app";

const EXECUTABLE: &str = "jiyu";

/// Where the bundle lives: `<data dir>/jiyu.app`.
pub fn path(data_dir: &Path) -> PathBuf {
    data_dir.join("jiyu.app")
}

/// The executable inside the bundle, which launchd runs as the daemon.
pub fn executable(bundle: &Path) -> PathBuf {
    bundle.join("Contents/MacOS").join(EXECUTABLE)
}

/// The bundle's `Info.plist`. `LSUIElement` keeps it out of the Dock and
/// the app switcher.
pub fn info_plist(version: &str) -> String {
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
            "  <key>LSUIElement</key><true/>\n",
            "</dict>\n</plist>\n",
        ),
        id = IDENTIFIER,
        exe = EXECUTABLE,
        version = version,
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

    let exe = executable(&staging);
    fs::create_dir_all(exe.parent().expect("the executable has a directory"))?;
    fs::write(staging.join("Contents/Info.plist"), info_plist(version))?;
    fs::copy(binary, &exe)?;
    sign(&staging)?;

    if bundle.exists() {
        fs::rename(bundle, &old)?;
    }
    fs::rename(&staging, bundle)?;
    remove_dir_if_exists(&old)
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
        let plist = info_plist("0.1.0");
        assert!(plist.contains("<key>CFBundleIdentifier</key><string>dev.jiyu.app</string>"));
        assert!(plist.contains("<key>CFBundleExecutable</key><string>jiyu</string>"));
        assert!(plist.contains("<key>LSUIElement</key><true/>"));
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
}
