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
use std::path::PathBuf;
use std::process::ExitCode;

const LAST_LINES: usize = 200;

pub async fn run(follow: bool, lines: Option<usize>) -> anyhow::Result<ExitCode> {
    let socket = jiyu_platform::paths::control_socket()?;
    let asked = lines.unwrap_or(LAST_LINES);
    let log = match crate::client::log(&socket, asked).await {
        Ok(log) => log,
        Err(err) if err.is::<crate::client::NoAnswer>() => {
            crate::report::error("The daemon is not running, so its log cannot be asked for.");
            eprintln!("{}", crate::silence::Cause::read().say());
            eprintln!(
                "It writes to {} when {} starts it.",
                path()?.display(),
                jiyu_platform::service::MANAGER
            );
            return Ok(ExitCode::FAILURE);
        }
        Err(err) => return Err(err),
    };
    let Some(log_path) = &log.path else {
        crate::report::error(
            "The daemon was started by hand and writes to the terminal it runs in, so there is no log here.",
        );
        return Ok(ExitCode::FAILURE);
    };
    {
        let mut out = std::io::stdout().lock();
        for line in &log.lines {
            let _ = writeln!(out, "{}", plain(line));
        }
        let _ = out.flush();
    }
    if says_nothing_yet(log.lines.len(), asked, follow) {
        eprintln!(
            "Nothing in {log_path} yet: the daemon writes it as it runs, and the one running now has written nothing."
        );
    }
    if let Some(note) = older_note(log.lines.len(), asked, log.previous.as_deref()) {
        eprintln!("{note}");
    }
    if follow {
        crate::client::follow_log(&socket, log.end, |line| {
            println!("{}", plain(&line));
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

pub fn init_tracing(daemon: bool) {
    use tracing_subscriber::util::SubscriberInitExt as _;

    let default = if daemon { "info" } else { "off" };
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default));
    let ansi = colored(
        std::io::IsTerminal::is_terminal(&std::io::stderr()),
        std::env::var_os("NO_COLOR").as_deref(),
    );
    let _ = subscriber(filter, ansi, std::io::stderr).try_init();
}

fn subscriber<W>(
    filter: tracing_subscriber::EnvFilter,
    ansi: bool,
    writer: W,
) -> impl tracing::Subscriber + Send + Sync + 'static
where
    W: for<'w> tracing_subscriber::fmt::MakeWriter<'w> + Send + Sync + 'static,
{
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(ansi)
        .with_writer(writer)
        .finish()
}

fn colored(terminal: bool, no_color: Option<&std::ffi::OsStr>) -> bool {
    terminal && no_color.is_none_or(std::ffi::OsStr::is_empty)
}

fn plain(line: &str) -> std::borrow::Cow<'_, str> {
    if !line.contains('\u{1b}') {
        return std::borrow::Cow::Borrowed(line);
    }
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        if chars.clone().next() == Some('[') {
            chars.next();
            for c in chars.by_ref() {
                if ('\u{40}'..='\u{7e}').contains(&c) {
                    break;
                }
            }
        }
    }
    std::borrow::Cow::Owned(out)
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
    let lines = if shown == 1 { "line" } else { "lines" };
    Some(format!(
        "That is the whole current log: {shown} {lines}, not the {asked} asked for.\n\
         Older lines are in {previous}, until the next rotation replaces it."
    ))
}

fn says_nothing_yet(shown: usize, asked: usize, follow: bool) -> bool {
    shown == 0 && asked > 0 && !follow
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn a_short_log_says_where_the_older_lines_are() {
        let note = older_note(3, 200, Some("/home/a/.local/state/jiyu/daemon.log.1"))
            .expect("the rotated log holds the rest");
        assert!(note.contains("3 lines, not the 200 asked for"));
        assert!(note.contains("daemon.log.1"));
    }

    #[test]
    fn a_log_of_one_line_says_one_line() {
        let note = older_note(1, 200, Some("daemon.log.1")).expect("the rotated log holds the rest");
        assert!(note.contains("1 line, not the 200 asked for"), "{note}");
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

    #[test]
    fn an_empty_log_is_said_only_when_lines_were_asked_for() {
        assert!(says_nothing_yet(0, 200, false));
        assert!(!says_nothing_yet(0, 0, false), "-n 0 asked for no lines");
        assert!(!says_nothing_yet(0, 200, true), "-f goes on to show what comes");
        assert!(!says_nothing_yet(3, 200, false));
    }

    #[derive(Clone, Default)]
    struct Kept(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Kept {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl tracing_subscriber::fmt::MakeWriter<'_> for Kept {
        type Writer = Self;

        fn make_writer(&self) -> Self {
            self.clone()
        }
    }

    pub(crate) fn written_while(f: impl FnOnce()) -> String {
        let kept = Kept::default();
        let ansi = colored(false, None);
        let subscriber = subscriber(tracing_subscriber::EnvFilter::new("info"), ansi, kept.clone());
        tracing::subscriber::with_default(subscriber, f);
        String::from_utf8(kept.0.lock().unwrap().clone()).unwrap()
    }

    #[test]
    fn the_line_written_to_the_log_file_has_no_escape_byte() {
        let written = written_while(|| {
            tracing::warn!(dir = "/a/ca", "created the local CA");
        });
        assert!(written.contains("created the local CA"), "{written}");
        assert!(written.contains("WARN"), "{written}");
        assert!(!written.contains('\u{1b}'), "{written:?}");
    }

    #[test]
    fn color_is_for_a_terminal_that_did_not_turn_it_off() {
        assert!(colored(true, None));
        assert!(colored(true, Some("".as_ref())));
        assert!(!colored(true, Some("1".as_ref())));
        assert!(!colored(false, None));
    }

    #[test]
    fn lines_an_older_daemon_colored_are_shown_plain() {
        let line = "\u{1b}[2m2026-12-22T05:48:17Z\u{1b}[0m \u{1b}[33m WARN\u{1b}[0m \u{1b}[2mjiyu_core::state\u{1b}[0m\u{1b}[2m:\u{1b}[0m stopped";
        assert_eq!(
            plain(line),
            "2026-12-22T05:48:17Z  WARN jiyu_core::state: stopped"
        );
        assert_eq!(plain("already plain"), "already plain");
    }
}
