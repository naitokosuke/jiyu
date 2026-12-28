//! Why the daemon is not answering, for the commands a user meets that
//! through (requirements: 常駐と管理).
//!
//!
//! The states are told apart by the three things that can be read while the
//! daemon is silent, because each of them has a different way back: the
//! record of starts the daemon leaves behind ([`crate::daemon::starts`]),
//! whether launchd was ever given its job, and whether launchd holds it now.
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
    Declined,
    /// The job is on disk and launchd is not holding it. This is the failure
    /// the requirement names in so many words (自動起動の故障).
    NotLoaded,
    /// launchd holds the job and nothing answers all the same: the daemon is
    /// between two lives, or wedged in a way nothing here can name.
    LoadedAndSilent,
}

impl Cause {
    pub fn read() -> Self {
        // A home directory jiyu cannot find is not a plist that is missing,
        // so the question moves on to launchd rather than claiming an answer.
        let installed = std::env::home_dir().is_none_or(|home| service::definition_path(&home).exists());
        let installed = match (installed, autostart_declined()) {
            (true, _) => Installed::Yes,
            (false, true) => Installed::Declined,
            (false, false) => Installed::Never,
        };
        cause(starts::recorded(), installed, service::is_loaded)
    }

    pub fn say(self) -> String {
        match self {
            // The count and the span, because "three starts in 20 seconds"
            // is what tells a crash loop from a machine that was asleep, and
            // the log because the panic that explains it is only there (#80).
            Self::CrashLoop(crashing) => format!(
                "The daemon started {} times in {} and {} has stopped restarting it; \
                 `jiyu logs` has what it wrote before each. `jiyu doctor --fix` starts it again.",
                crashing.starts,
                starts::seconds(crashing.within),
                service::MANAGER,
            ),
            Self::NeverInstalled => NOT_SET_UP.to_owned(),
            Self::Declined => format!(
                "You turned down starting jiyu at login in `jiyu init`, so nothing starts the daemon, \
                 and without {} jiyu has no ports 80 and 443 to give out URLs on. \
                 `jiyu doctor --fix` turns it on.",
                service::MANAGER,
            ),
            Self::NotLoaded => format!(
                "The daemon is stopped: it is registered to start at login and {manager} is not \
                 holding the job, as after `jiyu daemon stop`. It starts at your next login, or now \
                 with `jiyu daemon start`. If you did not stop it, `jiyu doctor --fix` hands it to \
                 {manager} again.",
                manager = service::MANAGER,
            ),
            Self::LoadedAndSilent => format!(
                "{} holds the daemon's job and nothing answers on the socket, so the daemon is \
                 either starting now or has just stopped. `jiyu doctor --fix` puts one back if it \
                 stays silent.",
                service::MANAGER,
            ),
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
    let socket = err
        .chain()
        .find_map(|link| link.downcast_ref::<crate::client::NoAnswer>())
        .map(|no_answer| no_answer.socket().display().to_string());
    match socket {
        Some(socket) => {
            let cause = cause().say();
            err.context(format!("No jiyu daemon answers at {socket}. {cause}"))
        }
        None => err,
    }
}

/// Which of the states the machine is in, from the answers to the three
/// questions.
///
/// `loaded` is a function and not a `bool` because it is the expensive
/// question — it runs `launchctl` — and the two answers before it settle
/// the matter often enough to be worth asking in this order: a crash loop
/// and an unfinished `jiyu init` are both read from the filesystem.
fn cause(crashing: Option<Crashing>, installed: Installed, loaded: impl FnOnce() -> bool) -> Cause {
    match (crashing, installed) {
        // Asked first, and only of a daemon that does not answer: one that
        // answers is running whatever it did before. The record outlives the
        // daemon that wrote it and is cleared by the next deliberate start.
        (Some(crashing), _) => Cause::CrashLoop(crashing),
        (None, Installed::Never) => Cause::NeverInstalled,
        (None, Installed::Declined) => Cause::Declined,
        (None, Installed::Yes) if loaded() => Cause::LoadedAndSilent,
        (None, Installed::Yes) => Cause::NotLoaded,
    }
}

pub const NOT_SET_UP: &str =
    "jiyu is not set up on this machine yet. Run `jiyu init`; it asks before each step.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Installed {
    Yes,
    Declined,
    Never,
}

fn autostart_declined() -> bool {
    crate::choices::Choices::load().is_ok_and(|c| c.declined.contains(&jiyu_core::health::Item::Autostart))
}

pub fn never_set_up() -> bool {
    std::env::home_dir().is_some_and(|home| !service::definition_path(&home).exists())
        && !autostart_declined()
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

    fn causes() -> [Cause; 5] {
        [
            cause(Some(crashing()), Installed::Yes, || unreachable!()),
            cause(None, Installed::Never, || unreachable!()),
            cause(None, Installed::Declined, || unreachable!()),
            cause(None, Installed::Yes, || false),
            cause(None, Installed::Yes, || true),
        ]
    }

    #[test]
    fn the_service_manager_this_os_has_is_the_one_named() {
        for cause in [
            Cause::CrashLoop(crashing()),
            Cause::Declined,
            Cause::NotLoaded,
            Cause::LoadedAndSilent,
        ] {
            let said = cause.say();
            assert!(said.contains(service::MANAGER), "{said}");
            assert_eq!(said.contains("launchd"), !cfg!(target_os = "linux"), "{said}");
        }
        assert_eq!(
            service::MANAGER,
            if cfg!(target_os = "linux") {
                "systemd"
            } else {
                "launchd"
            }
        );
    }

    #[test]
    fn each_state_of_the_machine_has_its_own_sentence() {
        assert_eq!(
            causes(),
            [
                Cause::CrashLoop(crashing()),
                Cause::NeverInstalled,
                Cause::Declined,
                Cause::NotLoaded,
                Cause::LoadedAndSilent,
            ]
        );
        let said: Vec<String> = causes().iter().copied().map(Cause::say).collect();
        for (i, sentence) in said.iter().enumerate() {
            let next = if causes()[i] == Cause::NeverInstalled {
                "`jiyu init`"
            } else {
                "`jiyu doctor --fix`"
            };
            assert!(sentence.contains(next), "{sentence}");
            assert!(
                !said[..i].contains(sentence),
                "two states with one answer is the bug: {sentence}"
            );
        }
    }

    #[test]
    fn a_machine_never_set_up_is_sent_to_init_alone() {
        let said = Cause::NeverInstalled.say();
        assert!(said.contains("`jiyu init`"), "{said}");
        assert!(!said.contains("doctor"), "{said}");
    }

    #[test]
    fn a_declined_start_at_login_says_it_gives_no_urls() {
        let said = Cause::Declined.say();
        assert!(said.contains("turned down"), "{said}");
        assert!(said.contains("no ports 80 and 443"), "{said}");
        assert!(!said.contains("daemon run"), "{said}");
    }

    #[test]
    fn a_daemon_stopped_on_purpose_is_said_to_start_again_as_the_stop_said() {
        let said = Cause::NotLoaded.say();
        assert!(said.contains("next login"), "{said}");
        assert!(said.contains("`jiyu daemon start`"), "{said}");
        assert!(!said.contains("nothing starts it"), "{said}");
    }

    #[test]
    fn the_crash_loop_says_how_often_and_where_the_reason_is() {
        let said = Cause::CrashLoop(crashing()).say();
        assert!(said.contains("3 times in 20 seconds"), "{said}");
        assert!(said.contains("`jiyu logs`"), "{said}");
        // Not the answer that sends the user in a circle (#110).
        assert!(!said.contains("`jiyu daemon start`"), "{said}");
    }

    #[test]
    fn the_socket_and_the_cause_are_said_in_one_message() {
        let socket = std::path::Path::new("/Users/a/.local/state/jiyu/run/jiyu.sock");
        let no_answer =
            crate::client::NoAnswer::new(socket, std::io::Error::from(std::io::ErrorKind::NotFound));
        let err = explained_by(anyhow::Error::new(no_answer), || Cause::NeverInstalled);
        let said = crate::report::said(&err);
        let path = said.find("run/jiyu.sock").expect("the socket is named");
        let cause = said.find("not set up on this machine").expect("the cause");
        assert!(path < cause, "{said}");
        assert!(said.ends_with(NOT_SET_UP), "{said}");
        assert!(!said.contains("entity not found"), "{said}");
        assert!(
            format!("{err:?}").contains("entity not found"),
            "the OS's own words stay in the chain for JIYU_DEBUG"
        );
    }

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

    #[test]
    fn launchd_is_asked_only_when_the_files_have_not_answered() {
        let asked = Cell::new(0);
        let ask = || {
            asked.set(asked.get() + 1);
            true
        };
        cause(Some(crashing()), Installed::Yes, ask);
        cause(None, Installed::Never, ask);
        cause(None, Installed::Declined, ask);
        assert_eq!(asked.get(), 0, "a crash loop and a missing plist cost no process");
        cause(None, Installed::Yes, ask);
        assert_eq!(asked.get(), 1);
    }
}
