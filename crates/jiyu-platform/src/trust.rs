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
    #[error("`sudo security add-trusted-cert` did not succeed ({0})")]
    Refused(std::process::ExitStatus),
}

/// The System keychain, where admin trust settings apply to every user and
/// every app on the machine.
pub const SYSTEM_KEYCHAIN: &str = "/Library/Keychains/System.keychain";

/// Whether this OS has a trust store jiyu knows how to register with.
///
/// Only macOS does. On Linux that is the documented state of the platform
/// rather than a fault, so the answer is asked for before the question is
/// put to the user (requirements: 動作環境).
pub fn is_supported() -> bool {
    cfg!(target_os = "macos")
}

/// What jiyu's root is trusted for, and the only thing it is asked about.
///
/// Registering and checking have to name the same policy. They did not
/// once, and the cost was silent: the trust setting was granted for TLS
/// alone while the check asked about certificates in general, so a root
/// every browser accepted was reported as one browsers warn about, and
/// `jiyu trust --renew` ended by saying macOS had not trusted the CA it
/// had just trusted.
const POLICY: &str = "ssl";

/// Whether the OS trusts the root certificate at `root` for what jiyu
/// uses it for.
///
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
    // `-q` does not cover everything `security` has to say under a policy:
    // it still reports on certificate transparency, on both streams. Only
    // the exit status is wanted here, and `jiyu doctor` writes its own
    // report to the terminal the command would print over.
    let status = verify_command(root)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()?;
    Ok(status.success())
}

/// Adds the root certificate at `root` to the System keychain as a trusted
/// root. `sudo` asks for the password on the terminal, so the command
/// inherits it; macOS may also show its own confirmation dialog.
pub fn register(root: &Path) -> Result<(), TrustError> {
    if !is_supported() {
        return Err(TrustError::Unsupported(root.display().to_string()));
    }
    let status = register_command(root).status()?;
    if status.success() {
        Ok(())
    } else {
        Err(TrustError::Refused(status))
    }
}

/// The registration as a line the user can run themselves, for when jiyu's
/// own attempt was refused (requirements: 失敗した場合は手で登録する手順を示す).
///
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

/// A word the user can paste. The certificate lives under the data
/// directory, which on a Mac whose user name has a space in it has one too.
fn quoted(word: &str) -> String {
    if word.contains(' ') {
        format!("'{word}'")
    } else {
        word.to_owned()
    }
}

/// Takes the root certificate at `root` back out of the System keychain,
/// with the trust setting that was added beside it.
///
/// The trust setting is keyed on the certificate, so it is removed first;
/// deleting the certificate alone would leave a setting pointing at nothing.
/// Both steps succeed when there is nothing to remove, so an uninstall after
/// a partial install still finishes.
pub fn unregister(root: Option<&Path>, common_name: &str) -> Result<(), TrustError> {
    if !is_supported() {
        return Err(TrustError::Unsupported(common_name.to_owned()));
    }
    // With the certificate to hand, the trust setting goes first: it is
    // keyed on the certificate. Without it — the file was removed before
    // the keychain was — the certificates still go.
    if let Some(root) = root.filter(|root| root.exists()) {
        untrust_command(root).status()?;
    }
    for hash in installed(common_name) {
        let status = delete_command(&hash).status()?;
        if !status.success() {
            return Err(TrustError::Refused(status));
        }
    }
    Ok(())
}

/// The fingerprint of every certificate in the System keychain named
/// `common_name`.
///
/// There can be several: re-making the CA leaves the old ones behind.
/// Removing by fingerprint takes exactly the certificates that are there,
/// rather than trusting a name to mean one thing.
pub fn installed(common_name: &str) -> Vec<String> {
    if !is_supported() {
        return Vec::new();
    }
    let Ok(output) = find_command(common_name).output() else {
        return Vec::new();
    };
    // Which stream `security` prints the fingerprints on has moved between
    // releases, so both are read.
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    text.lines()
        .filter_map(|line| line.trim().strip_prefix("SHA-1 hash:"))
        .map(|hash| hash.trim().to_owned())
        .collect()
}

/// Apple's own store of TLS roots, the one `Security` treats as trusted
/// without any setting having to say so.
const SYSTEM_ROOTS_KEYCHAIN: &str = "/System/Library/Keychains/SystemRootCertificates.keychain";

