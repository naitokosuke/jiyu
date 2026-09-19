//! Registering jiyu's root CA with the OS trust store (ADR 0005).
//!
//! On macOS both checking and registering go through `security`. Checking
//! needs no privileges and runs every time the daemon starts. Registering
//! changes the admin trust settings, so macOS asks for an administrator's
//! approval; it runs only from `jiyu trust`, right after the user asked.

use std::path::Path;
use std::process::Command;

#[derive(Debug, thiserror::Error)]
pub enum TrustError {
    #[error("registering the root CA is not supported on this OS yet; trust {0} by hand")]
    Unsupported(String),
    #[error("running `security` failed: {0}")]
    Spawn(#[from] std::io::Error),
    #[error("`security add-trusted-cert` failed: {0}")]
    Refused(String),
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
/// root. macOS shows its authorization dialog for this.
pub fn register(root: &Path) -> Result<(), TrustError> {
    if !cfg!(target_os = "macos") {
        return Err(TrustError::Unsupported(root.display().to_string()));
    }
    let output = register_command(root).output()?;
    if output.status.success() {
        Ok(())
    } else {
        Err(TrustError::Refused(
            String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        ))
    }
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
    let mut command = Command::new("/usr/bin/security");
    command
        .arg("add-trusted-cert")
        .args(["-d", "-r", "trustRoot", "-k", SYSTEM_KEYCHAIN])
        .arg(root);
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
    fn verifies_the_root_as_its_own_leaf_without_the_network() {
        let command = verify_command(Path::new("/data/ca/root.pem"));
        assert_eq!(command.get_program(), "/usr/bin/security");
        assert_eq!(
            args(&command),
            ["verify-cert", "-c", "/data/ca/root.pem", "-l", "-L", "-q"]
        );
    }

    #[test]
    fn registers_as_a_trusted_root_in_the_admin_settings() {
        let command = register_command(Path::new("/data/ca/root.pem"));
        assert_eq!(
            args(&command),
            [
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
