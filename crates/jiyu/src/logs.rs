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
        eprintln!("The daemon writes it as it runs; `jiyu doctor` says whether it is running.");
        return Ok(ExitCode::FAILURE);
    }
    let from = show_tail(&path, lines.unwrap_or(LAST_LINES))?;
    if follow {
        follow_from(&path, from).await?;
    }
    Ok(ExitCode::SUCCESS)
}

/// Where the daemon's output goes.
pub fn path() -> anyhow::Result<PathBuf> {
    Ok(jiyu_platform::paths::state_dir()?.join("daemon.log"))
}

/// Prints the last `lines` lines and returns where the file ended, so that
/// following it starts from there rather than repeating them.
fn show_tail(path: &Path, lines: usize) -> anyhow::Result<u64> {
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
    let mut out = std::io::stdout().lock();
    for line in kept {
        let _ = out.write_all(line.as_bytes());
    }
    let _ = out.flush();
    Ok(at)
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
            // The file was replaced: start from its beginning.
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

        let at = show_tail(&path, 2).unwrap();
        assert_eq!(at, 14, "following starts where the file ends");
    }
}
