//! Opening URLs in the user's browser.

use std::io;
use std::process::{Command, Stdio};

/// Opens `url` in the default browser without bringing it to the front, so
/// a URL arriving while the user types does not take the focus (ADR 0018).
///
/// macOS has `open -g` for this. Linux's `xdg-open` has no equivalent, so
/// the browser may come forward there.
pub fn open_in_background(url: &str) -> io::Result<()> {
    first_that_runs(background_commands(url, crate::service::started_by_service()))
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
    )
    .map_err(|err| io::Error::new(err.kind(), format!("running {program}: {err}")))?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("{program} exited with {status}")))
    }
}

fn background_commands(url: &str, in_service: bool) -> Vec<Command> {
    if cfg!(target_os = "macos") {
        let mut command = Command::new("/usr/bin/open");
        command.arg("-g").arg(url);
        vec![command]
    } else if in_service {
        vec![
            in_scope_that_outlives_the_service(&foreground_command(url)),
            foreground_command(url),
        ]
    } else {
        vec![foreground_command(url)]
    }
}

fn first_that_runs(commands: Vec<Command>) -> io::Result<()> {
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no command to run");
    for command in commands {
        match run(command) {
            Ok(()) => return Ok(()),
            Err(err) => last = err,
        }
    }
    Err(last)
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
            let commands = background_commands("https://main.shop.localhost", in_service);
            assert_eq!(commands.len(), 1);
            assert_eq!(commands[0].get_program(), "/usr/bin/open");
            let args: Vec<_> = commands[0].get_args().collect();
            assert_eq!(args, ["-g", "https://main.shop.localhost"]);
        }
    }

    #[test]
    fn the_next_command_runs_when_one_cannot_start_or_fails() {
        first_that_runs(vec![
            Command::new("/nonexistent/jiyu-opener"),
            Command::new("/usr/bin/false"),
            Command::new("/usr/bin/true"),
        ])
        .unwrap();
        let err = first_that_runs(vec![
            Command::new("/nonexistent/jiyu-opener"),
            Command::new("/usr/bin/false"),
        ])
        .unwrap_err();
        assert!(err.to_string().starts_with("/usr/bin/false exited with"), "{err}");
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
    fn under_the_service_the_opener_runs_in_a_scope_of_its_own_then_as_it_is() {
        let commands = background_commands("https://main.shop.localhost", true);
        assert_eq!(commands.len(), 2);
        assert_eq!(commands[0].get_program(), "systemd-run");
        let args: Vec<_> = commands[0].get_args().collect();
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
        assert_eq!(commands[1].get_program(), "xdg-open");
        let args: Vec<_> = commands[1].get_args().collect();
        assert_eq!(args, ["https://main.shop.localhost"]);
    }

    #[test]
    fn outside_the_service_the_opener_runs_as_it_is() {
        let commands = background_commands("https://main.shop.localhost", false);
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].get_program(), "xdg-open");
        let args: Vec<_> = commands[0].get_args().collect();
        assert_eq!(args, ["https://main.shop.localhost"]);
    }
}

#[cfg(test)]
mod portable_tests {
    use super::*;

    #[test]
    fn a_clipboard_command_that_cannot_be_started_is_named_in_the_error() {
        let missing = "/nonexistent/jiyu-clipboard";
        let err = pipe_into(missing, &[], "https://main.shop.localhost").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(
            err.to_string().starts_with(&format!("running {missing}: ")),
            "{err}"
        );
    }

    #[test]
    fn an_opener_that_cannot_be_started_is_named_in_the_error() {
        let missing = "/nonexistent/jiyu-opener";
        let err = run(Command::new(missing)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(
            err.to_string().starts_with(&format!("running {missing}: ")),
            "{err}"
        );
    }

    #[test]
    fn the_text_reaches_the_clipboard_command_on_its_standard_input() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("clipboard");
        let script = format!("cat > '{}'", out.display());
        pipe_into("/bin/sh", &["-c", &script], "https://main.shop.localhost").unwrap();
        assert_eq!(
            std::fs::read_to_string(&out).unwrap(),
            "https://main.shop.localhost"
        );
    }
}
