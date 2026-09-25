//! Where the local CA lives, shared by the daemon and the CLI, and what
//! came of asking the OS to trust it.

use std::path::{Path, PathBuf};

use jiyu_platform::trust::{self, TrustError};

use crate::daemon::state::TLD;

pub fn dir() -> anyhow::Result<PathBuf> {
    Ok(jiyu_platform::paths::data_dir()?.join("ca"))
}

/// Creates the CA in `dir` if there is none. Creating it needs no
/// privileges; trusting it is `jiyu trust`'s job.
pub fn ensure(dir: &Path) -> anyhow::Result<()> {
    if !jiyu_pki::ca::exists(dir) {
        jiyu_pki::ca::generate(dir, &[TLD])?;
        tracing::info!(dir = %dir.display(), "created the local CA");
    }
    Ok(())
}

/// What came of asking the OS to trust jiyu's root CA.
///
/// Registering is the one step of the setup whose answer can come from
/// something other than the user — a cancelled authorization dialog, a
/// mistyped sudo password, a profile on a managed Mac, an OS with no trust
/// store at all — and none of those answers is a reason to stop: jiyu
/// assigns and serves the URL either way, and an untrusted CA costs a
/// browser warning, not a URL (requirements: HTTPS と証明書, 縮退と修復).
///
/// So the answer is a value to report and carry on from rather than an
/// error to leave through. The refusals are kept apart because they call
/// for different sentences, and because a test can make each of them
/// without writing to the System keychain — which is the only way the real
/// ones are reachable, and which no test may do (#186).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trusted {
    /// The OS reports the root as trusted.
    Yes,
    /// The OS took the change and still does not report the root as
    /// trusted, which is what a trust setting written under another policy
    /// looks like.
    NotYet,
    /// This OS has no trust store jiyu knows how to register with. The
    /// documented state of Linux, not a fault (requirements: 動作環境).
    Unsupported,
    /// The OS said no.
    Refused(String),
    /// `sudo` or `security` could not be run at all.
    Unavailable(String),
}

impl Trusted {
    pub fn is_trusted(&self) -> bool {
        *self == Trusted::Yes
    }

    /// Whether asking the OS once more is worth the user's time.
    ///
    /// Only a refusal. `sudo` has spent its three password attempts by the
    /// time it exits, so a password typed wrong ends the step with the user
    /// still sitting there, and one more dialog is the whole remedy.
    /// Nothing else here has one: a profile that forbids the System
    /// keychain forbids it again, an OS without a trust store does not grow
    /// one, and a `security` that cannot be run will not run.
    pub fn worth_asking_again(&self) -> bool {
        matches!(self, Trusted::Refused(_))
    }

    /// How it went, and why where the reason is not in what the OS said.
    ///
    /// This is printed before the user is asked whether to try again, so a
    /// refusal names what could have caused it here rather than in the
    /// advice that follows the answer.
    pub fn said(&self) -> String {
        match self {
            Trusted::Yes => "✓ jiyu's root CA is trusted.".to_owned(),
            Trusted::NotYet => {
                "! macOS took the change but does not report the CA as trusted yet.".to_owned()
            }
            // Not "!": nothing went wrong here. This OS never had this to
            // offer, and saying it as a failure would be reporting the
            // platform as broken (requirements: 動作環境).
            Trusted::Unsupported => {
                "- This OS has no trust store jiyu can register with, so its root CA stays untrusted."
                    .to_owned()
            }
            // Three different noes arrive as one exit status — a dialog
            // answered with Cancel, a password typed wrong, a profile that
            // decides what the System keychain holds — and they do not have
            // the same way out, so the line names them rather than deciding
            // which it was.
            Trusted::Refused(err) => format!(
                "! The OS did not trust jiyu's root CA: {err}.\n  \
                 A cancelled dialog or a password typed wrong ends here, and so does a Mac whose \
                 MDM profile decides what the System keychain holds — there only your \
                 administrator can add it."
            ),
            Trusted::Unavailable(err) => {
                format!("! jiyu could not ask the OS to trust its root CA: {err}.")
            }
        }
    }
}

