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

/// Whether the OS trusts the root certificate at `root`.
///
/// `-l` lets the CA certificate stand in the leaf position; without it,
/// `verify-cert` fails even for roots the system trusts. `-L` keeps it off
/// the network.
pub fn is_trusted(root: &Path) -> Result<bool, TrustError> {
    if !cfg!(target_os = "macos") {
        return Ok(false);
    }
    let status = verify_command(root).status()?;
    Ok(status.success())
}

/// Adds the root certificate at `root` to the System keychain as a trusted
/// root. `sudo` asks for the password on the terminal, so the command
/// inherits it; macOS may also show its own confirmation dialog.
pub fn register(root: &Path) -> Result<(), TrustError> {
    if !cfg!(target_os = "macos") {
        return Err(TrustError::Unsupported(root.display().to_string()));
    }
    let status = register_command(root).status()?;
    if status.success() {
        Ok(())
    } else {
        Err(TrustError::Refused(status))
    }
}

/// Takes the root certificate at `root` back out of the System keychain,
/// with the trust setting that was added beside it.
///
/// The trust setting is keyed on the certificate, so it is removed first;
/// deleting the certificate alone would leave a setting pointing at nothing.
/// Both steps succeed when there is nothing to remove, so an uninstall after
/// a partial install still finishes.
pub fn unregister(root: &Path, common_name: &str) -> Result<(), TrustError> {
    if !cfg!(target_os = "macos") {
        return Err(TrustError::Unsupported(root.display().to_string()));
    }
    let mut untrusted = untrust_command(root).status()?;
    if untrusted.success() {
        untrusted = delete_command(common_name).status()?;
    }
    if untrusted.success() {
        Ok(())
    } else {
        Err(TrustError::Refused(untrusted))
    }
}

/// The certificates the OS trusts, as PEM, for runtimes whose CA variable
/// replaces their default store (ADR 0009).
///
/// On macOS, `/etc/ssl/cert.pem` misses CAs the user added, so the
/// keychains are read instead: the search list (login and System) and the
/// system roots. On Linux, the distribution's bundle.
pub fn system_certificates() -> std::io::Result<String> {
    const BUNDLES: [&str; 3] = [
        "/etc/ssl/certs/ca-certificates.crt",
        "/etc/pki/tls/certs/ca-bundle.crt",
        "/etc/ssl/ca-bundle.pem",
    ];
    if cfg!(target_os = "macos") {
        let mut pem = String::new();
        for keychains in [
            &[][..],
            &["/System/Library/Keychains/SystemRootCertificates.keychain"][..],
        ] {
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
            pem.push_str(&String::from_utf8_lossy(&output.stdout));
        }
        return Ok(pem);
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

fn verify_command(root: &Path) -> Command {
    let mut command = Command::new("/usr/bin/security");
    command
        .arg("verify-cert")
        .arg("-c")
        .arg(root)
        .args(["-l", "-L", "-q"]);
    command
}

fn register_command(root: &Path) -> Command {
    let mut command = Command::new("/usr/bin/sudo");
    command
        .arg("/usr/bin/security")
        .arg("add-trusted-cert")
        .args(["-d", "-r", "trustRoot", "-k", SYSTEM_KEYCHAIN])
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

fn delete_command(common_name: &str) -> Command {
    let mut command = Command::new("/usr/bin/sudo");
    command
        .arg("/usr/bin/security")
        .arg("delete-certificate")
        .args(["-c", common_name])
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

        let delete = delete_command("jiyu Local Root CA");
        assert_eq!(delete.get_program(), "/usr/bin/sudo");
        assert_eq!(
            args(&delete),
            [
                "/usr/bin/security",
                "delete-certificate",
                "-c",
                "jiyu Local Root CA",
                "/Library/Keychains/System.keychain"
            ]
        );
    }

    #[test]
    fn verifies_the_root_as_its_own_leaf_without_the_network() {
        let command = verify_command(Path::new("/data/ca/root.pem"));
        assert_eq!(command.get_program(), "/usr/bin/security");
        assert_eq!(
            args(&command),
            ["verify-cert", "-c", "/data/ca/root.pem", "-l", "-L", "-q"]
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
                "-k",
                "/Library/Keychains/System.keychain",
                "/data/ca/root.pem"
            ]
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_root_the_system_ships_with_is_trusted() {
        // Exporting a built-in root is read-only and needs no privileges.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("isrg.pem");
        let output = Command::new("/usr/bin/security")
            .args(["find-certificate", "-c", "ISRG Root X1", "-p"])
            .arg("/System/Library/Keychains/SystemRootCertificates.keychain")
            .output()
            .unwrap();
        std::fs::write(&path, output.stdout).unwrap();
        assert!(is_trusted(&path).unwrap());
    }
}
