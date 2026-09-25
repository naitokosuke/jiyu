//! `jiyu logs`: what the daemon wrote, and what it writes next.
//!
//! The daemon runs under launchd, which sends its output to a file
//! (`jiyu_platform::service`). Everything jiyu knows about a problem that
//! `jiyu doctor` cannot name is in there, so there has to be a command
//! that says where it is and shows it.
#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the CLI talks to the user on the terminal"
)]

use std::io::{BufRead, BufReader, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

/// How much of the end of the log to show when it is not being followed.
const LAST_LINES: usize = 200;

/// How often the file is looked at again while following it.
const POLL: Duration = Duration::from_millis(300);

pub async fn run(follow: bool, lines: Option<usize>) -> anyhow::Result<ExitCode> {
    let path = path()?;
    if !path.exists() {
        eprintln!("No log yet at {}.", path.display());
        eprintln!("{}", why_there_is_none().await);
        return Ok(ExitCode::FAILURE);
    }
    let asked = lines.unwrap_or(LAST_LINES);
    let (from, shown) = show_tail(&path, asked)?;
    if let Some(note) = older_note(shown, asked, &previous_path(&path)) {
        eprintln!("{note}");
    }
    if follow {
        follow_from(&path, from).await?;
    }
    Ok(ExitCode::SUCCESS)
}

/// Why the file is not there, which is a question about the daemon: it is
/// launchd that opens this file, and only for a daemon it is starting.
///
/// The daemon is asked first, because a daemon that answers has written
/// nothing yet and nothing is wrong with it — while a silent one is one of
/// the states [`crate::silence`] names, and this command said `jiyu doctor`
/// where the others said it too (#188).
async fn why_there_is_none() -> String {
    let answering = match jiyu_platform::paths::control_socket() {
        Ok(socket) => crate::client::status(&socket).await.is_ok(),
        Err(_) => false,
    };
    if answering {
        return "The daemon writes it as it runs, and the one running now has written nothing yet."
            .to_owned();
    }
    format!(
        "The daemon writes it as it runs, and none is running.\n{}",
        crate::silence::Cause::read().say()
    )
}

/// Where the daemon's output goes.
pub fn path() -> anyhow::Result<PathBuf> {
    Ok(jiyu_platform::paths::state_dir()?.join("daemon.log"))
}

/// The one previous log, which the daemon's rotation leaves beside the
/// current one ([`crate::daemon::rotate`]).
pub fn previous_path(current: &Path) -> PathBuf {
    let mut name = current.as_os_str().to_os_string();
    name.push(".1");
    PathBuf::from(name)
}

/// What to say when the log could not give as many lines as were asked for
/// and the rotated file beside it holds the rest.
///
/// The tail stays inside the current file. Reaching back into
/// `daemon.log.1` would mean reading a file the daemon may replace in the
/// middle of the read, and `-f` would have no single file to go on
/// following afterwards; the previous log is a plain file anyone can open.
/// So the honest answer is to show what the current file has and say where
/// the older lines are, rather than to show fewer lines than asked without
/// a word.
fn older_note(shown: usize, asked: usize, previous: &Path) -> Option<String> {
    if shown >= asked || !previous.exists() {
        return None;
    }
    Some(format!(
        "That is the whole current log: {shown} lines, not the {asked} asked for.\n\
         Older lines are in {}, until the next rotation replaces it.",
        previous.display()
    ))
}

/// Prints the last `lines` lines and returns where the file ended, so that
/// following it starts from there rather than repeating them, together with
/// how many lines it actually had to show.
fn show_tail(path: &Path, lines: usize) -> anyhow::Result<(u64, usize)> {
    let file = std::fs::File::open(path)?;
    let mut reader = BufReader::new(file);
    let mut kept: std::collections::VecDeque<String> = std::collections::VecDeque::new();
    let mut line = String::new();
    let mut at = 0;
    loop {
        line.clear();
        let read = reader.read_line(&mut line)?;
        if read == 0 {
            break;
        }
        at += read as u64;
        if kept.len() == lines {
            kept.pop_front();
        }
        kept.push_back(line.clone());
    }
    let shown = kept.len();
    let mut out = std::io::stdout().lock();
    for line in kept {
        let _ = out.write_all(line.as_bytes());
    }
    let _ = out.flush();
    Ok((at, shown))
}

/// Prints what is written to the log from `from` on, until Ctrl-C.
///
/// The file is watched by looking at it, not by being told: launchd owns
/// it, a log line is not urgent, and looking costs one `stat`.
async fn follow_from(path: &Path, mut at: u64) -> anyhow::Result<()> {
    loop {
        tokio::time::sleep(POLL).await;
        let Ok(file) = std::fs::File::open(path) else {
            continue; // Rotated away; it comes back.
        };
        let end = file.metadata()?.len();
        if end < at {
            // The log was rotated: it is the same file, emptied in place,
            // so following it means starting again from its beginning.
            at = 0;
        }
        if end == at {
            continue;
        }
        let mut reader = BufReader::new(file);
        reader.seek(SeekFrom::Start(at))?;
        let mut out = std::io::stdout().lock();
        let mut line = String::new();
        loop {
            line.clear();
            let read = reader.read_line(&mut line)?;
            if read == 0 {
                break;
            }
            at += read as u64;
            let _ = out.write_all(line.as_bytes());
        }
        let _ = out.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tail_stops_at_the_end_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.log");
        std::fs::write(&path, "one\ntwo\nthree\n").unwrap();

        let (at, shown) = show_tail(&path, 2).unwrap();
        assert_eq!(at, 14, "following starts where the file ends");
        assert_eq!(shown, 2);
    }

    #[test]
    fn a_short_log_says_where_the_older_lines_are() {
        let dir = tempfile::tempdir().unwrap();
        let previous = dir.path().join("daemon.log.1");
        std::fs::write(&previous, "older\n").unwrap();

        let note = older_note(3, 200, &previous).expect("the rotated log holds the rest");
        assert!(note.contains("3 lines, not the 200 asked for"));
        assert!(note.contains("daemon.log.1"));
    }

    #[test]
    fn nothing_is_said_when_the_log_answered_in_full() {
        let dir = tempfile::tempdir().unwrap();
        let previous = dir.path().join("daemon.log.1");
        std::fs::write(&previous, "older\n").unwrap();

        assert_eq!(older_note(200, 200, &previous), None);
    }

    #[test]
    fn nothing_is_said_when_the_log_has_never_been_rotated() {
        let dir = tempfile::tempdir().unwrap();

        // A log short of what was asked for is all there has ever been,
        // and saying otherwise would send the user to a file that is not
        // there.
        assert_eq!(older_note(3, 200, &dir.path().join("daemon.log.1")), None);
    }
}