/// Asks the OS to trust the root certificate at `root`, and then asks it
/// whether it does.
///
/// Both questions, because `security` exiting zero is not the same as the
/// root being trusted: the policy the setting was granted under decides
/// that, and a setting granted under another one leaves this at
/// [`Trusted::NotYet`].
pub fn register(root: &Path) -> Trusted {
    outcome(trust::register(root), || {
        // A `security` that cannot be answered is one that does not trust
        // the root, and it is about to be said in words either way.
        trust::is_trusted(root).unwrap_or(false)
    })
}

fn outcome(registered: Result<(), TrustError>, trusted: impl FnOnce() -> bool) -> Trusted {
    match registered {
        Ok(()) if trusted() => Trusted::Yes,
        Ok(()) => Trusted::NotYet,
        Err(TrustError::Unsupported(_)) => Trusted::Unsupported,
        Err(err @ TrustError::Refused(_)) => Trusted::Refused(err.to_string()),
        Err(err @ TrustError::Spawn(_)) => Trusted::Unavailable(err.to_string()),
    }
}

/// What is said after [`Trusted::said`]: what still works, and how to trust
/// the root by hand.
///
/// Empty for a root the OS trusts. For every other answer both halves are
/// said, because a user who reads only that the registration failed has no
/// way to know that the rest of jiyu is theirs, and no way to the trust
/// they asked for (requirements: HTTPS と証明書).
pub fn advice(outcome: &Trusted, root: &Path) -> String {
    // No URLs to promise here, and no keychain to send anyone to: this is
    // Linux, where jiyu assigns no URL at all (requirements: 動作環境).
    match outcome {
        Trusted::Yes => return String::new(),
        Trusted::Unsupported => {
            return format!(
                "  Take {} to the clients that need it by hand; nothing else in jiyu waits on this.\n",
                root.display()
            );
        }
        Trusted::NotYet | Trusted::Refused(_) | Trusted::Unavailable(_) => {}
    }
    format!(
        "  jiyu still works: dev servers get their URLs and HTTPS, and browsers reach them \
         through a warning.\n{}\n",
        indented(&manual_steps(root))
    )
}

/// [`Trusted::said`] and [`advice`] together, for the callers that have
/// nothing to put between them.
pub fn report(outcome: &Trusted, root: &Path) -> String {
    format!("{}\n{}", outcome.said(), advice(outcome, root))
}

/// Trusting the root without jiyu, for the user whose keychain refused it
/// (requirements: 失敗した場合は手で登録する手順を示す, 縮退と修復).
///
/// `jiyu trust` comes first because it is the same question again, and a
/// dialog answered by mistake or a password typed wrong is the common case.
/// The command below it is the one jiyu runs, for a Mac where the user's
/// own `sudo` is the part that says no; Keychain Access is the route left
/// on a Mac where no `sudo` will do it. Three lines, because this is a
/// terminal: the parts `jiyu doctor` cannot do for the user are handed over
/// the way the client stores' `certutil` line already is (ADR 0014).
pub fn manual_steps(root: &Path) -> String {
    format!(
        "`jiyu trust` asks the OS again; by hand, run\n  {}\nor, in Keychain Access, \
         File > Import Items into the System keychain, then open the certificate and set \
         Trust > \"Secure Sockets Layer (SSL)\" to \"Always Trust\"",
        trust::register_command_line(root)
    )
}

