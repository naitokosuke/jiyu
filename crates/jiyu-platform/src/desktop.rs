//! Opening URLs in the user's browser.

use std::io;
use std::process::{Command, Stdio};

/// Opens `url` in the default browser without bringing it to the front, so
/// a URL arriving while the user types does not take the focus (ADR 0018).
///
/// macOS has `open -g` for this. Linux's `xdg-open` has no equivalent, so
/// the browser may come forward there.
pub fn open_in_background(url: &str) -> io::Result<()> {
    run(background_command(url))
}

/// Opens `url` in the default browser in the front, for `jiyu open`.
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
    use std::io::Write;
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    child
        .stdin
        .take()
        .expect("stdin is piped")
        .write_all(text.as_bytes())?;
    let status = child.wait()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("{program} exited with {status}")))
    }
}

fn background_command(url: &str) -> Command {
    if cfg!(target_os = "macos") {
        let mut command = Command::new("/usr/bin/open");
        command.arg("-g").arg(url);
        command
    } else {
        foreground_command(url)
    }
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
        .status()?;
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
        let command = background_command("https://main.shop.localhost");
        assert_eq!(command.get_program(), "/usr/bin/open");
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(args, ["-g", "https://main.shop.localhost"]);
    }
}
