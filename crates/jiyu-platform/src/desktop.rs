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
            "{:?} exited with {status}",
            command.get_program()
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn opens_without_taking_the_focus_on_macos() {
        let command = background_command("https://main.shop.localhost");
        assert_eq!(command.get_program(), "/usr/bin/open");
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(args, ["-g", "https://main.shop.localhost"]);
    }
}