fn indented(lines: &str) -> String {
    lines
        .lines()
        .map(|line| format!("  {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::ExitStatusExt as _;
    use std::process::ExitStatus;

    use super::*;

    const ROOT: &str = "/data/ca/root.pem";

    fn refused() -> Trusted {
        outcome(Err(TrustError::Refused(ExitStatus::from_raw(1 << 8))), || false)
    }

    /// The three ways `trust::register` says no, each turned into the answer
    /// the setup carries on from. None of them is reachable for real without
    /// writing to the System keychain, so this is where they are made.
    #[test]
    fn every_refusal_becomes_an_answer_rather_than_an_error() {
        assert_eq!(
            outcome(Err(TrustError::Unsupported(ROOT.to_owned())), || false),
            Trusted::Unsupported
        );
        let spawn = outcome(
            Err(TrustError::Spawn(std::io::Error::from(
                std::io::ErrorKind::NotFound,
            ))),
            || false,
        );
        assert!(matches!(spawn, Trusted::Unavailable(_)), "{spawn:?}");
        assert!(matches!(refused(), Trusted::Refused(_)));

        // An exit status of zero is not trust: the check under the policy
        // jiyu granted decides, and a setting granted under another one
        // leaves the root untrusted with nothing having failed.
        assert_eq!(outcome(Ok(()), || true), Trusted::Yes);
        assert_eq!(outcome(Ok(()), || false), Trusted::NotYet);
        assert!(!Trusted::NotYet.is_trusted());
    }

    /// A password typed wrong is the one of these the user can undo on the
    /// spot; the rest would only put the same dialog up again.
    #[test]
    fn only_a_refusal_is_worth_asking_the_os_twice() {
        assert!(refused().worth_asking_again());
        for outcome in [
            Trusted::Unsupported,
            Trusted::NotYet,
            Trusted::Unavailable("no such file".to_owned()),
            Trusted::Yes,
        ] {
            assert!(!outcome.worth_asking_again(), "{outcome:?}");
        }
    }

    /// Every answer but "trusted" leaves a user who has to do it by hand,
    /// and the requirement is that they are told how. The path has to be in
    /// it: the certificate is somewhere under the data directory that
    /// nobody types from memory.
    #[test]
    fn every_untrusted_answer_carries_the_way_to_do_it_by_hand() {
        let root = Path::new(ROOT);
        for outcome in [
            Trusted::NotYet,
            Trusted::Unavailable("no such file".to_owned()),
            refused(),
        ] {
            let said = report(&outcome, root);
            assert!(said.contains(ROOT), "{said}");
            assert!(said.contains("jiyu trust"), "{said}");
            assert!(said.contains("add-trusted-cert"), "{said}");
            assert!(said.contains("Keychain Access"), "{said}");
            // What still works, not only what failed: the URL is there
            // whether or not the keychain took the CA.
            assert!(said.contains("jiyu still works"), "{said}");
        }

        // Nothing to hand over for a root the OS trusts.
        assert_eq!(advice(&Trusted::Yes, root), "");

        // A refusal is not flattened into the others: the exit status hides
        // which no it was, and the managed Mac is the one the user cannot
        // answer themselves.
        let said = report(&refused(), root);
        assert!(said.contains("MDM"), "{said}");
        assert!(!report(&Trusted::NotYet, root).contains("MDM"));
    }

    /// Linux has no keychain to send anyone to, and no URLs to promise
    /// either. What it must not do is read as something that went wrong.
    #[test]
    fn an_os_without_a_trust_store_does_not_read_as_a_failure() {
        let said = report(&Trusted::Unsupported, Path::new(ROOT));
        assert!(!said.contains('!'), "{said}");
        assert!(!said.contains("sudo"), "{said}");
        assert!(!said.contains("Keychain Access"), "{said}");
        assert!(said.contains(ROOT), "{said}");
    }

    /// `jiyu doctor` indents everything under a finding's first line by two
    /// spaces, and prints the detail as it is given. A step that is one
    /// command has to survive that as one command.
    #[test]
    fn the_steps_are_lines_a_report_can_indent() {
        let steps = manual_steps(Path::new(ROOT));
        assert_eq!(steps.lines().count(), 3);
        let command = steps.lines().nth(1).expect("the command is on its own line");
        assert!(
            command.trim().starts_with("/usr/bin/sudo /usr/bin/security"),
            "{command}"
        );
        assert!(command.trim().ends_with(ROOT), "{command}");
    }
}
