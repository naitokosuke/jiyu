#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the CLI talks to the user on the terminal"
)]

use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::Context;
#[cfg(not(target_os = "linux"))]
use jiyu_platform::bundle;
use jiyu_platform::service::{self, Ports};

#[cfg(target_os = "linux")]
use jiyu_core::health::Item;

#[cfg(target_os = "linux")]
use crate::choices::Choices;
use crate::client;
#[cfg(not(target_os = "linux"))]
use crate::notifications;

const START_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) async fn install_agent(home: &Path, socket: &Path) -> anyhow::Result<Ports> {
    crate::starts::clear();
    #[cfg(target_os = "linux")]
    let program = daemon_binary(true)?;
    #[cfg(not(target_os = "linux"))]
    let program = install_bundle()?;
    load_agent(home, socket, &program).await
}

fn source_binary() -> anyhow::Result<std::path::PathBuf> {
    let exe = std::env::current_exe().context("finding the running jiyu binary")?;
    Ok(if exe.is_absolute() {
        exe
    } else {
        exe.canonicalize()
            .with_context(|| format!("resolving {}", exe.display()))?
    })
}

#[cfg(not(target_os = "linux"))]
fn binary_and_bundle() -> anyhow::Result<(std::path::PathBuf, std::path::PathBuf)> {
    let path = notifications::bundle_path()?;
    let apps = path.parent().expect("the bundle has a directory");
    std::fs::create_dir_all(apps).with_context(|| format!("creating {}", apps.display()))?;
    Ok((source_binary()?, path))
}

#[cfg(not(target_os = "linux"))]
fn install_bundle() -> anyhow::Result<std::path::PathBuf> {
    let (binary, path) = binary_and_bundle()?;
    bundle::install(&binary, &path, env!("CARGO_PKG_VERSION"))
        .with_context(|| format!("building {}", path.display()))?;
    Ok(bundle::executable(&path))
}

#[cfg(not(target_os = "linux"))]
fn refresh_bundle() -> anyhow::Result<bool> {
    let (binary, path) = binary_and_bundle()?;
    bundle::install_if_stale(&binary, &path, env!("CARGO_PKG_VERSION"))
        .with_context(|| format!("building {}", path.display()))
}

pub(crate) fn copy_is_current() -> anyhow::Result<Option<bool>> {
    #[cfg(target_os = "linux")]
    {
        let copy = jiyu_platform::systemd::binary_path(&jiyu_platform::paths::data_dir()?);
        if !copy.is_file() {
            return Ok(None);
        }
        Ok(Some(jiyu_platform::systemd::is_copy_of(
            &copy,
            &source_binary()?,
        )?))
    }
    #[cfg(not(target_os = "linux"))]
    bundle_in_jiyu_app_is_current()
}

#[cfg(not(target_os = "linux"))]
fn bundle_in_jiyu_app_is_current() -> anyhow::Result<Option<bool>> {
    let path = notifications::bundle_path()?;
    if !bundle::executable(&path).is_file() {
        return Ok(None);
    }
    let binary = source_binary()?;
    Ok(Some(bundle::is_built_from(&path, &binary)?))
}

#[cfg(target_os = "linux")]
fn daemon_binary(grant: bool) -> anyhow::Result<std::path::PathBuf> {
    use jiyu_platform::systemd;
    let exe = std::env::current_exe().context("finding the running jiyu binary")?;
    let copy = systemd::binary_path(&jiyu_platform::paths::data_dir()?);
    systemd::install_binary(&exe, &copy).with_context(|| format!("copying jiyu to {}", copy.display()))?;
    if grant && !systemd::binds_low_ports(&copy).unwrap_or(false) {
        println!(
            "  Letting {} bind ports 80 and 443 (setcap cap_net_bind_service=+ep); \
             sudo will ask for your password.",
            copy.display()
        );
        if let Err(err) = systemd::grant_low_ports(&copy)? {
            println!(
                "! {err}.\n  jiyu serves on 8480 and 8443 until `jiyu doctor --fix` tries again; \
                 setcap comes with libcap (libcap2-bin on Debian and Ubuntu)."
            );
        } else if !systemd::is_copy_of(&copy, &exe)? {
            anyhow::bail!(
                "{shown} changed while sudo ran, so the capability may be on another binary; \
                 check it with `getcap {shown}` and run `jiyu init` again",
                shown = copy.display()
            );
        }
    }
    Ok(copy)
}

