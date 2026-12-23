//! Where the local CA lives, shared by the daemon and the CLI, and what
//! came of asking the OS to trust it.

use std::path::{Path, PathBuf};

use jiyu_platform::trust::{self, TrustError};

use jiyu_pki::root::TrustableRoot;

use crate::tld::Tld;

pub fn dir() -> anyhow::Result<PathBuf> {
    Ok(jiyu_platform::paths::data_dir()?.join("ca"))
}

pub fn ensure(dir: &Path, tld: Tld) -> anyhow::Result<()> {
    if jiyu_pki::ca::generate(dir, &[tld.as_str()])? {
        tracing::info!(dir = %dir.display(), %tld, "created the local CA");
    }
    Ok(())
}

/// The CA of the names shared on the local network (ADR 0034), which only
/// other devices trust.
pub fn network_dir() -> anyhow::Result<PathBuf> {
    Ok(jiyu_platform::paths::data_dir()?.join("network-ca"))
}

pub fn ensure_network(dir: &Path) -> anyhow::Result<()> {
    if jiyu_pki::ca::generate_network(dir)? {
        tracing::info!(dir = %dir.display(), "created the CA for the local network");
    }
    Ok(())
}

/// A new CA for `tld` in place of the one in `dir`, with the old root taken
/// out of the trust store first when `untrust_old`.
pub fn replace(dir: &Path, tld: Tld, untrust_old: bool) -> anyhow::Result<()> {
    if untrust_old
        && !trust::installed(jiyu_pki::ca::ROOT_NAME)
            .map_err(|err| old_root_kept(&err))?
            .is_empty()
    {
        trust::unregister(jiyu_pki::ca::ROOT_NAME).map_err(|err| old_root_kept(&err))?;
    }
    jiyu_pki::ca::renew(dir, &[tld.as_str()])?;
    tracing::info!(dir = %dir.display(), %tld, "made the local CA again");
    Ok(())
}

fn old_root_kept(err: &TrustError) -> anyhow::Error {
    anyhow::anyhow!("removing the old CA from the trust store failed: {err}")
}

/// Registering is the one step of the setup whose answer can come from
/// something other than the user — a cancelled authorization dialog, a
/// mistyped sudo password, a profile on a managed Mac, an OS with no trust
/// store at all — and none of those answers is a reason to stop: jiyu
/// assigns and serves the URL either way, and an untrusted CA costs a
/// browser warning, not a URL (requirements: HTTPS と証明書, 縮退と修復).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trusted {
    Yes,
    NotYet,
    Unsupported,
    Refused(String),
    Unavailable(String),
    Rejected(String),
}

impl Trusted {
    pub fn is_trusted(&self) -> bool {
        *self == Trusted::Yes
    }

    /// Only a refusal. `sudo` has spent its three password attempts by the
    /// time it exits, so a password typed wrong ends the step with the user
    /// still sitting there, and one more dialog is the whole remedy.
    pub fn worth_asking_again(&self) -> bool {
        matches!(self, Trusted::Refused(_))
    }

    pub fn said(&self) -> String {
        match self {
            Trusted::Yes => "✓ jiyu's root CA is trusted.".to_owned(),
            Trusted::NotYet => {
                "! macOS took the change but does not report the CA as trusted yet.".to_owned()
            }
            Trusted::Unsupported => {
                "- This OS has no trust store jiyu can register with, so its root CA stays untrusted."
                    .to_owned()
            }
            Trusted::Refused(err) => format!(
                "! The OS did not trust jiyu's root CA: {err}.\n  \
                 A cancelled dialog or a password typed wrong ends here, and so does a Mac whose \
                 MDM profile decides what the System keychain holds — there only your \
                 administrator can add it."
            ),
            Trusted::Unavailable(err) => {
                format!("! jiyu could not ask the OS to trust its root CA: {err}.")
            }
            Trusted::Rejected(err) => format!(
                "! jiyu did not ask the OS to trust the root CA on disk, because it is not the \
                 one jiyu made: {err}."
            ),
        }
    }
}

/// Both questions, because `security` exiting zero is not the same as the
/// root being trusted: the policy the setting was granted under decides
/// that, and a setting granted under another one leaves this at
/// [`Trusted::NotYet`].
pub fn register(checked: &TrustableRoot, root: &Path) -> Trusted {
    outcome(trust::register(checked.pem().as_bytes()), || {
        trust::is_trusted(root).unwrap_or(false)
    })
}

pub fn checked(dir: &Path, tld: Tld) -> Result<TrustableRoot, Trusted> {
    jiyu_pki::root::trustable(dir, &[tld.as_str()]).map_err(|err| Trusted::Rejected(err.to_string()))
}

