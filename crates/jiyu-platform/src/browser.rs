//! Starting a Chromium-family browser on a profile of jiyu's own, for
//! `jiyu browser` (ADR 0039).

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// In the order they are looked for. Each takes the profile, the proxy and
/// the pinned key on its command line, which is what keeps everything
/// `jiyu browser` sets inside the browser it starts.
pub const CHROMIUM: [&str; 4] = ["Google Chrome", "Chromium", "Microsoft Edge", "Brave Browser"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    pub name: &'static str,
    pub app: PathBuf,
}

pub trait Browsers {
    /// The first of [`CHROMIUM`] installed.
    ///
    /// Looks in `/Applications` and `~/Applications`. Not checked on a
    /// machine yet.
    fn find(&self) -> Option<Installed>;

    /// Starts `browser` with `args`, as a process of its own even while
    /// the same browser runs on the user's everyday profile.
    ///
    /// `open -n` starts a new process; on a profile that is already open,
    /// Chromium hands the URL to the process that has it and exits. Not
    /// checked on a machine yet.
    fn launch(&self, browser: &Installed, args: &[String]) -> io::Result<()>;
}

pub struct System;

impl Browsers for System {
    fn find(&self) -> Option<Installed> {
        let mut dirs = vec![PathBuf::from("/Applications")];
        if let Some(home) = std::env::home_dir() {
            dirs.push(home.join("Applications"));
        }
        find_in(&dirs)
    }

    fn launch(&self, browser: &Installed, args: &[String]) -> io::Result<()> {
        let mut command = launch_command(&browser.app, args);
        let status = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other(format!("`open` exited with {status}")))
        }
    }
}

/// Whether a browser has `profile` open: Chromium keeps a `SingletonLock`
/// link in the profile while it runs. Not checked on a machine yet.
pub fn profile_in_use(profile: &Path) -> bool {
    profile.join("SingletonLock").symlink_metadata().is_ok()
}

fn find_in(dirs: &[PathBuf]) -> Option<Installed> {
    CHROMIUM.into_iter().find_map(|name| {
        dirs.iter()
            .map(|dir| dir.join(format!("{name}.app")))
            .find(|app| app.is_dir())
            .map(|app| Installed { name, app })
    })
}

fn launch_command(app: &Path, args: &[String]) -> Command {
    let mut command = Command::new("/usr/bin/open");
    command.arg("-n").arg("-a").arg(app).arg("--args").args(args);
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chrome_is_taken_before_the_others_and_the_users_own_folder_counts() {
        let system = tempfile::tempdir().unwrap();
        let own = tempfile::tempdir().unwrap();
        let dirs = [system.path().to_owned(), own.path().to_owned()];
        assert_eq!(find_in(&dirs), None);

        std::fs::create_dir(own.path().join("Brave Browser.app")).unwrap();
        assert_eq!(find_in(&dirs).unwrap().name, "Brave Browser");

        std::fs::create_dir(system.path().join("Chromium.app")).unwrap();
        std::fs::create_dir(own.path().join("Google Chrome.app")).unwrap();
        assert_eq!(
            find_in(&dirs),
            Some(Installed {
                name: "Google Chrome",
                app: own.path().join("Google Chrome.app"),
            })
        );
    }

    #[test]
    fn a_profile_is_in_use_while_its_lock_link_is_there() {
        let profile = tempfile::tempdir().unwrap();
        assert!(!profile_in_use(profile.path()));
        // Chromium points the link at `<host>-<pid>`, which is no file.
        std::os::unix::fs::symlink("mac.local-4210", profile.path().join("SingletonLock")).unwrap();
        assert!(profile_in_use(profile.path()));
    }

    #[test]
    fn a_new_process_is_started_and_given_the_arguments() {
        let args = [
            "--user-data-dir=/p".to_owned(),
            "https://main.shop.localhost".to_owned(),
        ];
        let command = launch_command(Path::new("/Applications/Google Chrome.app"), &args);
        assert_eq!(command.get_program(), "/usr/bin/open");
        let given: Vec<_> = command.get_args().collect();
        assert_eq!(
            given,
            [
                "-n",
                "-a",
                "/Applications/Google Chrome.app",
                "--args",
                "--user-data-dir=/p",
                "https://main.shop.localhost"
            ]
        );
    }
}
