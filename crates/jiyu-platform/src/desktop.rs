//! Opening URLs in the user's browser.

use std::io;
use std::process::{Command, Stdio};

/// Opens `url` in the default browser without bringing it to the front, so
/// a URL arriving while the user types does not take the focus (ADR 0018).
///
/// macOS has `open -g` for this. Linux's `xdg-open` has no equivalent, so
/// the browser may come forward there.
pub fn open_in_background(url: &str) -> io::Result<()> {
    run(background_command(url, crate::service::started_by_service()))
}

pub fn open(url: &str) -> io::Result<()> {
    run(foreground_command(url))
}

/// Puts `text` on the clipboard: `pbcopy` on macOS, `wl-copy` or `xclip` on
/// Linux.
pub fn copy(text: &str) -> io::Result<()> {
    let candidates: &[(&str, &[&str])] = if cfg!(target_os = "macos") {
        &[("/usr/bin/pbcopy", &[])]
    } else {
        &[("wl-copy", &[]), ("xclip", &["-selection", "clipboard"])]
    };
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no clipboard command found");
    for (program, args) in candidates {
        match pipe_into(program, args, text) {
            Ok(()) => return Ok(()),
            Err(err) => last = err,
        }
    }
    Err(last)
}

fn pipe_into(program: &str, args: &[&str], text: &str) -> io::Result<()> {
    let status = crate::feed(
        Command::new(program).args(args).stderr(Stdio::null()),
        text.as_bytes(),
    )?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("{program} exited with {status}")))
    }
}

fn background_command(url: &str, in_service: bool) -> Command {
    if cfg!(target_os = "macos") {
        let mut command = Command::new("/usr/bin/open");
        command.arg("-g").arg(url);
        command
    } else if in_service {
        in_scope_that_outlives_the_service(&foreground_command(url))
    } else {
        foreground_command(url)
    }
}

fn in_scope_that_outlives_the_service(command: &Command) -> Command {
    let mut scoped = Command::new("systemd-run");
    scoped
        .args(["--user", "--scope", "--collect", "--quiet", "--"])
        .arg(command.get_program())
        .args(command.get_args());
    scoped
}

fn foreground_command(url: &str) -> Command {
    let mut command = Command::new(if cfg!(target_os = "macos") {
        "/usr/bin/open"
    } else {
        "xdg-open"
    });
    command.arg(url);
    command
}

fn run(mut command: Command) -> io::Result<()> {
    let status = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|err| {
            io::Error::new(
                err.kind(),
                format!("running {}: {err}", command.get_program().display()),
            )
        })?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "{} exited with {status}",
            command.get_program().display()
        )))
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn opens_without_taking_the_focus_on_macos() {
        for in_service in [false, true] {
            let command = background_command("https://main.shop.localhost", in_service);
            assert_eq!(command.get_program(), "/usr/bin/open");
            let args: Vec<_> = command.get_args().collect();
            assert_eq!(args, ["-g", "https://main.shop.localhost"]);
        }
    }

    #[test]
    fn opens_in_front_when_asked_to() {
        let command = foreground_command("https://main.shop.localhost");
        assert_eq!(command.get_program(), "/usr/bin/open");
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(args, ["https://main.shop.localhost"]);
    }

    #[test]
    fn a_command_that_fails_is_named_in_the_error() {
        let err = run(Command::new("/usr/bin/false")).unwrap_err();
        assert!(err.to_string().starts_with("/usr/bin/false exited with"), "{err}");
        run(Command::new("/usr/bin/true")).unwrap();
    }

    #[test]
    fn a_clipboard_command_that_fails_is_named_in_the_error() {
        let err = pipe_into("/usr/bin/false", &[], "https://main.shop.localhost").unwrap_err();
        assert!(err.to_string().starts_with("/usr/bin/false exited with"), "{err}");
        pipe_into("/bin/cat", &[], "https://main.shop.localhost").unwrap();
    }
}

#[cfg(all(test, target_os = "linux"))]
mod linux_tests {
    use super::*;

    #[test]
    fn under_the_service_the_opener_runs_in_a_scope_of_its_own() {
        let command = background_command("https://main.shop.localhost", true);
        assert_eq!(command.get_program(), "systemd-run");
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(
            args,
            [
                "--user",
                "--scope",
                "--collect",
                "--quiet",
                "--",
                "xdg-open",
                "https://main.shop.localhost"
            ]
        );
    }

    #[test]
    fn outside_the_service_the_opener_runs_as_it_is() {
        let command = background_command("https://main.shop.localhost", false);
        assert_eq!(command.get_program(), "xdg-open");
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(args, ["https://main.shop.localhost"]);
    }
}
