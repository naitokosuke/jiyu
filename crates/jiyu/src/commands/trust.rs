#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the CLI talks to the user on the terminal"
)]

use std::process::ExitCode;

use crate::client;
use crate::ssr::{self, Shell};

pub fn ca_cert(lan: bool) -> anyhow::Result<ExitCode> {
    let dir = if lan {
        let dir = crate::ca::network_dir()?;
        crate::ca::ensure_network(&dir)?;
        dir
    } else {
        let dir = crate::ca::dir()?;
        crate::ca::ensure(&dir, crate::tld::current())?;
        dir
    };
    let root = jiyu_pki::ca::root_path(&dir);
    let pem =
        std::fs::read_to_string(&root).map_err(|err| anyhow::anyhow!("reading {}: {err}", root.display()))?;
    print!("{pem}");
    Ok(ExitCode::SUCCESS)
}

pub fn ca_env(shell: Option<Shell>) -> anyhow::Result<ExitCode> {
    let shell = shell
        .or_else(|| Shell::from_name(&std::env::var("SHELL").unwrap_or_default()))
        .unwrap_or(Shell::Bash);
    let files = ssr::Files::locate()?;
    ssr::ensure(&files)?;
    let here = std::env::current_dir().unwrap_or_default();
    let assigned = files.assigned_url_in(&here);
    let changes = files.changes(assigned, |name| std::env::var(name).ok());
    let bypass = ssr::proxy::bypass_here(crate::tld::current().as_str());
    print!("{}", ssr::ca_env(&changes, shell, bypass.as_deref()));
    if !assigned {
        let left_out = ssr::REPLACING.join(", ");
        eprintln!(
            "jiyu: no URL has been assigned in this directory, so {left_out} are left as they are: \
             they replace the CA list for every command in this shell, not just jiyu's names."
        );
        for line in files.outside_a_repo_said(|name| std::env::var(name).ok()) {
            eprintln!("jiyu: {line}");
        }
    }
    Ok(ExitCode::SUCCESS)
}

pub async fn trust(renew: bool) -> anyhow::Result<ExitCode> {
    if !crate::config::registers_trust() {
        let dir = crate::config::dir()?;
        let file = crate::config::locate(&dir).path.unwrap_or(dir);
        crate::report::error(format!(
            "`trust = false` in {} keeps jiyu's root CA out of the trust store; \
             take the line out to let `jiyu trust` register it.",
            file.display()
        ));
        return Ok(ExitCode::FAILURE);
    }
    let code = register_root(renew).await?;
    crate::choices::record(&[jiyu_core::health::Item::Trust], false).await?;
    Ok(code)
}

async fn register_root(renew: bool) -> anyhow::Result<ExitCode> {
    use jiyu_platform::trust;

    let dir = crate::ca::dir()?;
    if renew {
        return renew_ca(&dir).await;
    }
    crate::ca::ensure(&dir, crate::tld::current())?;
    let root = jiyu_pki::ca::root_path(&dir);
    if trust::is_trusted(&root)? {
        println!("jiyu's root CA is already trusted.");
        return Ok(ExitCode::SUCCESS);
    }
    if !trust::is_supported() {
        print!("{}", crate::ca::report(&crate::ca::Trusted::Unsupported, &root));
        return Ok(ExitCode::FAILURE);
    }

    let checked = match crate::ca::checked(&dir, crate::tld::current()) {
        Ok(checked) => checked,
        Err(rejected) => {
            print!("{}", crate::ca::report(&rejected, &root));
            return Ok(ExitCode::FAILURE);
        }
    };

    println!("Adding jiyu's root CA to the System keychain as a trusted root.");
    println!("It can only vouch for {}.", checked.scope().said());
    println!("Writing to the System keychain needs sudo, which will ask for your password.");
    let outcome = crate::ca::register(&checked, &root);
    print!("{}", crate::ca::report(&outcome, &root));
    if outcome.is_trusted() {
        println!("Browsers now accept jiyu's HTTPS URLs without a warning.");
        Ok(ExitCode::SUCCESS)
    } else {
        Ok(ExitCode::FAILURE)
    }
}

