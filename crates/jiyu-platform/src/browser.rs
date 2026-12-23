//! Starting a Chromium-family browser on a profile of jiyu's own, for
//! `jiyu browser` (ADR 0039).

use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// In the order they are looked for. Each takes the profile, the proxy and
/// the pinned key on its command line, which is what keeps everything
/// `jiyu browser` sets inside the browser it starts.
pub const CHROMIUM: [&str; 4] = ["Google Chrome", "Chromium", "Microsoft Edge", "Brave Browser"];

const COMMANDS: [(&str, &[&str]); 4] = [
    ("Google Chrome", &["google-chrome-stable", "google-chrome"]),
    ("Chromium", &["chromium", "chromium-browser"]),
    ("Microsoft Edge", &["microsoft-edge-stable", "microsoft-edge"]),
    ("Brave Browser", &["brave-browser", "brave"]),
];

pub fn looked_in() -> &'static str {
    if cfg!(target_os = "macos") {
        "in /Applications or ~/Applications"
    } else {
        "on PATH"
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    pub name: &'static str,
    pub app: PathBuf,
}

pub trait Browsers {
    /// The first of [`CHROMIUM`] installed.
    ///
    /// Looks where [`looked_in`] says. Not checked on a machine yet.
    fn find(&self) -> Option<Installed>;

    /// Starts `browser` with `args`, as a process of its own even while
    /// the same browser runs on the user's everyday profile.
    ///
    /// `open -n` on macOS, and a process group of its own elsewhere; on a
    /// profile that is already open, Chromium hands the URL to the process
    /// that has it and exits. Not checked on a machine yet.
    fn launch(&self, browser: &Installed, args: &[String]) -> io::Result<()>;
}

pub struct System;

impl Browsers for System {
    fn find(&self) -> Option<Installed> {
        if !cfg!(target_os = "macos") {
            let path = std::env::var_os("PATH").unwrap_or_default();
            return find_on(&std::env::split_paths(&path).collect::<Vec<_>>());
        }
        let mut dirs = vec![PathBuf::from("/Applications")];
        if let Some(home) = std::env::home_dir() {
            dirs.push(home.join("Applications"));
        }
        find_in(&dirs)
    }

    fn launch(&self, browser: &Installed, args: &[String]) -> io::Result<()> {
        if !cfg!(target_os = "macos") {
            return start_command(&browser.app, args).spawn().map(drop);
        }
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

fn find_on(path: &[PathBuf]) -> Option<Installed> {
    COMMANDS.into_iter().find_map(|(name, commands)| {
        commands
            .iter()
            .flat_map(|command| path.iter().map(move |dir| dir.join(command)))
            .find(|program| is_executable(program))
            .map(|app| Installed { name, app })
    })
}

fn is_executable(program: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(program).is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

fn start_command(program: &Path, args: &[String]) -> Command {
    use std::os::unix::process::CommandExt as _;
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    command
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

    fn program(dir: &Path, name: &str, mode: u32) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let path = dir.join(name);
        std::fs::write(&path, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    #[test]
    fn on_path_chrome_is_taken_before_the_others_and_only_a_program_counts() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let path = [first.path().to_owned(), second.path().to_owned()];
        assert_eq!(find_on(&path), None);

        program(first.path(), "chromium", 0o644);
        std::fs::create_dir(first.path().join("google-chrome")).unwrap();
        assert_eq!(
            find_on(&path),
            None,
            "a file that cannot run and a directory are not browsers"
        );

        program(second.path(), "brave", 0o755);
        assert_eq!(find_on(&path).unwrap().name, "Brave Browser");

        let chromium = program(second.path(), "chromium-browser", 0o755);
        assert_eq!(
            find_on(&path),
            Some(Installed {
                name: "Chromium",
                app: chromium,
            })
        );

        let stable = program(second.path(), "google-chrome-stable", 0o755);
        std::os::unix::fs::symlink(&stable, first.path().join("google-chrome-stable")).unwrap();
        assert_eq!(
            find_on(&path),
            Some(Installed {
                name: "Google Chrome",
                app: first.path().join("google-chrome-stable"),
            }),
            "the first directory on PATH wins, and a link to a program counts"
        );
    }

    #[test]
    fn outside_macos_the_browser_itself_is_started_with_the_arguments_in_a_group_of_its_own() {
        let args = [
            "--user-data-dir=/p".to_owned(),
            "https://main.shop.localhost".to_owned(),
        ];
        let command = start_command(Path::new("/usr/bin/google-chrome-stable"), &args);
        assert_eq!(command.get_program(), "/usr/bin/google-chrome-stable");
        let given: Vec<_> = command.get_args().collect();
        assert_eq!(given, ["--user-data-dir=/p", "https://main.shop.localhost"]);
    }

    #[test]
    fn a_started_browser_is_not_waited_for() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("started");
        let script = dir.path().join("browser");
        std::fs::write(
            &script,
            format!("#!/bin/sh\necho \"$@\" > '{}'\nsleep 30\n", marker.display()),
        )
        .unwrap();
        let before = std::time::Instant::now();
        let mut child = start_command(
            Path::new("/bin/sh"),
            &[script.display().to_string(), "--x".to_owned()],
        )
        .spawn()
        .unwrap();
        assert!(before.elapsed() < std::time::Duration::from_secs(5));
        let deadline = before + std::time::Duration::from_secs(10);
        while !marker.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), "--x\n");
        child.kill().unwrap();
        child.wait().unwrap();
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