#[cfg(target_os = "linux")]
async fn load_agent(home: &Path, socket: &Path, program: &Path) -> anyhow::Result<Ports> {
    let unit_path = service::definition_path(home);
    let units = unit_path.parent().expect("the unit has a directory");
    std::fs::create_dir_all(units).with_context(|| format!("creating {}", units.display()))?;
    let state = jiyu_platform::paths::state_dir()?;
    std::fs::create_dir_all(&state).with_context(|| format!("creating {}", state.display()))?;
    let unit = jiyu_platform::systemd::Unit {
        program: program.to_path_buf(),
        log: crate::logs::path()?,
        environment: jiyu_platform::paths::environment(),
    };
    std::fs::write(&unit_path, unit.text()).with_context(|| format!("writing {}", unit_path.display()))?;
    if service::is_loaded() {
        stop_agent()?;
    }
    if let Err(err) = service::bootstrap(&unit_path)? {
        anyhow::bail!(
            "systemd refused to start {}: {err}; `jiyu doctor` checks what is in the way",
            unit_path.display()
        );
    }
    wait_for_daemon(socket).await?;
    Ok(if has_standard_ports(socket).await {
        Ports::Loopback
    } else {
        Ports::None
    })
}

#[cfg(target_os = "linux")]
async fn has_standard_ports(socket: &Path) -> bool {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Ok(servers) = client::servers(socket).await
            && let Some(row) = servers.health_of(Item::StandardPorts)
        {
            return row.ok;
        }
        if Instant::now() > deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[cfg(not(target_os = "linux"))]
async fn load_agent(home: &Path, socket: &Path, program: &Path) -> anyhow::Result<Ports> {
    let plist = service::definition_path(home);
    let agents = plist.parent().expect("the plist has a directory");
    std::fs::create_dir_all(agents).with_context(|| format!("creating {}", agents.display()))?;
    let state = jiyu_platform::paths::state_dir()?;
    std::fs::create_dir_all(&state).with_context(|| format!("creating {}", state.display()))?;
    let log = crate::logs::path()?;

    if service::is_loaded() {
        stop_agent()?;
    }
    let lan = crate::config::dir()
        .ok()
        .and_then(|dir| crate::config::load(&dir).ok())
        .is_some_and(|config| config.lan);
    let mut last_error = String::new();
    for ports in [Ports::Loopback, Ports::Ipv4Only, Ports::None] {
        let agent = service::Agent {
            program: program.to_path_buf(),
            ports,
            lan,
            log: log.clone(),
            environment: jiyu_platform::paths::environment(),
        };
        service::write_plist(&plist, &agent.plist())
            .with_context(|| format!("writing {}", plist.display()))?;
        match service::bootstrap(&plist)? {
            Ok(()) => {
                wait_for_daemon(socket).await?;
                let refusal = (ports == Ports::None).then_some(last_error.as_str());
                if let Err(err) = crate::standard_ports::record(refusal) {
                    tracing::warn!(
                        err = format!("{err:#}"),
                        "keeping launchd's reason for the ports failed"
                    );
                }
                return Ok(ports);
            }
            Err(err) => {
                tracing::debug!(?ports, %err, "loading the LaunchAgent failed");
                last_error = err;
            }
        }
    }
    anyhow::bail!(
        "launchd refused to load {}: {last_error}; `jiyu doctor` checks what is in the way",
        plist.display()
    )
}

pub async fn reload() -> anyhow::Result<ExitCode> {
    let home = crate::home()?;
    if !service::definition_path(&home).exists() {
        anyhow::bail!(
            "jiyu is not set up to start at login; there is no LaunchAgent to load again. Run `jiyu init`."
        );
    }
    let socket = jiyu_platform::paths::control_socket()?;
    let program = std::env::current_exe()?;
    let ports = load_agent(&home, &socket, &program).await?;
    match ports {
        Ports::None => tracing::warn!(
            reason = %crate::standard_ports::explanation(),
            "launchd would not open ports 80 and 443 after all; jiyu is serving on its fallback ports again"
        ),
        opened => tracing::info!(?opened, "jiyu has ports 80 and 443 again"),
    }
    Ok(ExitCode::SUCCESS)
}

pub async fn start() -> anyhow::Result<ExitCode> {
    let home = crate::home()?;
    let plist = service::definition_path(&home);
    if !plist.exists() {
        eprintln!("jiyu is not set up to start at login yet. Run `jiyu init`.");
        return Ok(ExitCode::FAILURE);
    }
    let socket = jiyu_platform::paths::control_socket()?;
    let loaded = service::is_loaded();
    let answering = client::status(&socket).await.is_ok();
    match starting(loaded, answering) {
        Starting::AlreadyRunning => {
            println!("The jiyu daemon is already running.");
            return Ok(ExitCode::SUCCESS);
        }
        Starting::ByHand => {
            eprintln!(
                "A jiyu daemon started with `jiyu daemon run` is running, and {} cannot start one \
                 beside it; stop it with Ctrl-C where it runs, then run `jiyu daemon start` again.",
                service::MANAGER
            );
            return Ok(ExitCode::FAILURE);
        }
        Starting::Reload => stop_agent()?,
        Starting::Load => {}
    }
    crate::starts::clear();
    #[cfg(target_os = "linux")]
    {
        let grant = !Choices::load()?.declined.contains(&Item::StandardPorts);
        if let Err(err) = daemon_binary(grant) {
            eprintln!(
                "! jiyu's own copy could not be refreshed ({err:#}); the daemon starts on the one it has."
            );
        }
    }
    #[cfg(not(target_os = "linux"))]
    match refresh_bundle() {
        Ok(true) => println!("jiyu.app now holds this jiyu; the daemon starts on it."),
        Ok(false) => {}
        Err(err) => eprintln!(
            "! jiyu.app could not be built again ({err:#}); \
             the daemon starts on the jiyu it already holds."
        ),
    }
    if let Err(err) = service::bootstrap(&plist)? {
        anyhow::bail!(
            "{} refused to start jiyu: {err}; `jiyu doctor --fix` registers the daemon again",
            service::MANAGER
        );
    }
    wait_for_daemon(&socket).await?;
    println!("The jiyu daemon is running.");
    Ok(ExitCode::SUCCESS)
}

#[derive(Debug, PartialEq, Eq)]
enum Starting {
    AlreadyRunning,
    ByHand,
    Reload,
    Load,
}

fn starting(loaded: bool, answering: bool) -> Starting {
    match (loaded, answering) {
        (true, true) => Starting::AlreadyRunning,
        (false, true) => Starting::ByHand,
        (true, false) => Starting::Reload,
        (false, false) => Starting::Load,
    }
}

pub fn stop() -> anyhow::Result<ExitCode> {
    if !service::is_loaded() {
        println!("The jiyu daemon started at login is not running.");
        return Ok(ExitCode::SUCCESS);
    }
    stop_agent()?;
    println!("Stopped. jiyu starts again at your next login, or with `jiyu daemon start`.");
    Ok(ExitCode::SUCCESS)
}

fn stop_agent() -> anyhow::Result<()> {
    let refused = service::bootout()?;
    booted_out(refused, still_loaded(service::is_loaded, LETTING_GO))
}

const LETTING_GO: Duration = Duration::from_secs(10);

fn still_loaded(loaded: impl Fn() -> bool, patience: Duration) -> bool {
    let until = Instant::now() + patience;
    while loaded() {
        if Instant::now() >= until {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

fn booted_out(refused: Result<(), String>, still_loaded: bool) -> anyhow::Result<()> {
    if !still_loaded {
        return Ok(());
    }
    match refused {
        Err(err) => anyhow::bail!(
            "{} refused to stop jiyu: {err}; `jiyu doctor` shows the state of its job",
            service::MANAGER
        ),
        Ok(()) => anyhow::bail!(
            "{} still holds jiyu's job {} seconds after it was asked to stop it; `jiyu doctor` shows \
             the state of its job",
            service::MANAGER,
            LETTING_GO.as_secs()
        ),
    }
}

async fn wait_for_daemon(socket: &Path) -> anyhow::Result<()> {
    let deadline = Instant::now() + START_TIMEOUT;
    while Instant::now() < deadline {
        if client::status(socket).await.is_ok() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let log = crate::logs::path()?;
    anyhow::bail!(
        "the jiyu daemon did not answer within {} seconds of starting; `jiyu logs` shows what it wrote ({}), \
         and `jiyu doctor` checks the rest",
        START_TIMEOUT.as_secs(),
        log.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_launchd_no_longer_holds_is_stopped_however_it_says_so() {
        let gone = Err("Boot-out failed: 3: No such process".to_owned());
        assert!(booted_out(gone.clone(), false).is_ok());

        let err = booted_out(gone, true).expect_err("a refusal that left the job loaded");
        assert!(err.to_string().contains("No such process"), "{err}");

        assert!(booted_out(Ok(()), false).is_ok());

        let err = booted_out(Ok(()), true).expect_err("a job that is still loaded is not stopped");
        assert!(err.to_string().contains("still holds"), "{err}");

        let asked = std::cell::Cell::new(0);
        let going = || {
            asked.set(asked.get() + 1);
            asked.get() < 3
        };
        assert!(!still_loaded(going, Duration::from_secs(5)));
        assert_eq!(asked.get(), 3);
        assert!(still_loaded(|| true, Duration::ZERO));
    }

    #[test]
    fn start_leaves_a_running_daemon_alone_and_refuses_beside_one_run_by_hand() {
        assert_eq!(starting(true, true), Starting::AlreadyRunning);
        assert_eq!(starting(true, false), Starting::Reload);
        assert_eq!(starting(false, false), Starting::Load);
        assert_eq!(starting(false, true), Starting::ByHand);
    }
}