pub async fn untrust() -> anyhow::Result<ExitCode> {
    use jiyu_platform::trust;

    crate::choices::record(&[jiyu_core::health::Item::Trust], true).await?;
    let installed = trust::installed(jiyu_pki::ca::ROOT_NAME);
    if installed.as_ref().is_ok_and(|hashes| !hashes.is_empty()) {
        println!("Taking jiyu's root CA out of the System keychain; sudo will ask for your password.");
    }
    let (said, done) = crate::ca::untrust(installed.map(|hashes| hashes.len()), || {
        trust::unregister(jiyu_pki::ca::ROOT_NAME)
    });
    println!("{said}");
    crate::choices::record(&[jiyu_core::health::Item::Trust], true).await?;
    Ok(if done {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

async fn renew_ca(dir: &std::path::Path) -> anyhow::Result<ExitCode> {
    let root = jiyu_pki::ca::root_path(dir);
    print!("{}", renewing_said(jiyu_platform::trust::is_supported()));
    let tld = crate::tld::in_effect(crate::tld::configured(), dir);
    if let Err(err) = crate::ca::replace(dir, tld, true) {
        crate::report::error(crate::report::said(&err));
        return Ok(ExitCode::FAILURE);
    }
    let outcome = match crate::ca::checked(dir, tld) {
        Ok(checked) => {
            println!("The new CA can only vouch for {}.", checked.scope().said());
            crate::ca::register(&checked, &root)
        }
        Err(rejected) => rejected,
    };
    print!("{}", crate::ca::report(&outcome, &root));
    if let Err(err) = ssr::Files::locate().and_then(|files| files.write_bundle()) {
        crate::report::error(format!(
            "{}; Python, Ruby and curl keep the old CA in repositories until the daemon restarts",
            crate::report::said(&err)
        ));
    }
    println!("{}", daemon_takes_up_the_new_ca().await);
    if outcome.is_trusted() {
        Ok(ExitCode::SUCCESS)
    } else {
        Ok(ExitCode::FAILURE)
    }
}

fn renewing_said(trust_store: bool) -> &'static str {
    if trust_store {
        "Making a new CA that vouches only for jiyu's own names, and trusting it.\n\
         The old one is taken out of the System keychain first; sudo will ask for your password.\n"
    } else {
        "Making a new CA that vouches only for jiyu's own names.\n"
    }
}

async fn daemon_takes_up_the_new_ca() -> String {
    let Ok(socket) = jiyu_platform::paths::control_socket() else {
        return "It is used by the next daemon that starts.".to_owned();
    };
    takes_up_the_new_ca(&socket).await
}

pub async fn takes_up_the_new_ca(socket: &std::path::Path) -> String {
    match client::status(socket).await {
        Ok(status) if status.daemon_version == env!("CARGO_PKG_VERSION") => {
            "The running daemon takes it up within a few seconds; nothing else to do.".to_owned()
        }
        Ok(status) => format!(
            "The running daemon is jiyu {}, not this one, so it may keep serving the old CA; \
             run `jiyu doctor --fix` to restart it if URLs stay untrusted.",
            status.daemon_version
        ),
        Err(_) => "No daemon is running; the next one to start uses it.".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn without_a_daemon_the_next_one_uses_the_new_ca() {
        let dir = tempfile::tempdir().unwrap();
        let said = takes_up_the_new_ca(&dir.path().join("jiyu.sock")).await;
        assert!(said.contains("No daemon is running"), "{said}");
    }

    #[test]
    fn renewing_names_the_keychain_and_sudo_only_where_there_is_a_trust_store() {
        let mac = renewing_said(true);
        assert!(mac.contains("and trusting it"), "{mac}");
        assert!(mac.contains("System keychain"), "{mac}");
        assert!(mac.contains("sudo"), "{mac}");

        let linux = renewing_said(false);
        assert!(linux.starts_with("Making a new CA"), "{linux}");
        assert!(!linux.contains("trusting"), "{linux}");
        assert!(!linux.contains("keychain"), "{linux}");
        assert!(!linux.contains("sudo"), "{linux}");
    }
}
