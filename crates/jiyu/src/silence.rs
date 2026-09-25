//! Why the daemon is not answering, for the commands a user meets that
//! through (requirements: 常駐と管理).
//!
//! `jiyu ls`, `jiyu url` and `jiyu watch` are the three the requirements
//! call 日常的に使う, so a daemon that is down is met through one of them
//! and never through `jiyu doctor`: nobody runs that on a hunch. They used
//! to answer with one sentence whatever was wrong — `is it running? jiyu
//! doctor tells` — which asks the user the question they ran the command to
//! have answered, and points at the command that reports rather than the
//! one that repairs (#188).
//!
//! The states are told apart by the three things that can be read while the
//! daemon is silent, because each of them has a different way back: the
//! record of starts the daemon leaves behind ([`crate::daemon::starts`]),
//! whether launchd was ever given its job, and whether launchd holds it now.
//! `jiyu doctor` reads the same three ([`crate::doctor::checks::diagnose`])
//! and then goes on to open the keychain, run `security`, and make five HTTP
//! clients connect; none of that belongs on the error path of a command an
//! agent runs in a loop.
//!
//! What this costs, in the order the questions are asked: one read of
//! `starts.json`, one stat of the plist (under 0.1 ms), and — only when
//! neither of those has answered — one `launchctl print`, 3.7 ms as the
//! median of seven runs on this M-series Mac with the job loaded. Nothing
//! runs at all on the path where the daemon answered, or where it answered
//! something unwelcome ([`explained`]).

use jiyu_platform::service;

use crate::daemon::starts::{self, Crashing};

/// What is keeping the daemon from answering, as far as it can be told
/// without asking the daemon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    /// It died three times in a minute, so it stopped asking to be started
    /// and launchd is no longer starting it ([`starts`]).
    CrashLoop(Crashing),
    /// launchd was never given the job: `jiyu init` was not finished here,
    /// which is where a failed CA trust registration leaves a machine (#186).
    NeverInstalled,
    /// The job is on disk and launchd is not holding it. This is the failure
    /// the requirement names in so many words (自動起動の故障).
    NotLoaded,
    /// launchd holds the job and nothing answers all the same: the daemon is
    /// between two lives, or wedged in a way nothing here can name.
    LoadedAndSilent,
}

impl Cause {
    /// What the machine looks like now.
    pub fn read() -> Self {
        // A home directory jiyu cannot find is not a plist that is missing,
        // so the question moves on to launchd rather than claiming an answer.
        let installed = std::env::home_dir().is_none_or(|home| service::plist_path(&home).exists());
        cause(starts::recorded(), installed, service::is_loaded)
    }

    /// The cause and the way back, in the one line a command prints.
    pub fn say(self) -> String {
        match self {
            // The count and the span, because "three starts in 20 seconds"
            // is what tells a crash loop from a machine that was asleep, and
            // the log because the panic that explains it is only there (#80).
            Self::CrashLoop(crashing) => format!(
                "The daemon started {} times in {} and launchd has stopped restarting it; \
                 `jiyu logs` has what it wrote before each. `jiyu doctor --fix` starts it again.",
                crashing.starts,
                starts::seconds(crashing.within),
            ),
            Self::NeverInstalled => "jiyu is not set up to start the daemon at login, so nothing \
                                     has started one here. `jiyu doctor --fix` sets it up."
                .to_owned(),
            Self::NotLoaded => "The daemon is registered to start at login and launchd is not \
                                holding the job, so nothing starts it. `jiyu doctor --fix` hands \
                                it to launchd again."
                .to_owned(),
            Self::LoadedAndSilent => "launchd holds the daemon's job and nothing answers on the \
                                      socket, so the daemon is either starting now or has just \
                                      stopped. `jiyu doctor --fix` puts one back if it stays silent."
                .to_owned(),
        }
    }
}

/// The same error with the cause above it, when the error is the control
/// socket not answering and not a daemon that answered something unwelcome.
///
/// A daemon one version out speaks a control API this jiyu does not, and
/// says so; telling that user their `LaunchAgent` is missing would be a
/// second wrong answer on top of the one #188 is about.
pub fn explained(err: anyhow::Error) -> anyhow::Error {
    explained_by(err, Cause::read)
}

