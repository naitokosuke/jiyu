//! Taking ports 80 and 443 back once whatever held them lets go
//! (requirements: 使用ポート).
//!
//! Asking stops this daemon, which is why the module reads as it does.
//! launchd binds a job's sockets once, while it loads the job, so a daemon
//! that started without them cannot gain them without the job being handed
//! to launchd again — and that means booting it out first. A wildcard bind
//! would avoid the restart but opens the port to the network and raises a
//! firewall dialog with nobody at the keyboard, which 権限境界 rules out
//! (ADR 0006). The bootout would kill the daemon mid-command, so it asks
//! launchd for a one-shot job, `jiyu daemon reload`, that outlives it.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context as _;
use jiyu_platform::service;

use super::starts;
use super::upgrade::Handover;

const EVERY: Duration = Duration::from_secs(10);

/// Twenty to thirty seconds of quiet, so that jiyu does not take the port
/// of a server on 443 in the moment between its two lives.
const SETTLED: u32 = 3;

/// Bounds the failing case, where launchd refused the sockets after all.
/// Each attempt costs a restart, so they are spread well beyond the window
/// [`super::starts`] watches.
const COOLDOWN: u64 = 15 * 60;

const CONNECT_TIMEOUT: Duration = Duration::from_millis(500);

/// A daemon launchd did not start has no job to load again and no launchd
/// to start a successor, so it would stop itself for nothing.
pub fn wanted(started_at_login: bool, has_standard_ports: bool, others_hold_the_ports: bool) -> bool {
    cfg!(any(target_os = "macos", target_os = "linux"))
        && started_at_login
        && !has_standard_ports
        && others_hold_the_ports
}

pub async fn watch(plist: PathBuf, log: PathBuf, handover: Handover) {
    let addrs = standard_addrs();
    let mut asked_at = crate::doctor::ports::asked_at();
    let mut rounds = Rounds::default();
    tracing::debug!("watching for ports 80 and 443 to be free");
    loop {
        tokio::time::sleep(EVERY).await;
        if rounds.round(nothing_listens(&addrs).await, asked_at, starts::now()) == Step::Wait {
            continue;
        }
        if cfg!(target_os = "linux") {
            tracing::info!(
                "nothing has held ports 80 and 443 for {} seconds; this daemon exits so that systemd \
                 starts one that binds them",
                EVERY.as_secs() * u64::from(SETTLED),
            );
            if let Err(err) = crate::doctor::ports::note_ask() {
                tracing::warn!(err = format!("{err:#}"), "noting the asking for the ports failed");
            }
            handover.ask();
            return;
        }
        tracing::info!(
            "nothing has held ports 80 and 443 for {} seconds; loading jiyu's LaunchAgent again to \
             take them, which stops this daemon and starts one that has them",
            EVERY.as_secs() * u64::from(SETTLED),
        );
        let (this_plist, this_log) = (plist.clone(), log.clone());
        match tokio::task::spawn_blocking(move || ask(&this_plist, &this_log)).await {
            Ok(Ok(())) => return,
            Ok(Err(err)) => tracing::error!(
                err = format!("{err:#}"),
                "asking launchd for ports 80 and 443 failed; jiyu keeps serving without them, and `jiyu doctor --fix` asks again"
            ),
            Err(err) => {
                tracing::error!(%err, "asking launchd for ports 80 and 443 panicked");
                return;
            }
        }
        // Written down before it failed, so reading it again is what holds
        // the next round off.
        asked_at = crate::doctor::ports::asked_at();
        rounds = Rounds::default();
    }
}

fn ask(plist: &Path, log: &Path) -> anyhow::Result<()> {
    crate::doctor::ports::note_ask()?;
    let job = service::Reload {
        program: std::env::current_exe().context("finding the binary this daemon runs from")?,
        log: log.to_path_buf(),
        environment: crate::init::environment(),
    };
    if let Some(dir) = plist.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    service::write_plist(plist, &job.plist()).with_context(|| format!("writing {}", plist.display()))?;
    // launchd still holds a reloader from an earlier attempt, and would
    // refuse a second job under the same label.
    if service::reload_is_loaded()
        && let Err(err) = service::bootout_reload()?
    {
        tracing::warn!(%err, label = service::RELOAD_LABEL, "launchd would not let go of the last reloader");
    }
    // This start is one jiyu asked for, so it is not held against the
    // daemon that takes over. Left to the last moment, because a note
    // nothing spends is one the next crash spends instead.
    starts::note_planned_exit();
    let refused = match service::bootstrap(plist) {
        Ok(Ok(())) => return Ok(()),
        Ok(Err(err)) => anyhow::anyhow!("launchd refused {}: {err}", plist.display()),
        Err(err) => anyhow::Error::new(err),
    };
    starts::withdraw_planned_exit();
    Err(refused)
}

