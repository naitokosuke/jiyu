#![allow(clippy::print_stdout, reason = "the CLI talks to the user on the terminal")]

use std::path::Path;
use std::process::ExitCode;

use jiyu_api::Status;
use jiyu_platform::service;

pub async fn run() -> anyhow::Result<ExitCode> {
    let socket = jiyu_platform::paths::control_socket()?;
    let status = crate::client::status(&socket).await.ok();
    let installed = service::definition_path(&crate::home()?).exists();
    let at_login = installed && status.is_some() && service::is_loaded();
    println!(
        "{}",
        said(status.as_ref(), at_login, installed, &crate::logs::path()?)
    );
    Ok(if status.is_some() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn said(status: Option<&Status>, at_login: bool, installed: bool, log: &Path) -> String {
    let Some(status) = status else {
        let how = if installed {
            "`jiyu daemon start` starts it"
        } else {
            "`jiyu init` sets it up to start at login, or `jiyu daemon run` runs it here"
        };
        return format!("The jiyu daemon is not running; {how}, and `jiyu doctor` says why it stopped.");
    };
    let pid = status.pid.map_or_else(String::new, |pid| format!("pid {pid}, "));
    let cli = env!("CARGO_PKG_VERSION");
    let version = if status.daemon_version == cli {
        format!("jiyu {}", status.daemon_version)
    } else {
        format!("jiyu {}, while this jiyu is {cli}", status.daemon_version)
    };
    if at_login {
        format!(
            "The jiyu daemon is running, started at login ({pid}{version}); its log is {}.",
            log.display()
        )
    } else {
        format!(
            "The jiyu daemon is running, started by hand ({pid}{version}); it writes its log to the terminal it runs in."
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(version: &str) -> Status {
        Status {
            daemon_version: version.to_owned(),
            api_version: jiyu_api::API_VERSION,
            usage: None,
            pid: Some(42),
            browser_proxy: None,
        }
    }

    const LOG: &str = "/h/.local/state/jiyu/daemon.log";

    #[test]
    fn a_daemon_started_at_login_names_its_pid_version_and_log() {
        let line = said(
            Some(&status(env!("CARGO_PKG_VERSION"))),
            true,
            true,
            Path::new(LOG),
        );
        assert!(line.contains("running, started at login"), "{line}");
        assert!(line.contains("pid 42"), "{line}");
        assert!(
            line.contains(&format!("jiyu {}", env!("CARGO_PKG_VERSION"))),
            "{line}"
        );
        assert!(line.contains(LOG), "{line}");
    }

    #[test]
    fn a_daemon_started_by_hand_logs_to_its_terminal() {
        let line = said(
            Some(&status(env!("CARGO_PKG_VERSION"))),
            false,
            true,
            Path::new(LOG),
        );
        assert!(line.contains("started by hand"), "{line}");
        assert!(line.contains("terminal"), "{line}");
        assert!(!line.contains(LOG), "{line}");
    }

    #[test]
    fn a_daemon_of_another_version_says_so() {
        let line = said(Some(&status("0.0.0-old")), true, true, Path::new(LOG));
        assert!(line.contains("jiyu 0.0.0-old, while this jiyu is"), "{line}");
    }

    #[test]
    fn no_daemon_says_how_to_start_one() {
        let set_up = said(None, false, true, Path::new(LOG));
        assert!(set_up.contains("not running"), "{set_up}");
        assert!(set_up.contains("jiyu daemon start"), "{set_up}");
        let fresh = said(None, false, false, Path::new(LOG));
        assert!(fresh.contains("jiyu init"), "{fresh}");
        assert!(fresh.contains("jiyu doctor"), "{fresh}");
    }
}