/// The cause is passed in so that the tests can see which errors ask for one
/// at all, without reading the machine they run on.
fn explained_by(err: anyhow::Error, cause: impl FnOnce() -> Cause) -> anyhow::Error {
    let unanswered =
        |link: &(dyn std::error::Error + 'static)| link.downcast_ref::<crate::client::NoAnswer>().is_some();
    if err.chain().any(unanswered) {
        // Above the socket path rather than in place of it: the path is what
        // there is to go on for what none of the four states covers — a
        // socket that exists and refuses, or one over the 103 bytes
        // `sun_path` holds (`jiyu_platform::paths`).
        return err.context(cause().say());
    }
    err
}

/// Which of the states the machine is in, from the answers to the three
/// questions.
///
/// `loaded` is a function and not a `bool` because it is the expensive
/// question — it runs `launchctl` — and the two answers before it settle
/// the matter often enough to be worth asking in this order: a crash loop
/// and an unfinished `jiyu init` are both read from the filesystem.
fn cause(crashing: Option<Crashing>, installed: bool, loaded: impl FnOnce() -> bool) -> Cause {
    match (crashing, installed) {
        // Asked first, and only of a daemon that does not answer: one that
        // answers is running whatever it did before. The record outlives the
        // daemon that wrote it and is cleared by the next deliberate start.
        (Some(crashing), _) => Cause::CrashLoop(crashing),
        (None, false) => Cause::NeverInstalled,
        (None, true) if loaded() => Cause::LoadedAndSilent,
        (None, true) => Cause::NotLoaded,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    fn crashing() -> Crashing {
        Crashing {
            starts: 3,
            within: 20,
            last: 1_000,
        }
    }

    /// Nothing here reads the machine it runs on: the three answers are
    /// passed in. A test that asked this Mac for its own `LaunchAgent`
    /// would say something else on the CI's Linux, which is how #162 broke
    /// there.
    fn causes() -> [Cause; 4] {
        [
            cause(Some(crashing()), true, || unreachable!()),
            cause(None, false, || unreachable!()),
            cause(None, true, || false),
            cause(None, true, || true),
        ]
    }

    /// The bug: one sentence for three states with three different ways
    /// back, so two of every three users were sent the wrong way (#188).
    #[test]
    fn each_state_of_the_machine_has_its_own_sentence() {
        assert_eq!(
            causes(),
            [
                Cause::CrashLoop(crashing()),
                Cause::NeverInstalled,
                Cause::NotLoaded,
                Cause::LoadedAndSilent,
            ]
        );
        let said: Vec<String> = causes().iter().copied().map(Cause::say).collect();
        for (i, sentence) in said.iter().enumerate() {
            assert!(
                sentence.contains("`jiyu doctor --fix`"),
                "the requirement asks every one of them to point there: {sentence}"
            );
            assert!(
                !said[..i].contains(sentence),
                "two states with one answer is the bug: {sentence}"
            );
        }
    }

    /// The crash loop is the state a user has least to go on with, so its
    /// sentence carries how often it happened and where the panic is.
    #[test]
    fn the_crash_loop_says_how_often_and_where_the_reason_is() {
        let said = Cause::CrashLoop(crashing()).say();
        assert!(said.contains("3 times in 20 seconds"), "{said}");
        assert!(said.contains("`jiyu logs`"), "{said}");
        // Not the answer that sends the user in a circle (#110).
        assert!(!said.contains("`jiyu daemon start`"), "{said}");
    }

    /// What the user reads: the cause first, and the socket the command
    /// could not reach under it, because the path is all there is for a
    /// failure none of the four states covers.
    #[test]
    fn the_cause_is_said_above_the_socket_that_did_not_answer() {
        let socket = std::path::Path::new("/Users/a/.local/state/jiyu/run/jiyu.sock");
        let no_answer =
            crate::client::NoAnswer::new(socket, std::io::Error::from(std::io::ErrorKind::NotFound));
        let said = format!(
            "{:?}",
            explained_by(anyhow::Error::new(no_answer), || Cause::NeverInstalled)
        );
        let cause = said.find("not set up to start the daemon").expect("the cause");
        let path = said.find("run/jiyu.sock").expect("the socket is kept");
        assert!(cause < path, "the answer comes before the path: {said}");
        assert!(
            said.contains("entity not found"),
            "and the OS's own words: {said}"
        );
    }

    /// A daemon one version out answers, and says so. Telling that user
    /// their `LaunchAgent` is missing would be a second wrong answer on top
    /// of the one #188 is about — and would spend a `launchctl print` to
    /// arrive at it.
    #[test]
    fn a_daemon_that_answered_something_unwelcome_is_left_as_it_is() {
        let answered = anyhow::anyhow!("the jiyu daemon answered 404 to /v1/servers");
        // Read as a prefix, not compared whole: anyhow puts a backtrace after
        // it wherever `RUST_BACKTRACE` is set, as it is on the CI.
        let said = format!("{:?}", explained_by(answered, || unreachable!()));
        assert!(
            said.starts_with("the jiyu daemon answered 404 to /v1/servers"),
            "{said}"
        );
        assert!(!said.contains("jiyu doctor --fix"), "{said}");
    }

    /// The order the questions are asked in is the whole of what keeps this
    /// off `launchctl` on the two states the filesystem already answers.
    #[test]
    fn launchd_is_asked_only_when_the_files_have_not_answered() {
        let asked = Cell::new(0);
        let ask = || {
            asked.set(asked.get() + 1);
            true
        };
        cause(Some(crashing()), true, ask);
        cause(None, false, ask);
        assert_eq!(asked.get(), 0, "a crash loop and a missing plist cost no process");
        cause(None, true, ask);
        assert_eq!(asked.get(), 1);
    }
}
