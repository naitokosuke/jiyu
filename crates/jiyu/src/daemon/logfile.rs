//! The daemon's own log, read back for the control API (#202).
//!
//! launchd opens the file and the daemon's stdout and stderr go into it
//! (`jiyu_platform::service`), so the daemon does not hold a handle to
//! what it writes; it reads the file like anyone else would. What is here
//! is the reading: the end of the file for `GET /v1/log`, and the lines
//! written from now on for `GET /v1/log/follow`. The CLI asks for both
//! over the socket and opens nothing itself (docs/design/README.md,
//! 制御 API).

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

/// How often the file is looked at again while it is being followed.
///
/// Looked at, not watched: launchd owns the file, a log line is not urgent,
/// and looking costs one `stat`.
const POLL: Duration = Duration::from_millis(300);

/// The one previous log, which rotation leaves beside the current one
/// ([`super::rotate`]).
pub fn previous_path(current: &Path) -> PathBuf {
    let mut name = current.as_os_str().to_os_string();
    name.push(".1");
    PathBuf::from(name)
}

/// The last `lines` lines of the file, oldest first, and where the file
/// ended, which is where following it starts. A file that is not there is
/// an empty one: the daemon may not have written yet.
pub fn tail(path: &Path, lines: usize) -> std::io::Result<(Vec<String>, u64)> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok((Vec::new(), 0)),
        Err(err) => return Err(err),
    };
    let mut reader = BufReader::new(file);
    let mut kept: VecDeque<String> = VecDeque::with_capacity(lines.min(4096));
    let mut line = Vec::new();
    let mut at = 0;
    loop {
        line.clear();
        let read = reader.read_until(b'\n', &mut line)?;
        if read == 0 || !line.ends_with(b"\n") {
            break;
        }
        at += read as u64;
        if lines == 0 {
            continue;
        }
        if kept.len() == lines {
            kept.pop_front();
        }
        kept.push_back(text(&line));
    }
    Ok((kept.into(), at))
}

/// The lines written to the file from `from` on, as they appear, for as
/// long as the stream is read.
///
/// Rotation empties the file in place ([`super::rotate`]), so a file that
/// got shorter is the same file started over, and following it means
/// starting again from its beginning.
pub fn follow(path: PathBuf, from: u64) -> ReceiverStream<String> {
    let (tx, rx) = mpsc::channel(64);
    tokio::spawn(feed(path, from, tx));
    ReceiverStream::new(rx)
}

async fn feed(path: PathBuf, from: u64, tx: mpsc::Sender<String>) {
    let mut at = from;
    loop {
        tokio::time::sleep(POLL).await;
        if tx.is_closed() {
            return;
        }
        let Ok(new_lines) = tokio::task::spawn_blocking({
            let path = path.clone();
            move || lines_from(&path, at)
        })
        .await
        else {
            return;
        };
        let Ok((lines, end)) = new_lines else {
            continue;
        };
        at = end;
        for line in lines {
            if tx.send(line).await.is_err() {
                return;
            }
        }
    }
}

fn lines_from(path: &Path, mut at: u64) -> std::io::Result<(Vec<String>, u64)> {
    let file = std::fs::File::open(path)?;
    let end = file.metadata()?.len();
    if end < at {
        at = 0;
    }
    if end == at {
        return Ok((Vec::new(), at));
    }
    let mut reader = BufReader::new(file);
    reader.seek(SeekFrom::Start(at))?;
    let mut lines = Vec::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = reader.read_until(b'\n', &mut line)?;
        if read == 0 || !line.ends_with(b"\n") {
            break;
        }
        at += read as u64;
        lines.push(text(&line));
    }
    Ok((lines, at))
}

fn text(line: &[u8]) -> String {
    String::from_utf8_lossy(line)
        .trim_end_matches(['\n', '\r'])
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_stream::StreamExt;

    #[test]
    fn a_line_still_being_written_is_left_for_when_it_is_whole() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.log");
        std::fs::write(&path, "one\ntw").unwrap();
        let (shown, at) = tail(&path, 2).unwrap();
        assert_eq!(shown, ["one"]);
        assert_eq!(at, 4);

        let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        std::io::Write::write_all(&mut file, b"o\n").unwrap();
        assert_eq!(lines_from(&path, at).unwrap(), (vec!["two".to_owned()], 8));
    }

    #[test]
    fn the_tail_is_the_last_lines_and_where_the_file_ends() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.log");
        std::fs::write(&path, "one\ntwo\nthree\n").unwrap();

        let (lines, at) = tail(&path, 2).unwrap();
        assert_eq!(lines, ["two", "three"]);
        assert_eq!(at, 14, "following starts where the file ends");
        assert_eq!(tail(&path, 0).unwrap().0, Vec::<String>::new());
        assert_eq!(tail(&dir.path().join("none.log"), 2).unwrap(), (Vec::new(), 0));
    }

    #[test]
    fn only_whole_lines_are_read_and_a_shorter_file_is_read_from_its_start() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.log");
        std::fs::write(&path, "one\ntwo\nthr").unwrap();

        let (lines, at) = lines_from(&path, 0).unwrap();
        assert_eq!(lines, ["one", "two"]);
        assert_eq!(at, 8);

        std::fs::write(&path, "new\n").unwrap();
        let (lines, at) = lines_from(&path, 8).unwrap();
        assert_eq!(lines, ["new"]);
        assert_eq!(at, 4);
    }

    #[test]
    fn a_line_that_is_not_utf8_is_read_with_replacement_characters() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.log");
        let bytes = b"one\ncaf\xe9\r\nthree\n";
        std::fs::write(&path, bytes).unwrap();

        let (lines, at) = tail(&path, 10).unwrap();
        assert_eq!(lines, ["one", "caf\u{FFFD}", "three"]);
        assert_eq!(at, bytes.len() as u64);

        let (lines, at) = lines_from(&path, 0).unwrap();
        assert_eq!(lines, ["one", "caf\u{FFFD}", "three"]);
        assert_eq!(at, bytes.len() as u64);
    }

    #[tokio::test]
    async fn following_carries_on_past_a_line_that_is_not_utf8() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.log");
        std::fs::write(&path, "old\n").unwrap();

        let mut lines = follow(path.clone(), 4);
        let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        std::io::Write::write_all(&mut file, b"bad \xff\nafter\n").unwrap();

        assert_eq!(lines.next().await.as_deref(), Some("bad \u{FFFD}"));
        assert_eq!(lines.next().await.as_deref(), Some("after"));
    }

    #[tokio::test]
    async fn following_yields_what_is_written_next() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.log");
        std::fs::write(&path, "old\n").unwrap();

        let mut lines = follow(path.clone(), 4);
        let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        std::io::Write::write_all(&mut file, b"next\nafter\n").unwrap();

        assert_eq!(lines.next().await.as_deref(), Some("next"));
        assert_eq!(lines.next().await.as_deref(), Some("after"));
    }

    #[tokio::test]
    async fn following_ends_once_the_reader_goes_away_though_nothing_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.log");
        std::fs::write(&path, "old\n").unwrap();

        let (tx, rx) = mpsc::channel(64);
        let feeding = tokio::spawn(feed(path, 4, tx));
        drop(rx);
        tokio::time::timeout(POLL * 4, feeding)
            .await
            .expect("the follower stops polling a file nobody reads")
            .unwrap();
    }
}
