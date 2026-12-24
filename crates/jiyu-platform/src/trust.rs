//! Registering jiyu's root CA with the OS trust store (ADR 0005).
//!
//! On macOS both checking and registering go through `security`. Checking
//! needs no privileges and runs every time the daemon starts. Registering
//! writes to the System keychain, which only root may do, so it runs through
//! `sudo` and only from `jiyu trust`, right after the user asked. Without
//! root, `security` fails with "`SecCertificateAddToKeychain`: Write
//! permissions error" (seen on macOS 27).

use std::path::Path;
use std::process::Command;

#[derive(Debug, thiserror::Error)]
pub enum TrustError {
    #[error("registering the root CA is not supported on this OS yet; trust {0} by hand")]
    Unsupported(String),
    #[error("running `security` failed: {0}")]
    Spawn(#[from] std::io::Error),
    #[error("`sudo security {0}` did not succeed ({1})")]
    Refused(&'static str, std::process::ExitStatus),
    #[error("`security` printed a \"{0}\" certificate with no SHA-1 fingerprint to delete it by")]
    Unfingerprinted(String),
}

pub const SYSTEM_KEYCHAIN: &str = "/Library/Keychains/System.keychain";

/// Only macOS does. On Linux that is the documented state of the platform
/// rather than a fault, so the answer is asked for before the question is
/// put to the user (requirements: 動作環境).
pub fn is_supported() -> bool {
    cfg!(target_os = "macos")
}

/// Registering and checking have to name the same policy. They did not
/// once, and the cost was silent: the trust setting was granted for TLS
/// alone while the check asked about certificates in general, so a root
/// every browser accepted was reported as one browsers warn about, and
/// `jiyu trust --renew` ended by saying macOS had not trusted the CA it
/// had just trusted.
const POLICY: &str = "ssl";

/// `-l` lets the CA certificate stand in the leaf position; without it,
/// `verify-cert` fails even for roots the system trusts. `-L` keeps it off
/// the network. `-p` has to name [`POLICY`], the same policy the trust
/// setting was granted under: a setting scoped to TLS server certificates
/// does not answer a question asked about certificates in general, and
/// `verify-cert` without a policy of its own answers
/// `CSSMERR_TP_NOT_TRUSTED` for a root that browsers accept perfectly
/// well.
pub fn is_trusted(root: &Path) -> Result<bool, TrustError> {
    if !is_supported() {
        return Ok(false);
    }
    let status = verify_command(root)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()?;
    Ok(status.success())
}

pub fn register(certificate: &[u8]) -> Result<(), TrustError> {
    if !is_supported() {
        return Err(TrustError::Unsupported("jiyu's root CA".to_owned()));
    }
    fed(&mut registration(), certificate, "add-trusted-cert")
}

fn fed(command: &mut Command, input: &[u8], action: &'static str) -> Result<(), TrustError> {
    let status = crate::feed(command, input)?;
    if status.success() {
        Ok(())
    } else {
        Err(TrustError::Refused(action, status))
    }
}

const DELETE: &str = "delete-certificate";

/// Built from the command jiyu runs rather than written out beside it: the
/// two have to stay the same command, and the policy in it has already
/// moved once — a hand-written copy would have gone on telling users to
/// grant a trust no jiyu had asked for since.
pub fn register_command_line(root: &Path) -> String {
    let command = register_command(root);
    let mut line = quoted(&command.get_program().to_string_lossy());
    for arg in command.get_args() {
        line.push(' ');
        line.push_str(&quoted(&arg.to_string_lossy()));
    }
    line
}

fn quoted(word: &str) -> String {
    if word.contains(' ') {
        format!("'{word}'")
    } else {
        word.to_owned()
    }
}

/// The trust setting is keyed on the certificate, so it is removed first;
/// deleting the certificate alone would leave a setting pointing at nothing.
pub fn unregister(common_name: &str) -> Result<(), TrustError> {
    if !is_supported() {
        return Err(TrustError::Unsupported(common_name.to_owned()));
    }
    for (hash, certificate) in found(common_name)? {
        let untrusted = fed(
            &mut untrust_command(),
            format!("{certificate}\n").as_bytes(),
            "remove-trusted-cert",
        );
        removed(untrusted, || {
            let status = delete_command(&hash).status()?;
            if status.success() {
                Ok(())
            } else {
                Err(TrustError::Refused(DELETE, status))
            }
        })?;
    }
    Ok(())
}

fn removed(
    untrusted: Result<(), TrustError>,
    delete: impl FnOnce() -> Result<(), TrustError>,
) -> Result<(), TrustError> {
    match (untrusted, delete()) {
        (_, Ok(())) => Ok(()),
        (Err(err), Err(_)) | (Ok(()), Err(err)) => Err(err),
    }
}

/// There can be several: re-making the CA leaves the old ones behind.
/// Removing by fingerprint takes exactly the certificates that are there,
/// rather than trusting a name to mean one thing.
pub fn installed(common_name: &str) -> Result<Vec<String>, TrustError> {
    Ok(found(common_name)?.into_iter().map(|(hash, _)| hash).collect())
}

fn found(common_name: &str) -> Result<Vec<(String, String)>, TrustError> {
    if !is_supported() {
        return Ok(Vec::new());
    }
    let Ok(output) = find_command(common_name).output() else {
        return Ok(Vec::new());
    };
    named_exactly(&String::from_utf8_lossy(&output.stdout), common_name)
}

fn named_exactly(printed: &str, common_name: &str) -> Result<Vec<(String, String)>, TrustError> {
    fingerprinted(printed)
        .filter(|(_, block)| {
            x509_parser::pem::parse_x509_pem(block.as_bytes()).is_ok_and(|(_, pem)| {
                pem.parse_x509().is_ok_and(|certificate| {
                    let names: Vec<_> = certificate
                        .subject()
                        .iter_common_name()
                        .map(|name| name.as_str().ok())
                        .collect();
                    names == [Some(common_name)]
                })
            })
        })
        .map(|(hash, block)| {
            hash.map(|hash| (hash.to_owned(), block.to_owned()))
                .ok_or_else(|| TrustError::Unfingerprinted(common_name.to_owned()))
        })
        .collect()
}

fn fingerprinted(printed: &str) -> impl Iterator<Item = (Option<&str>, &str)> {
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";
    printed.split_inclusive(END).filter_map(|block| {
        let (before, certificate) = block.split_at(block.find(BEGIN)?);
        let hash = before
            .lines()
            .filter_map(|line| line.trim().strip_prefix("SHA-1 hash:"))
            .next_back()
            .map(str::trim)
            .filter(|hash| !hash.is_empty());
        Some((hash, certificate.trim()))
    })
}

fn registration() -> Command {
    register_command(Path::new(STDIN))
}

const STDIN: &str = "/dev/stdin";

const SYSTEM_ROOTS_KEYCHAIN: &str = "/System/Library/Keychains/SystemRootCertificates.keychain";

/// The keychain search list — the login keychain and the System keychain —
/// is where CAs the user added live, which is why ADR 0009 reads it at all.
/// So each of them is put to the OS's own question instead
/// ([`is_trusted`]), and only what the OS will vouch for as a TLS root is
/// kept. That answer honours a Never Trust set in Keychain Access, which no
/// PEM file can carry.
pub fn system_certificates() -> std::io::Result<String> {
    const BUNDLES: [&str; 3] = [
        "/etc/ssl/certs/ca-certificates.crt",
        "/etc/pki/tls/certs/ca-bundle.crt",
        "/etc/ssl/ca-bundle.pem",
    ];
    if cfg!(target_os = "macos") {
        let dumped = dumped_trust_settings();
        let dumps: Vec<(bool, &str, &str)> = dumped
            .iter()
            .map(|(success, stdout, stderr)| (*success, stdout.as_str(), stderr.as_str()))
            .collect();
        let configured = trust_setting_names(&dumps);
        let system = find_certificates(&[SYSTEM_ROOTS_KEYCHAIN])?;
        let search_list = find_certificates(&[])?;
        let roots: Vec<&str> = certificates(&system).collect();
        let others: Vec<&str> = certificates(&search_list).collect();
        let mut anchors = Anchors::default();
        for root in kept(&roots, &others, configured.as_deref(), trusted_as_tls_root) {
            anchors.add(root);
        }
        for candidate in others {
            if anchors.holds(candidate) || trusted_as_tls_root(candidate) {
                anchors.add(candidate);
            }
        }
        return Ok(anchors.pem);
    }
    for bundle in BUNDLES {
        if let Ok(pem) = std::fs::read_to_string(bundle) {
            return Ok(pem);
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "no system CA bundle found",
    ))
}

pub fn bundle(anchors: &str, extra: &str) -> String {
    let mut bundle = Anchors::default();
    bundle.extend(anchors);
    bundle.extend(extra);
    bundle.pem
}

fn find_certificates(keychains: &[&str]) -> std::io::Result<String> {
    let output = Command::new("/usr/bin/security")
        .args(["find-certificate", "-a", "-p"])
        .args(keychains)
        .output()?;
    if !output.status.success() {
        return Err(std::io::Error::other(format!(
            "`security find-certificate` exited with {}",
            output.status
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn dumped_trust_settings() -> Vec<(bool, String, String)> {
    [&[][..], &["-d"][..]]
        .into_iter()
        .map(|domain| {
            Command::new("/usr/bin/security")
                .arg("dump-trust-settings")
                .args(domain)
                .output()
                .map_or_else(
                    |_| (false, String::new(), String::new()),
                    |output| {
                        (
                            output.status.success(),
                            String::from_utf8_lossy(&output.stdout).into_owned(),
                            String::from_utf8_lossy(&output.stderr).into_owned(),
                        )
                    },
                )
        })
        .collect()
}

fn trust_setting_names<'a>(dumps: &[(bool, &'a str, &'a str)]) -> Option<Vec<&'a str>> {
    let mut names = Vec::new();
    for &(success, stdout, stderr) in dumps {
        let count = stdout.lines().find_map(|line| {
            line.trim()
                .strip_prefix("Number of trusted certs =")?
                .trim()
                .parse::<usize>()
                .ok()
        });
        match count {
            Some(count) if success => {
                let found = configured_names(stdout);
                if found.len() != count {
                    return None;
                }
                names.extend(found);
            }
            None if [stdout, stderr]
                .iter()
                .any(|text| text.contains("No Trust Settings were found")) => {}
            _ => return None,
        }
    }
    Some(names)
}

fn configured_names(dumped: &str) -> Vec<&str> {
    dumped
        .lines()
        .filter_map(|line| {
            let (index, name) = line.trim().strip_prefix("Cert ")?.split_once(':')?;
            index.chars().all(|c| c.is_ascii_digit()).then(|| name.trim())
        })
        .collect()
}

fn kept<'a>(
    roots: &[&'a str],
    others: &[&str],
    names: Option<&[&str]>,
    trusted: impl Fn(&str) -> bool,
) -> Vec<&'a str> {
    let Some(names) = names else {
        return roots.iter().copied().filter(|root| trusted(root)).collect();
    };
    let unmatched = names.iter().any(|name| {
        !roots
            .iter()
            .chain(others)
            .any(|certificate| subject_holds(certificate, &[name]) == Some(true))
    });
    roots
        .iter()
        .copied()
        .filter(|root| (!unmatched && !named_in(root, names)) || trusted(root))
        .collect()
}

fn named_in(certificate: &str, names: &[&str]) -> bool {
    !names.is_empty() && subject_holds(certificate, names).unwrap_or(true)
}

fn subject_holds(certificate: &str, names: &[&str]) -> Option<bool> {
    let (_, pem) = x509_parser::pem::parse_x509_pem(certificate.as_bytes()).ok()?;
    let certificate = pem.parse_x509().ok()?;
    let values = certificate
        .subject()
        .iter_attributes()
        .map(x509_parser::prelude::AttributeTypeAndValue::as_str)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    Some(values.iter().any(|value| names.contains(&value.trim())))
}

fn certificates(text: &str) -> impl Iterator<Item = &str> {
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";
    text.split_inclusive(END)
        .filter_map(|block| Some(&block[block.find(BEGIN)?..]))
        .map(str::trim)
}

/// A bundle being built, with what is in it already.
///
/// jiyu's root was in the bundle twice — once from the System keychain
/// `jiyu trust` registered it in, once appended by the caller — and a
/// duplicate trust anchor is a second thing to remove when it is time to
/// stop trusting one.
#[derive(Default)]
struct Anchors {
    pem: String,
    /// The base64 of each certificate, with the line breaks taken out, so
    /// that the same certificate wrapped differently counts once.
    seen: std::collections::HashSet<String>,
}

impl Anchors {
    fn key(certificate: &str) -> String {
        certificate.chars().filter(|c| !c.is_whitespace()).collect()
    }

    fn holds(&self, certificate: &str) -> bool {
        self.seen.contains(&Self::key(certificate))
    }

    fn add(&mut self, certificate: &str) {
        if self.seen.insert(Self::key(certificate)) {
            self.pem.push_str(certificate);
            self.pem.push('\n');
        }
    }

    fn extend(&mut self, text: &str) {
        for certificate in certificates(text) {
            self.add(certificate);
        }
    }
}

fn trusted_as_tls_root(certificate: &str) -> bool {
    candidate_file(certificate).is_ok_and(|file| is_trusted(file.path()).unwrap_or(false))
}

fn candidate_file(certificate: &str) -> std::io::Result<tempfile::NamedTempFile> {
    use std::io::Write as _;
    let mut file = tempfile::Builder::new()
        .prefix("jiyu-candidate-")
        .suffix(".pem")
        .tempfile()?;
    file.write_all(certificate.as_bytes())?;
    file.flush()?;
    Ok(file)
}

fn verify_command(root: &Path) -> Command {
    let mut command = Command::new("/usr/bin/security");
    command
        .arg("verify-cert")
        .arg("-c")
        .arg(root)
        .args(["-l", "-L", "-q", "-p", POLICY]);
    command
}

fn register_command(root: &Path) -> Command {
    let mut command = Command::new("/usr/bin/sudo");
    command
        .arg("/usr/bin/security")
        .arg("add-trusted-cert")
        // The policy keeps the trust to what jiyu is for: TLS server
        // certificates. Without it macOS records no policy at all, which
        // means every one of them — S/MIME, client authentication, code
        // signing — for every user of the machine.
        .args(["-d", "-r", "trustRoot", "-p", POLICY, "-k", SYSTEM_KEYCHAIN])
        .arg(root);
    command
}

fn untrust_command() -> Command {
    let mut command = Command::new("/usr/bin/sudo");
    command
        .arg("/usr/bin/security")
        .arg("remove-trusted-cert")
        .arg("-d")
        .arg(STDIN);
    command
}

/// `-t` takes the trust settings with the certificate, for the case where
/// the certificate file was already gone when this ran.
fn delete_command(hash: &str) -> Command {
    let mut command = Command::new("/usr/bin/sudo");
    command
        .arg("/usr/bin/security")
        .arg(DELETE)
        .args(["-Z", hash, "-t"])
        .arg(SYSTEM_KEYCHAIN);
    command
}

fn find_command(common_name: &str) -> Command {
    let mut command = Command::new("/usr/bin/security");
    command
        .arg("find-certificate")
        .args(["-a", "-c", common_name, "-Z", "-p"])
        .arg(SYSTEM_KEYCHAIN);
    command
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args;

    #[test]
    fn takes_the_trust_setting_out_before_the_certificate() {
        let untrust = untrust_command();
        assert_eq!(untrust.get_program(), "/usr/bin/sudo");
        assert_eq!(
            args(&untrust),
            ["/usr/bin/security", "remove-trusted-cert", "-d", "/dev/stdin"]
        );

        // By fingerprint, not by name: a name can stand for several
        // certificates, and after the CA is re-made it does.
        let delete = delete_command("BA1C9A11B01516E6990E8EB0CFBDADB83424822E");
        assert_eq!(delete.get_program(), "/usr/bin/sudo");
        assert_eq!(
            args(&delete),
            [
                "/usr/bin/security",
                "delete-certificate",
                "-Z",
                "BA1C9A11B01516E6990E8EB0CFBDADB83424822E",
                "-t",
                "/Library/Keychains/System.keychain"
            ]
        );
    }

    #[test]
    fn trusts_the_root_for_tls_servers_only() {
        let command = register_command(Path::new("/data/ca/root.pem"));
        let args = args(&command);
        let policy = args.iter().position(|a| a == "-p").expect("a policy is named");
        assert_eq!(args[policy + 1], "ssl");
    }

    #[test]
    fn the_check_asks_about_the_policy_the_registration_granted() {
        let root = Path::new("/data/ca/root.pem");
        let named = |command: &Command| {
            let args = args(command);
            let at = args.iter().position(|a| a == "-p").expect("a policy is named");
            args[at + 1].clone()
        };
        assert_eq!(named(&verify_command(root)), named(&register_command(root)));
    }

    #[test]
    fn takes_only_the_certificates_named_exactly_so() {
        assert_eq!(
            find_command("jiyu Local Root CA").get_program(),
            "/usr/bin/security"
        );
        let ours = include_str!("../testdata/ours.pem");
        let longer = include_str!("../testdata/longer.pem");
        let inside = include_str!("../testdata/inside.pem");
        let printed = format!(
            "SHA-256 hash: 01\nSHA-1 hash: 0A\n{longer}SHA-256 hash: 02\nSHA-1 hash: 0B\n{ours}\
             SHA-1 hash: 0C\n{inside}SHA-1 hash: 0D\n{ours}{longer}"
        );
        let found = named_exactly(&printed, "jiyu Local Root CA").unwrap();
        let hashes: Vec<_> = found.iter().map(|(hash, _)| hash.as_str()).collect();
        assert_eq!(hashes, ["0B", "0D"]);
        assert!(found.iter().all(|(_, block)| block == ours.trim()));
        assert!(named_exactly(&printed, "jiyu Local Root").unwrap().is_empty());
    }

    #[test]
    fn a_root_printed_without_its_fingerprint_is_an_error_rather_than_nothing_to_delete() {
        let ours = include_str!("../testdata/ours.pem");
        for printed in [
            ours.to_owned(),
            format!("SHA-1 hash: 0B\n{ours}SHA-1 hash: \n{ours}"),
        ] {
            assert!(
                matches!(
                    named_exactly(&printed, "jiyu Local Root CA"),
                    Err(TrustError::Unfingerprinted(name)) if name == "jiyu Local Root CA"
                ),
                "{printed}"
            );
        }
    }

    #[test]
    fn a_certificate_of_another_name_without_a_fingerprint_is_not_an_error() {
        let longer = include_str!("../testdata/longer.pem");
        assert!(named_exactly(longer, "jiyu Local Root CA").unwrap().is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "reads this machine's keychains"]
    fn the_fingerprint_is_the_one_security_deletes_by() {
        let output = Command::new("/usr/bin/security")
            .args(["find-certificate", "-c", "ISRG Root X1", "-Z", "-p"])
            .arg(SYSTEM_ROOTS_KEYCHAIN)
            .output()
            .unwrap();
        let printed = String::from_utf8_lossy(&output.stdout);
        let hash = printed
            .lines()
            .find_map(|line| line.trim().strip_prefix("SHA-1 hash:"))
            .unwrap()
            .trim()
            .to_owned();
        let found: Vec<_> = named_exactly(&printed, "ISRG Root X1")
            .unwrap()
            .into_iter()
            .map(|(hash, _)| hash)
            .collect();
        assert_eq!(found, [hash]);
    }

    #[test]
    fn the_checked_root_reaches_security_on_a_pipe_rather_than_in_a_file() {
        let args = crate::args(&registration());
        assert!(args.contains(&"add-trusted-cert".to_owned()), "{args:?}");
        assert_eq!(args.last().map(String::as_str), Some(STDIN));
    }

    #[test]
    fn the_untrusted_root_reaches_security_on_a_pipe_rather_than_in_a_file() {
        let args = crate::args(&untrust_command());
        assert!(args.contains(&"remove-trusted-cert".to_owned()), "{args:?}");
        assert_eq!(args.last().map(String::as_str), Some(STDIN));
        assert!(
            !args.iter().any(|arg| Path::new(arg)
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("pem"))),
            "{args:?}"
        );
    }

    #[test]
    fn a_certificate_left_without_trust_settings_is_still_deleted_and_the_first_refusal_is_named() {
        use std::os::unix::process::ExitStatusExt;
        let refused = |step| {
            Err(TrustError::Refused(
                step,
                std::process::ExitStatus::from_raw(1 << 8),
            ))
        };
        let mut deleted = false;
        assert!(
            removed(refused("remove-trusted-cert"), || {
                deleted = true;
                Ok(())
            })
            .is_ok()
        );
        assert!(
            deleted,
            "a certificate with no trust settings left is still deleted"
        );
        assert!(matches!(
            removed(refused("remove-trusted-cert"), || refused(DELETE)),
            Err(TrustError::Refused("remove-trusted-cert", _))
        ));
        assert!(matches!(
            removed(Ok(()), || refused(DELETE)),
            Err(TrustError::Refused(DELETE, _))
        ));
        assert!(removed(Ok(()), || Ok(())).is_ok());
    }

    #[test]
    fn a_step_that_exits_non_zero_is_refused_and_named() {
        let mut failing = Command::new("/bin/sh");
        failing.args(["-c", "cat > /dev/null; exit 3"]);
        let err = fed(&mut failing, b"certificate\n", "remove-trusted-cert").unwrap_err();
        assert!(
            matches!(err, TrustError::Refused("remove-trusted-cert", status) if status.code() == Some(3))
        );
        assert!(
            err.to_string().contains("`sudo security remove-trusted-cert`"),
            "{err}"
        );
        let mut passing = Command::new("/bin/sh");
        passing.args(["-c", "cat > /dev/null"]);
        assert!(fed(&mut passing, b"certificate\n", "remove-trusted-cert").is_ok());
    }

    #[test]
    fn verifies_the_root_as_its_own_leaf_without_the_network() {
        let command = verify_command(Path::new("/data/ca/root.pem"));
        assert_eq!(command.get_program(), "/usr/bin/security");
        assert_eq!(
            args(&command),
            [
                "verify-cert",
                "-c",
                "/data/ca/root.pem",
                "-l",
                "-L",
                "-q",
                "-p",
                "ssl"
            ]
        );
    }

    #[test]
    fn registers_as_a_trusted_root_in_the_system_keychain_as_root() {
        let command = register_command(Path::new("/data/ca/root.pem"));
        assert_eq!(command.get_program(), "/usr/bin/sudo");
        assert_eq!(
            args(&command),
            [
                "/usr/bin/security",
                "add-trusted-cert",
                "-d",
                "-r",
                "trustRoot",
                "-p",
                "ssl",
                "-k",
                "/Library/Keychains/System.keychain",
                "/data/ca/root.pem"
            ]
        );
    }

    #[test]
    fn the_line_offered_by_hand_is_the_command_jiyu_runs() {
        let root = Path::new("/data/ca/root.pem");
        let mut expected = vec!["/usr/bin/sudo".to_owned()];
        expected.extend(args(&register_command(root)));
        assert_eq!(register_command_line(root), expected.join(" "));

        // `~/Library/Application Support` is the data directory on a Mac,
        // and a user name with a space in it puts another one in the path.
        let spaced = Path::new("/Users/ada byron/Library/Application Support/jiyu/ca/root.pem");
        let line = register_command_line(spaced);
        assert!(
            line.ends_with("'/Users/ada byron/Library/Application Support/jiyu/ca/root.pem'"),
            "{line}"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_root_the_system_trusts_for_the_web_is_not_what_this_check_asks_about() {
        // Exporting a built-in root is read-only and needs no privileges.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("isrg.pem");
        let output = Command::new("/usr/bin/security")
            .args(["find-certificate", "-c", "ISRG Root X1", "-p"])
            .arg(SYSTEM_ROOTS_KEYCHAIN)
            .output()
            .unwrap();
        std::fs::write(&path, output.stdout).unwrap();
        assert!(!is_trusted(&path).unwrap());
    }

    const ONE: &str = "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----";
    const TWO: &str = "-----BEGIN CERTIFICATE-----\nBBBB\n-----END CERTIFICATE-----";

    #[test]
    fn the_blocks_are_read_whatever_surrounds_them() {
        let text = format!("label \"x\"\n{ONE}\n\n{TWO}\ntrailing noise\n");
        assert_eq!(certificates(&text).collect::<Vec<_>>(), [ONE, TWO]);
        assert_eq!(certificates("").count(), 0);
        assert_eq!(certificates("nothing here\n").count(), 0);
    }

    const DUMPED: &str = "SecTrustSettingsCopyCertificates: No Trust Settings were found.\n\
        \n\
        Number of trusted certs = 2\n\
        Cert 0: jiyu Local Root CA\n   \
        Number of trust settings : 1\n   \
        Trust Setting 0:\n      \
        Policy OID            : SSL\n\
        Cert 1: Not the jiyu Local Root CA\n   \
        Number of trust settings : 0\n";

    #[test]
    fn the_certificates_with_trust_settings_are_read_by_name() {
        assert_eq!(
            configured_names(DUMPED),
            ["jiyu Local Root CA", "Not the jiyu Local Root CA"]
        );
        assert!(
            configured_names("SecTrustSettingsCopyCertificates: No Trust Settings were found.\n").is_empty()
        );
        assert!(configured_names("").is_empty());
        assert!(configured_names("Certificate: x\nCert x: y\n").is_empty());
    }

    #[test]
    fn only_a_system_root_with_trust_settings_is_put_to_the_os() {
        let ours = include_str!("../testdata/ours.pem");
        let inside = include_str!("../testdata/inside.pem");
        let longer = include_str!("../testdata/longer.pem");
        assert!(named_in(ours, &["jiyu Local Root CA"]));
        assert!(named_in(inside, &configured_names(DUMPED)));
        assert!(!named_in(longer, &configured_names(DUMPED)));
        assert!(!named_in(ours, &[]));
        assert!(!named_in(ours, &["jiyu Local Root"]));
    }

    #[test]
    fn a_system_root_that_cannot_be_read_is_put_to_the_os_rather_than_kept() {
        assert!(named_in(ONE, &["jiyu Local Root CA"]));
        assert!(!named_in(ONE, &[]));
    }

    #[test]
    fn a_root_without_trust_settings_is_kept_without_asking_and_a_named_one_follows_the_os() {
        let ours = include_str!("../testdata/ours.pem");
        let longer = include_str!("../testdata/longer.pem");
        let names = ["jiyu Local Root CA"];
        let asked = std::cell::RefCell::new(Vec::new());
        let refuse = |root: &str| {
            asked.borrow_mut().push(root.to_owned());
            false
        };
        assert_eq!(kept(&[ours, longer], &[], Some(&names[..]), refuse), [longer]);
        assert_eq!(*asked.borrow(), [ours]);
        assert_eq!(
            kept(&[ours, longer], &[], Some(&names[..]), |_| true),
            [ours, longer]
        );
        assert_eq!(kept(&[ours, longer], &[], Some(&[]), |_| false), [ours, longer]);
    }

    #[test]
    fn a_trust_setting_that_names_no_certificate_puts_every_root_to_the_os() {
        let ours = include_str!("../testdata/ours.pem");
        let inside = include_str!("../testdata/inside.pem");
        let longer = include_str!("../testdata/longer.pem");
        let names = ["jiyu Local Root CA", "Bj\u{f6}rk Root"];
        assert!(kept(&[ours, longer], &[], Some(&names[..]), |_| false).is_empty());
        assert_eq!(
            kept(&[ours, longer], &[], Some(&names[..]), |root| root == longer),
            [longer]
        );
        assert!(kept(&[ONE, longer], &[], Some(&["jiyu Local Root CA"]), |_| false).is_empty());
        assert_eq!(
            kept(
                &[longer],
                &[ours, inside],
                Some(configured_names(DUMPED).as_slice()),
                |_| false
            ),
            [longer]
        );
    }

    const NO_SETTINGS: (bool, &str, &str) = (
        false,
        "",
        "SecTrustSettingsCopyCertificates: No Trust Settings were found.\n",
    );

    const ADMIN: (bool, &str, &str) = (
        true,
        "Number of trusted certs = 1\nCert 0: jiyu Local Root CA\n   Number of trust settings : 1\n",
        "",
    );

    fn asked_with_unknown_settings() -> Vec<String> {
        let ours = include_str!("../testdata/ours.pem");
        let longer = include_str!("../testdata/longer.pem");
        let asked = std::cell::RefCell::new(Vec::new());
        let refuse = |root: &str| {
            asked.borrow_mut().push(root.to_owned());
            false
        };
        assert!(kept(&[ours, longer], &[], None, refuse).is_empty());
        assert_eq!(kept(&[ours, longer], &[], None, |root| root == longer), [longer]);
        asked.into_inner()
    }

    #[test]
    fn a_failed_dump_puts_every_root_to_the_os() {
        let failed = (
            false,
            "",
            "SecTrustSettingsCopyCertificates: An error occurred.\n",
        );
        assert_eq!(trust_setting_names(&[failed, NO_SETTINGS]), None);
        assert_eq!(trust_setting_names(&[NO_SETTINGS, (false, "", "")]), None);
        assert_eq!(trust_setting_names(&[(false, ADMIN.1, ""), NO_SETTINGS]), None);
        assert_eq!(
            asked_with_unknown_settings(),
            [
                include_str!("../testdata/ours.pem"),
                include_str!("../testdata/longer.pem")
            ]
        );
    }

    #[test]
    fn no_trust_settings_keeps_every_root_without_asking() {
        let ours = include_str!("../testdata/ours.pem");
        let longer = include_str!("../testdata/longer.pem");
        assert_eq!(trust_setting_names(&[NO_SETTINGS, NO_SETTINGS]), Some(vec![]));
        assert_eq!(
            trust_setting_names(&[NO_SETTINGS, ADMIN]),
            Some(vec!["jiyu Local Root CA"])
        );
        let names = trust_setting_names(&[NO_SETTINGS, NO_SETTINGS]);
        assert_eq!(
            kept(&[ours, longer], &[], names.as_deref(), |_| panic!("asked")),
            [ours, longer]
        );
    }

    #[test]
    fn the_user_and_admin_trust_settings_are_both_read() {
        let user = (
            true,
            "Number of trusted certs = 1\nCert 0: Bj\u{f6}rk Root\n   Number of trust settings : 1\n",
            "",
        );
        assert_eq!(
            trust_setting_names(&[user, ADMIN]),
            Some(vec!["Bj\u{f6}rk Root", "jiyu Local Root CA"])
        );
    }

    #[test]
    fn no_trust_settings_is_recognised_on_stdout_too() {
        let on_stdout = (false, NO_SETTINGS.2, "");
        assert_eq!(
            trust_setting_names(&[on_stdout, ADMIN]),
            Some(vec!["jiyu Local Root CA"])
        );
    }

    #[test]
    fn a_subject_padded_with_spaces_still_matches_its_trust_setting() {
        let padded = include_str!("../testdata/padded.pem");
        let names = ["jiyu Local Root CA"];
        assert_eq!(subject_holds(padded, &names), Some(true));
        assert!(named_in(padded, &names));
    }

    #[test]
    fn a_dump_that_cannot_be_parsed_puts_every_root_to_the_os() {
        let renamed = (
            true,
            "Number of trusted certs = 1\nCertificate 0 = jiyu Local Root CA\n",
            "",
        );
        let reworded = (true, "Trusted certificates: 1\nCert 0: jiyu Local Root CA\n", "");
        assert_eq!(trust_setting_names(&[NO_SETTINGS, renamed]), None);
        assert_eq!(trust_setting_names(&[NO_SETTINGS, reworded]), None);
        assert_eq!(trust_setting_names(&[NO_SETTINGS, (true, "", "")]), None);
        assert_eq!(asked_with_unknown_settings().len(), 2);
    }

    #[test]
    fn an_unreadable_subject_is_put_to_the_os_despite_a_same_named_certificate() {
        let bmp = include_str!("../testdata/bmp.pem");
        let ours = include_str!("../testdata/ours.pem");
        let names = ["jiyu Local Root CA"];
        assert_eq!(subject_holds(bmp, &names), None);
        assert!(named_in(bmp, &names));
        assert!(!named_in(bmp, &[]));
        assert!(kept(&[bmp], &[ours], Some(&names[..]), |_| false).is_empty());
        assert_eq!(kept(&[bmp], &[ours], Some(&[]), |_| false), [bmp]);
    }

    #[test]
    fn the_same_certificate_counts_once_however_it_is_wrapped() {
        let mut anchors = Anchors::default();
        anchors.extend(&format!("{ONE}\n{TWO}\n"));
        assert!(anchors.holds(ONE));
        // The same bytes, rewrapped: `security` and jiyu's own PEM writer
        // do not have to agree on line length for this to be one anchor.
        anchors.add("-----BEGIN CERTIFICATE-----\nAA\nAA\n-----END CERTIFICATE-----");
        assert_eq!(anchors.pem.matches("BEGIN CERTIFICATE").count(), 2);
        assert_eq!(anchors.pem, format!("{ONE}\n{TWO}\n"));
        assert!(!anchors.holds("-----BEGIN CERTIFICATE-----\nCCCC\n-----END CERTIFICATE-----"));
    }

    #[test]
    fn jiyus_root_is_in_the_bundle_once_whether_the_os_knows_it_or_not() {
        assert_eq!(bundle(TWO, ONE), format!("{TWO}\n{ONE}\n"));
        assert_eq!(bundle(&format!("{TWO}\n{ONE}\n"), ONE), format!("{TWO}\n{ONE}\n"));
        assert_eq!(bundle("", ONE), format!("{ONE}\n"));
    }

    #[test]
    fn each_candidate_gets_its_own_file_which_is_gone_after_the_check() {
        let one = candidate_file(ONE).unwrap();
        let two = candidate_file(TWO).unwrap();
        assert_ne!(one.path(), two.path());
        assert_eq!(std::fs::read_to_string(one.path()).unwrap(), ONE);
        assert_eq!(std::fs::read_to_string(two.path()).unwrap(), TWO);
        let (first, second) = (one.path().to_owned(), two.path().to_owned());
        drop(one);
        assert!(!first.exists());
        assert!(second.exists());
        drop(two);
        assert!(!second.exists());
    }

    #[test]
    fn concurrent_candidates_do_not_see_each_other() {
        let handles: Vec<_> = (0..16)
            .map(|n| {
                std::thread::spawn(move || {
                    let certificate =
                        format!("-----BEGIN CERTIFICATE-----\n{n:04}\n-----END CERTIFICATE-----");
                    let mut paths = Vec::new();
                    for _ in 0..50 {
                        let file = candidate_file(&certificate).unwrap();
                        assert_eq!(std::fs::read_to_string(file.path()).unwrap(), certificate);
                        paths.push(file.path().to_owned());
                    }
                    paths
                })
            })
            .collect();
        let paths: Vec<_> = handles
            .into_iter()
            .flat_map(|handle| handle.join().unwrap())
            .collect();
        assert!(paths.iter().all(|path| !path.exists()));
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "reads this machine's keychains"]
    fn concurrent_checks_agree_on_the_bundle() {
        let alone = system_certificates().unwrap();
        let handles: Vec<_> = (0..4)
            .map(|_| std::thread::spawn(|| system_certificates().unwrap()))
            .collect();
        for handle in handles {
            assert_eq!(handle.join().unwrap(), alone);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "reads this machine's keychains"]
    #[allow(clippy::print_stdout, reason = "the counts are what the test is for")]
    fn nothing_the_os_refuses_as_a_tls_root_reaches_the_bundle() {
        let store = find_certificates(&[SYSTEM_ROOTS_KEYCHAIN]).unwrap();
        let search = find_certificates(&[]).unwrap();
        let bundle = system_certificates().unwrap();
        let count = |pem: &str| certificates(pem).count();
        println!(
            "Apple's store {}, search list {}, bundle {}",
            count(&store),
            count(&search),
            count(&bundle)
        );
        let mut anchors = Anchors::default();
        anchors.extend(&bundle);
        assert_eq!(count(&anchors.pem), count(&bundle), "the bundle has duplicates");
        let mut store_anchors = Anchors::default();
        store_anchors.extend(&store);
        for candidate in certificates(&search).filter(|c| !store_anchors.holds(c)) {
            assert_eq!(
                anchors.holds(candidate),
                trusted_as_tls_root(candidate),
                "the bundle and the OS disagree about a certificate in the search list"
            );
        }
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::*;

    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";

    fn pem() -> impl Strategy<Value = String> {
        "[A-Za-z0-9+/=]{1,40}".prop_map(|body| format!("{BEGIN}\n{body}\n{END}"))
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

        #[test]
        fn every_certificate_is_found_whatever_surrounds_it(
            blocks in prop::collection::vec(("[a-z :\n]{0,12}", pem()), 0..4),
            tail in "[a-z :\n]{0,12}",
        ) {
            let text: String = blocks
                .iter()
                .flat_map(|(before, pem)| [before.as_str(), pem.as_str()])
                .chain([tail.as_str()])
                .collect();
            let found: Vec<&str> = certificates(&text).collect();
            let written: Vec<&str> = blocks.iter().map(|(_, pem)| pem.as_str()).collect();
            prop_assert_eq!(found, written);
        }

        #[test]
        fn a_certificate_is_in_a_bundle_once_however_often_it_is_added(
            blocks in prop::collection::vec(pem(), 0..4),
        ) {
            let text = blocks.join("\n");
            let mut once = Anchors::default();
            once.extend(&text);
            let mut twice = Anchors::default();
            twice.extend(&text);
            twice.extend(&text.replace('\n', "\r\n"));
            prop_assert_eq!(once.pem, twice.pem);
        }

        #[test]
        fn any_keychain_output_gives_only_blocks_that_begin_as_certificates(
            text in "(\\PC|\\n|-----BEGIN CERTIFICATE-----|-----END CERTIFICATE-----){0,40}",
        ) {
            for certificate in certificates(&text) {
                prop_assert!(certificate.starts_with(BEGIN));
            }
        }
    }
}