fn outcome(registered: Result<(), TrustError>, trusted: impl FnOnce() -> bool) -> Trusted {
    match registered {
        Ok(()) if trusted() => Trusted::Yes,
        Ok(()) => Trusted::NotYet,
        Err(TrustError::Unsupported(_)) => Trusted::Unsupported,
        Err(err @ TrustError::Refused(..)) => Trusted::Refused(err.to_string()),
        Err(err @ (TrustError::Spawn(_) | TrustError::Unfingerprinted(_))) => {
            Trusted::Unavailable(err.to_string())
        }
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
        Trusted::Rejected(_) => {
            return format!(
                "  Nothing was added to the System keychain. `jiyu trust --renew` makes a new CA \
                 in {} that vouches only for jiyu's own names, and trusts it.\n",
                root.parent().unwrap_or(root).display()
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

/// What `jiyu untrust` says, and whether it did what it was asked.
pub fn untrust(
    installed: Result<usize, TrustError>,
    unregister: impl FnOnce() -> Result<(), TrustError>,
) -> (String, bool) {
    match installed {
        Ok(0) => {
            return (
                "- No trust store holds jiyu's root CA; nothing to untrust.".to_owned(),
                true,
            );
        }
        Err(err) => return (removal_failed(&err), false),
        Ok(_) => {}
    }
    match unregister() {
        Ok(()) => (
            "✓ jiyu's root CA is out of the System keychain.\n  \
             URLs and HTTPS keep working, and browsers reach them through a warning; \
             `jiyu trust` trusts it again."
                .to_owned(),
            true,
        ),
        Err(err) => (removal_failed(&err), false),
    }
}

pub fn removal_failed(err: &TrustError) -> String {
    format!(
        "! Removing it failed: {err}\n  \
         Keychain Access can remove \"{}\" from the System keychain by hand.",
        jiyu_pki::ca::ROOT_NAME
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
        outcome(
            Err(TrustError::Refused(
                "add-trusted-cert",
                ExitStatus::from_raw(1 << 8),
            )),
            || false,
        )
    }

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

        assert_eq!(advice(&Trusted::Yes, root), "");

        // A refusal is not flattened into the others: the exit status hides
        // which no it was, and the managed Mac is the one the user cannot
        // answer themselves.
        let said = report(&refused(), root);
        assert!(said.contains("MDM"), "{said}");
        assert!(!report(&Trusted::NotYet, root).contains("MDM"));
    }

    #[test]
    fn a_root_jiyu_did_not_make_is_never_offered_for_trust_by_hand() {
        let dir = tempfile::tempdir().unwrap();
        jiyu_pki::ca::generate(dir.path(), &["localhost"]).unwrap();
        let checked = checked(dir.path(), Tld::LOCALHOST).unwrap();
        assert_eq!(
            checked.scope().said(),
            "names under .localhost and for the loopback addresses"
        );

        let rejected = checked_for(dir.path(), "test").unwrap_err();
        assert!(matches!(rejected, Trusted::Rejected(_)), "{rejected:?}");
        assert!(!rejected.is_trusted());
        assert!(!rejected.worth_asking_again());
        let said = report(&rejected, Path::new(ROOT));
        assert!(said.contains("not the one jiyu made"), "{said}");
        assert!(said.contains("jiyu trust --renew"), "{said}");
        assert!(!said.contains("add-trusted-cert"), "{said}");
        assert!(!said.contains("Keychain Access"), "{said}");
    }

    fn checked_for(dir: &Path, tld: &str) -> Result<TrustableRoot, Trusted> {
        checked(dir, tld.parse().unwrap())
    }

    #[test]
    fn an_os_without_a_trust_store_does_not_read_as_a_failure() {
        let said = report(&Trusted::Unsupported, Path::new(ROOT));
        assert!(!said.contains('!'), "{said}");
        assert!(!said.contains("sudo"), "{said}");
        assert!(!said.contains("Keychain Access"), "{said}");
        assert!(said.contains(ROOT), "{said}");
    }

    #[test]
    fn untrusting_takes_out_what_is_there_and_says_how_to_trust_again() {
        let mut asked = 0;
        let (said, done) = untrust(Ok(2), || {
            asked += 1;
            Ok(())
        });
        assert!(done && asked == 1, "{said}");
        assert!(said.contains("jiyu trust"), "{said}");
        assert!(said.contains("keep working"), "{said}");

        let (said, done) = untrust(Ok(0), || panic!("nothing is there to take out"));
        assert!(done, "{said}");
        assert!(said.contains("nothing to untrust"), "{said}");

        let (said, done) = untrust(Ok(1), || {
            Err(TrustError::Refused(
                "delete-certificate",
                ExitStatus::from_raw(1 << 8),
            ))
        });
        assert!(!done, "{said}");
        assert!(said.contains("Keychain Access"), "{said}");
    }

    #[test]
    fn untrusting_fails_without_asking_sudo_when_a_root_has_no_fingerprint() {
        let unread = TrustError::Unfingerprinted(jiyu_pki::ca::ROOT_NAME.to_owned());
        let (said, done) = untrust(Err(unread), || panic!("nothing can be deleted"));
        assert!(!done, "{said}");
        assert!(said.contains("SHA-1 fingerprint"), "{said}");
        assert!(said.contains("Keychain Access"), "{said}");
    }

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
