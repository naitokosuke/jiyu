//! `jiyu logs`: what the daemon wrote, and what it writes next.
//!
//! The daemon runs under launchd, which sends its output to a file
//! (`jiyu_platform::service`). Everything jiyu knows about a problem that
//! `jiyu doctor` cannot name is in there, so there has to be a command
//! that shows it.
//!
//! It asks the daemon, over the control API, and opens nothing itself
//! (docs/design/README.md, 制御 API; #202): the log is the daemon's state
//! as much as its assignments are, and a UI that read it off disk would be
//! one that could not be swapped for another. Where the daemon does not
//! answer, this says why it does not, and where the file is for whoever
//! wants to open it by hand.
#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the CLI talks to the user on the terminal"
)]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// How much of the end of the log to show when it is not being followed.
const LAST_LINES: usize = 200;

pub async fn run(follow: bool, lines: Option<usize>) -> anyhow::Result<ExitCode> {
    let socket = jiyu_platform::paths::control_socket()?;
    let asked = lines.unwrap_or(LAST_LINES);
    let log = match crate::client::log(&socket, asked).await {
        Ok(log) => log,
        Err(err) if err.is::<crate::client::NoAnswer>() => {
            eprintln!("The daemon is not running, so its log cannot be asked for.");
            eprintln!("{}", crate::silence::Cause::read().say());
            eprintln!("It writes to {} when launchd starts it.", path()?.display());
            return Ok(ExitCode::FAILURE);
        }
        Err(err) => return Err(err),
    };
    let Some(log_path) = &log.path else {
        eprintln!(
            "The daemon was started by hand and writes to the terminal it runs in, so there is no log here."
        );
        return Ok(ExitCode::FAILURE);
    };
    {
        let mut out = std::io::stdout().lock();
        for line in &log.lines {
            let _ = writeln!(out, "{line}");
        }
        let _ = out.flush();
    }
    if log.lines.is_empty() && !follow {
        eprintln!(
            "Nothing in {log_path} yet: the daemon writes it as it runs, and the one running now has written nothing."
        );
    }
    if let Some(note) = older_note(log.lines.len(), asked, log.previous.as_deref()) {
        eprintln!("{note}");
    }
    if follow {
        crate::client::follow_log(&socket, |line| {
            println!("{line}");
            true
        })
        .await?;
    }
    Ok(ExitCode::SUCCESS)
}

/// Where the daemon's output goes. The daemon reads it back for the
/// control API; the CLI only names it.
pub fn path() -> anyhow::Result<PathBuf> {
    Ok(jiyu_platform::paths::state_dir()?.join("daemon.log"))
}

/// The one previous log, which the daemon's rotation leaves beside the
/// current one ([`crate::daemon::rotate`]).
pub fn previous_path(current: &Path) -> PathBuf {
    crate::daemon::logfile::previous_path(current)
}

/// What to say when the log could not give as many lines as were asked for
/// and the rotated file beside it holds the rest.
///
/// The daemon keeps to the current file: reaching back into `daemon.log.1`
/// would mean reading a file it may replace in the middle of the read, and
/// `-f` would have no single file to go on following afterwards; the
/// previous log is a plain file anyone can open. So the honest answer is
/// to show what the current file has and say where the older lines are,
/// rather than to show fewer lines than asked without a word.
fn older_note(shown: usize, asked: usize, previous: Option<&str>) -> Option<String> {
    if shown >= asked {
        return None;
    }
    let previous = previous?;
    Some(format!(
        "That is the whole current log: {shown} lines, not the {asked} asked for.\n\
         Older lines are in {previous}, until the next rotation replaces it."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_log_says_where_the_older_lines_are() {
        let note = older_note(3, 200, Some("/home/a/.local/state/jiyu/daemon.log.1"))
            .expect("the rotated log holds the rest");
        assert!(note.contains("3 lines, not the 200 asked for"));
        assert!(note.contains("daemon.log.1"));
    }

    #[test]
    fn nothing_is_said_when_the_log_answered_in_full() {
        assert_eq!(older_note(200, 200, Some("daemon.log.1")), None);
    }

    #[test]
    fn nothing_is_said_when_the_log_has_never_been_rotated() {
        // A log short of what was asked for is all there has ever been,
        // and saying otherwise would send the user to a file that is not
        // there.
        assert_eq!(older_note(3, 200, None), None);
    }
}