fn standard_addrs() -> [SocketAddr; 4] {
    const V4: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
    const V6: IpAddr = IpAddr::V6(Ipv6Addr::LOCALHOST);
    [
        SocketAddr::new(V4, 443),
        SocketAddr::new(V6, 443),
        SocketAddr::new(V4, 80),
        SocketAddr::new(V6, 80),
    ]
}

/// Connecting is the only question this machine answers truthfully: a bind
/// on 443 fails with `EACCES` whether or not anything holds it, and listing
/// the listeners shows only this user's own processes, so a port held by
/// another user would read as free (see `crate::doctor::ports`).
pub(super) async fn nothing_listens(addrs: &[SocketAddr]) -> bool {
    for addr in addrs {
        match tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::TcpStream::connect(addr)).await {
            Ok(Ok(_)) => {
                tracing::trace!(%addr, "something still holds a standard port");
                return false;
            }
            Ok(Err(_)) => {}
            Err(_) => {
                tracing::debug!(%addr, "a standard port did not answer or refuse; counting it held");
                return false;
            }
        }
    }
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Wait,
    Ask,
}

#[derive(Debug, Default)]
struct Rounds {
    free: u32,
}

impl Rounds {
    fn round(&mut self, free: bool, asked_at: u64, now: u64) -> Step {
        if !free {
            self.free = 0;
            return Step::Wait;
        }
        self.free = self.free.saturating_add(1);
        if self.free < SETTLED || now < asked_at.saturating_add(COOLDOWN) {
            return Step::Wait;
        }
        Step::Ask
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_780_000_000;

    const ATTEMPTS: u32 = 10;

    #[tokio::test]
    async fn a_port_is_held_while_something_listens_on_it_and_free_after() {
        // The second half races the machine: a port this test lets go of
        // belongs to whoever asks for one next, so an attempt that finds
        // something listening there is spent rather than failed.
        for _ in 0..ATTEMPTS {
            let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                .await
                .expect("a port to stand in for 443");
            let addr = listener.local_addr().unwrap();
            assert!(
                !nothing_listens(&[addr]).await,
                "something is listening on {addr}"
            );

            drop(listener);
            if nothing_listens(&[addr]).await {
                return;
            }
        }
        panic!(
            "each of {ATTEMPTS} ports this test let go of was still answering when it asked; \
             either jiyu never finds a port free, or this machine hands every released port \
             straight to something else"
        );
    }

    #[test]
    fn ports_that_stay_free_are_asked_for() {
        let mut rounds = Rounds::default();
        for _ in 1..SETTLED {
            assert_eq!(rounds.round(true, 0, NOW), Step::Wait);
        }
        assert_eq!(rounds.round(true, 0, NOW), Step::Ask);
    }

    #[test]
    fn a_port_that_comes_back_ends_the_run() {
        let mut rounds = Rounds::default();
        for _ in 1..SETTLED {
            assert_eq!(rounds.round(true, 0, NOW), Step::Wait);
        }
        assert_eq!(rounds.round(false, 0, NOW), Step::Wait);
        for _ in 1..SETTLED {
            assert_eq!(rounds.round(true, 0, NOW), Step::Wait);
        }
        assert_eq!(rounds.round(true, 0, NOW), Step::Ask);
    }

    #[test]
    fn an_asking_just_made_holds_the_next_one_off() {
        let mut rounds = Rounds::default();
        let asked_at = NOW - 60;
        for _ in 0..SETTLED * 4 {
            assert_eq!(
                rounds.round(true, asked_at, NOW),
                Step::Wait,
                "a minute after the last asking is too soon for another"
            );
        }
        assert_eq!(
            rounds.round(true, asked_at, asked_at + COOLDOWN),
            Step::Ask,
            "once the cooldown is out, the ports are still owed"
        );
    }

    #[test]
    fn only_a_launchd_daemon_without_the_ports_looks_for_them() {
        assert!(wanted(true, false, true));
        assert!(
            !wanted(true, true, true),
            "a daemon that has the ports must not look"
        );
        assert!(
            !wanted(false, false, true),
            "without a service manager there is no successor"
        );
        assert!(
            !wanted(true, false, false),
            "ports nothing holds, refused for want of a capability, come back no sooner for a restart"
        );
    }
}