/// The certificates the OS trusts as a TLS root, as PEM, for runtimes whose
/// CA variable replaces their default store (ADR 0009).
///
/// On Linux, the distribution's bundle. On macOS there are two sources and
/// they are not asked the same question.
///
/// Apple's root store is taken as it stands. The alternative,
/// `/etc/ssl/cert.pem`, is a narrower file but a stale one: measured on
/// macOS 27 it held 128 certificates against the store's 158, and the 30 it
/// lacked were not only Apple's code-signing and S/MIME roots but current
/// TLS roots — GTS Root R1 to R4, ISRG Root X2, `GlobalSign` Root R46 and
/// E46, `DigiCert` TLS RSA4096 Root G5, Sectigo Public Server
/// Authentication Root R46 and E46. A runtime given that file would fail to
/// verify much of the public web, so jiyu would have broken calls that have
/// nothing to do with it.
///
/// The keychain search list — the login keychain and the System keychain —
/// is where CAs the user added live, which is why ADR 0009 reads it at all.
/// But `find-certificate` prints certificates, not trust decisions, and the
/// search list holds whatever anyone ever imported. Measured on this Mac,
/// its three entries were jiyu's own root and two `System Identity`
/// certificates, `com.apple.systemdefault` and `com.apple.kerberos.kdc`,
/// which carry no basic constraints and are not CAs at all — yet every one
/// of them became a trust anchor for every tool reading `SSL_CERT_FILE`.
/// So each of them is put to the OS's own question instead
/// ([`is_trusted`]), and only what the OS will vouch for as a TLS root is
/// kept. That answer honours a Never Trust set in Keychain Access, which no
/// PEM file can carry.
///
/// Asking it of Apple's store as well would be both wrong and slow: a root
/// there is trusted by being there rather than by a setting, so
/// `verify-cert` refuses all 158 of them, ISRG Root X1 included, and the
/// 162 questions took 4.7s on this Mac against 0.17s for the search list's
/// three.
pub fn system_certificates() -> std::io::Result<String> {
    const BUNDLES: [&str; 3] = [
        "/etc/ssl/certs/ca-certificates.crt",
        "/etc/pki/tls/certs/ca-bundle.crt",
        "/etc/ssl/ca-bundle.pem",
    ];
    if cfg!(target_os = "macos") {
        let mut anchors = Anchors::default();
        anchors.extend(&find_certificates(&[SYSTEM_ROOTS_KEYCHAIN])?);
        // A certificate already in Apple's store is trusted for being
        // there, so the keychain the user writes to is only asked about
        // what it adds.
        for candidate in certificates(&find_certificates(&[])?) {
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

/// The certificates of `anchors` followed by those of `extra`, each of them
/// once, for the bundle the replacing CA variables point at (ADR 0009).
///
/// jiyu's own root goes through here, and it is why this is not a
/// concatenation: `jiyu trust` registers it in the System keychain, so the
/// OS hands it back among the anchors, and appending it as well put it in
/// the bundle twice — a second anchor to find on the day trust has to go
/// (#187).
pub fn bundle(anchors: &str, extra: &str) -> String {
    let mut bundle = Anchors::default();
    bundle.extend(anchors);
    bundle.extend(extra);
    bundle.pem
}

/// Every certificate `security` prints for `keychains`, or the search list
/// when there are none.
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

/// The PEM blocks in `text`, each with its own delimiters.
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

/// Whether the OS will vouch for `certificate` as a TLS root.
///
/// `security verify-cert` reads a file rather than standard input, so the
/// candidate is written to one. It goes in this user's own temporary
/// directory, which on macOS is private to them, and the same path is
/// reused for every candidate: it holds a public certificate for the length
/// of one `security` call.
fn trusted_as_tls_root(certificate: &str) -> bool {
    let path = std::env::temp_dir().join(format!("jiyu-candidate-{}.pem", std::process::id()));
    if std::fs::write(&path, certificate).is_err() {
        return false;
    }
    let trusted = is_trusted(&path).unwrap_or(false);
    let _ = std::fs::remove_file(&path);
    trusted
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

fn untrust_command(root: &Path) -> Command {
    let mut command = Command::new("/usr/bin/sudo");
    command
        .arg("/usr/bin/security")
        .arg("remove-trusted-cert")
        .arg("-d")
        .arg(root);
    command
}

/// `-t` takes the trust settings with the certificate, for the case where
/// the certificate file was already gone when this ran.
fn delete_command(hash: &str) -> Command {
    let mut command = Command::new("/usr/bin/sudo");
    command
        .arg("/usr/bin/security")
        .arg("delete-certificate")
        .args(["-Z", hash, "-t"])
        .arg(SYSTEM_KEYCHAIN);
    command
}

fn find_command(common_name: &str) -> Command {
    let mut command = Command::new("/usr/bin/security");
    command
        .arg("find-certificate")
        .args(["-a", "-c", common_name, "-Z"])
        .arg(SYSTEM_KEYCHAIN);
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(command: &Command) -> Vec<String> {
        command
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn takes_the_trust_setting_out_before_the_certificate() {
        let untrust = untrust_command(Path::new("/data/ca/root.pem"));
        assert_eq!(untrust.get_program(), "/usr/bin/sudo");
        assert_eq!(
            args(&untrust),
            [
                "/usr/bin/security",
                "remove-trusted-cert",
                "-d",
                "/data/ca/root.pem"
            ]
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

    /// The check has to ask about the policy the registration granted. A
    /// trust setting scoped to TLS does not answer a question asked about
    /// certificates in general: `verify-cert` then says
    /// `CSSMERR_TP_NOT_TRUSTED` about a root every browser accepts, and
    /// jiyu tells the user their certificates are warned about when they
    /// are not.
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

    /// The certificates `security` finds are printed to stderr.
    #[test]
    fn reads_the_fingerprints_security_prints() {
        assert_eq!(
            find_command("jiyu Local Root CA").get_program(),
            "/usr/bin/security"
        );
        let printed = "SHA-1 hash: BA1C9A11B01516E6990E8EB0CFBDADB83424822E\n\
                       SHA-256 hash: 0000\n   SHA-1 hash: EFD8B0158DF60AC19209AFA90BDBE65209A24C5E\n";
        let found: Vec<String> = printed
            .lines()
            .filter_map(|line| line.trim().strip_prefix("SHA-1 hash:"))
            .map(|hash| hash.trim().to_owned())
            .collect();
        assert_eq!(
            found,
            [
                "BA1C9A11B01516E6990E8EB0CFBDADB83424822E",
                "EFD8B0158DF60AC19209AFA90BDBE65209A24C5E"
            ]
        );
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

    /// The line handed to a user whose keychain refused jiyu has to be the
    /// command jiyu ran, or it asks them for a different trust than the one
    /// jiyu wanted — and nothing would notice, because the line is only
    /// ever read by a person.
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

    /// Runs the real `security` call, and pins that it is not satisfied by
    /// any certificate the machine happens to accept.
    ///
    /// A root the system ships with is trusted for the web, and under a
    /// check that named no policy it answered yes — which is how a check
    /// that had stopped answering jiyu's question went unnoticed. The
    /// question here is narrower: has an administrator granted this root a
    /// TLS trust setting in the System keychain? A built-in root has none,
    /// so the answer is no, however trusted it is for browsing.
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

    /// `security find-certificate` prints a label line before some
    /// certificates and none before others, so the blocks are taken by
    /// their own delimiters rather than by splitting on blank lines.
    #[test]
    fn the_blocks_are_read_whatever_surrounds_them() {
        let text = format!("label \"x\"\n{ONE}\n\n{TWO}\ntrailing noise\n");
        assert_eq!(certificates(&text).collect::<Vec<_>>(), [ONE, TWO]);
        assert_eq!(certificates("").count(), 0);
        assert_eq!(certificates("nothing here\n").count(), 0);
    }

    /// jiyu's root reached the bundle twice, once from the System keychain
    /// `jiyu trust` registered it in and once appended by the caller, and a
    /// duplicated anchor is a second thing to find when trust has to go.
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

    /// jiyu's root is named separately from the OS's anchors because SSR has
    /// to work before `jiyu trust` runs, and is not concatenated because
    /// after it runs the OS hands the same root back.
    #[test]
    fn jiyus_root_is_in_the_bundle_once_whether_the_os_knows_it_or_not() {
        assert_eq!(bundle(TWO, ONE), format!("{TWO}\n{ONE}\n"));
        assert_eq!(bundle(&format!("{TWO}\n{ONE}\n"), ONE), format!("{TWO}\n{ONE}\n"));
        assert_eq!(bundle("", ONE), format!("{ONE}\n"));
    }

    /// The bundle every tool reading `SSL_CERT_FILE` follows must hold
    /// trust anchors and nothing else. On this Mac the keychain search list
    /// offered two `System Identity` certificates that are not CAs —
    /// `com.apple.systemdefault` and `com.apple.kerberos.kdc` — and the
    /// bundle took them, 162 certificates where the OS trusts 158 as roots.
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
        // Every anchor is in the bundle once.
        let mut anchors = Anchors::default();
        anchors.extend(&bundle);
        assert_eq!(count(&anchors.pem), count(&bundle), "the bundle has duplicates");
        // And nothing the user's own keychains offered got in unless the OS
        // vouches for it as a TLS root itself.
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
