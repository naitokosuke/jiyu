//! Taking ports 80 and 443 back once whatever held them lets go
//! (docs/requirements.md, 使用ポート: 標準ポートを使えるようになったら、
//! 利用者の操作なしに標準ポートへ戻し、割り当てを再開する).
//!
//! While jiyu does not have the standard ports it hands out no URLs at all
//! (ADR 0006, as amended): every dev server found is held rather than
//! named, and the core names them all the moment the `Standard ports` row
//! of the degradation table turns `Ok` (`super::state`). This module is
//! what makes that row turn.
//!
//! ## Why this stops the daemon
//!
//! The ports are not jiyu's to bind. launchd binds them, because on macOS
//! a bind to `127.0.0.1:443` needs root and a socket handed over by launchd
//! does not (ADR 0006). The other route the ADR describes, a wildcard bind
//! of `0.0.0.0:443`, does work without root — and is the one route a
//! running daemon could take by itself — but it is the route the ADR turned
//! down: it opens the port to the network, and where the application
//! firewall is on it asks the user to allow incoming connections. A dialog
//! may only follow a command the user just ran (docs/requirements.md,
//! 権限境界), and a daemon that raises one while nobody is at the keyboard
//! is the opposite of what this requirement asks for.
//!
//! So launchd it is, and launchd binds the sockets of a job's `Sockets`
//! entry while it loads the job, once. `launch_activate_socket` hands over
//! what was bound then and can add nothing later, and `launchctl bootstrap`
//! refuses a job launchd already holds. A daemon that started without the
//! ports therefore cannot gain them: the plist has to be handed to launchd
//! again, and that means the job is booted out first, which is the daemon
//! being stopped.
//!
//! The requirement forbids an action by the user, not a restart. So the
//! restart happens, and jiyu asks for it itself, where today it waits for
//! the user to run `jiyu doctor --fix`. Booting its own job out would stop
//! the daemon in the middle of the two commands, so the daemon asks launchd
//! for a one-shot job of its own — `jiyu daemon reload`
//! (`jiyu_platform::service::RELOAD_LABEL`) — which launchd keeps alive
//! across the bootout and which loads the daemon again.
//!
//! What the restart costs here is close to nothing, and less than the
//! handover of ADR 0019 costs: a daemon without the standard ports has
//! handed out no URLs in its whole life, so the proxy is carrying no
//! traffic to cut. What it drops is the control API's open event streams
//! (`jiyu watch`), which reconnect, and the names kept for the servers it
//! was holding back — those are on disk, and the servers themselves are
//! found again by the next round of detection and named with the names they
//! would have had (ADR 0017).
//!
//! ## What keeps it from becoming a loop
//!
//! A daemon that has the ports never looks for them: [`wanted`] is false
//! and the watcher below is never spawned, so the ordinary case costs
//! nothing at all — no timer, no task, no syscall.
//!
//! A daemon that does look asks only when the ports have been free for
//! [`SETTLED`] rounds in a row, so a server being restarted on port 443
//! does not lose its port to jiyu in the second it is down, and only when
//! the last asking was more than [`COOLDOWN`] ago. The last asking is
//! written to disk before it happens (`crate::doctor::ports::note_ask`),
//! because the asking is what stops the daemon that would otherwise
//! remember it, so a run of daemons that each ask and each fail is spaced
//! out by that cooldown rather than by how fast launchd can restart them.
//! The count of starts is the backstop under all of this (`super::starts`),
//! not the design.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use jiyu_platform::service;

use super::starts;

/// How often the ports are looked at while jiyu does not have them.
///
/// Each round is a connection attempt per standard port, which is a
/// syscall or two and no scan of anything, so the interval is not set by
/// what it costs jiyu. It is set by what the round does to whoever holds
/// the port: they see a connection opened and closed with nothing sent,
/// and ten seconds is seldom enough to be noise in their log.
const EVERY: Duration = Duration::from_secs(10);

/// How many rounds in a row must find the ports free before jiyu asks
/// launchd for them.
///
/// Three rounds is twenty to thirty seconds of quiet. The case it is for is
/// a server on port 443 being restarted: in the moment between its two
/// lives the port is free, and jiyu taking it then would leave the server
/// unable to start and the user with a problem they did not have. It is
/// also what makes a port that flaps cost jiyu nothing.
const SETTLED: u32 = 3;

/// How long jiyu waits after asking launchd for the ports before it asks
/// again, in seconds.
///
/// An asking that works needs no second one, so this bounds the failing
/// case: launchd refused the sockets after all, because something took the
/// ports in the moment between the last round and the bootstrap. Each
/// attempt costs a restart, and nothing about the machine is likely to have
/// changed a minute later, so they are spread out well beyond the window
/// [`super::starts`] watches.
const COOLDOWN: u64 = 15 * 60;

/// How long a connection to a standard port may hang before the port counts
/// as held.
///
/// On a loopback a port with nothing behind it refuses at once. Anything
/// slower than this is a listener that is not accepting — a full backlog, a
/// hung server — which is still a listener, and asking launchd for its port
/// would only spend a restart to be refused.
const CONNECT_TIMEOUT: Duration = Duration::from_millis(500);

/// Whether this daemon should look for the standard ports at all.
///
/// Only a daemon that does not have them, and only one launchd started: one
/// started by hand has no job to load again, and no launchd to start a
/// successor, so it would stop itself for nothing. A daemon that has the
/// ports is the ordinary case, and it must not spend a thing on looking for
/// what it holds.
pub fn wanted(started_at_login: bool, has_standard_ports: bool) -> bool {
    cfg!(target_os = "macos") && started_at_login && !has_standard_ports
}

/// Looks for the standard ports until they are free, then asks launchd for
/// them, which ends this daemon and starts one that has them.
///
/// `plist` is where the one-shot reloader's plist is written, and `log`
/// is the daemon's log, which that job writes to as well so that a reload
/// that went wrong is read beside the daemon that asked for it.
pub async fn watch(plist: PathBuf, log: PathBuf) {
    let addrs = standard_addrs();
    // Read once: within this daemon's life the only thing that writes it is
    // the asking below, and that asking is the end of this daemon.
    let mut asked_at = crate::doctor::ports::asked_at();
    let mut rounds = Rounds::default();
    tracing::debug!("watching for ports 80 and 443 to be free");
    loop {
        tokio::time::sleep(EVERY).await;
        if rounds.round(nothing_listens(&addrs).await, asked_at, starts::now()) == Step::Wait {
            continue;
        }
        tracing::info!(
            "nothing has held ports 80 and 443 for {} seconds; loading jiyu's LaunchAgent again to \
             take them, which stops this daemon and starts one that has them",
            EVERY.as_secs() * u64::from(SETTLED),
        );
        let (this_plist, this_log) = (plist.clone(), log.clone());
        match tokio::task::spawn_blocking(move || ask(&this_plist, &this_log)).await {
            // launchd has the one-shot job now, and it stops this daemon.
            Ok(Ok(())) => return,
            Ok(Err(err)) => tracing::error!(
                err = format!("{err:#}"),
                "asking launchd for ports 80 and 443 failed; jiyu keeps serving without them"
            ),
            Err(err) => {
                tracing::error!(%err, "asking launchd for ports 80 and 443 panicked");
                return;
            }
        }
        // The asking was written down before it failed, so reading it again
        // is what holds the next one off rather than letting this round
        // repeat every ten seconds.
        asked_at = crate::doctor::ports::asked_at();
        rounds = Rounds::default();
    }
}

/// Hands launchd the one-shot job that loads the daemon's `LaunchAgent`
/// again. Blocking: it writes a file and runs `launchctl`.
fn ask(plist: &Path, log: &Path) -> anyhow::Result<()> {
    crate::doctor::ports::note_ask()?;
    let job = service::Reload {
        program: std::env::current_exe()?,
        log: log.to_path_buf(),
        environment: crate::init::environment(),
    };
    if let Some(dir) = plist.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(plist, job.plist())?;
    // A reloader from an earlier attempt has run and exited, and launchd
    // holds it still: it would refuse a second job under the same label.
    if service::reload_is_loaded()
        && let Err(err) = service::bootout_reload()?
    {
        tracing::warn!(%err, "launchd would not let go of the last reloader");
    }
    // The start this leads to is one jiyu asked for, so it is not held
    // against the daemon that takes over — the same seam the handover to a
    // new binary uses, for the same reason (`super::starts::note_handover`).
    // Left to the last moment, because a note nothing spends is one the
    // next crash spends instead.
    starts::note_handover();
    match service::bootstrap(plist)? {
        Ok(()) => Ok(()),
        Err(err) => anyhow::bail!("launchd refused {}: {err}", plist.display()),
    }
}

/// The addresses launchd has to bind for jiyu (ADR 0006), with 443 first:
/// where something holds the standard ports it is usually a web server that
/// holds both, so the first address asked is the one that answers.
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

/// Whether nothing is listening on any of `addrs`, asked by trying to
/// connect and closing again at once.
///
/// Connecting is the only question this machine answers truthfully. Binding
/// the port to find out is no help, since a bind on 443 fails with `EACCES`
/// whether or not anything holds it, and listing the listeners shows only
/// this user's own processes — so a port held by another user's process,
/// which is the case the requirements call out by name, would read as free
/// and cost a restart to find out otherwise (see `crate::doctor::ports`).
///
/// Nothing is sent on a connection that is accepted, and it is closed as
/// soon as it is made.
async fn nothing_listens(addrs: &[SocketAddr]) -> bool {
    for addr in addrs {
        match tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::TcpStream::connect(addr)).await {
            Ok(Ok(_)) => {
                tracing::trace!(%addr, "something still holds a standard port");
                return false;
            }
            // Refused, or an address this machine does not have: either way
            // nothing is listening there for launchd to collide with.
            Ok(Err(_)) => {}
            Err(_) => {
                tracing::debug!(%addr, "a standard port did not answer or refuse; counting it held");
                return false;
            }
        }
    }
    true
}

/// What one round decides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Wait,
    Ask,
}

/// How many rounds in a row have found the ports free.
#[derive(Debug, Default)]
struct Rounds {
    free: u32,
}

impl Rounds {
    /// Decides one round from what the ports look like now, when jiyu last
    /// asked launchd for them, and the time.
    ///
    /// A clock that moved backwards leaves `asked_at` in the future and
    /// keeps jiyu waiting. That is the harmless direction: the ports are
    /// taken at the next login at the latest, while asking on a clock that
    /// says nothing is the direction that costs restarts.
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

    /// Midway through 2026, so that the cooldown arithmetic is done on the
    /// kind of number the daemon really sees.
    const NOW: u64 = 1_780_000_000;

    /// How many ports the test below may ask about before it gives up.
    ///
    /// Each attempt is lost only if something else on the machine took the
    /// port in the moment between, which is rare enough that a run losing
    /// all ten of them is not the machine's doing any more.
    const ATTEMPTS: u32 = 10;

    /// The question the whole module turns on, asked of a real socket: a
    /// port with a listener on it is held, and the same port is free as
    /// soon as the listener is gone.
    #[tokio::test]
    async fn a_port_is_held_while_something_listens_on_it_and_free_after() {
        // Half of this is the test's to arrange: while it holds the
        // listener, nothing can take the port away and the answer must be
        // "held". The other half races the machine, and no port can be
        // kept free to ask about — a port this test lets go of belongs to
        // whoever asks for one next. Something listening there a
        // millisecond later is jiyu answering rightly about the port and
        // saying nothing about what the test meant to ask, so that attempt
        // is spent rather than failed and the question is put to another
        // port. Taking the port back to find out which it was is no help:
        // it says who holds the port now, not who held it while the
        // question was being answered, and a process that took the port
        // and let it go again reads the same as one that was never there.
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

    /// The point of the module: ports that stay free bring jiyu back to
    /// them without anybody asking it to.
    #[test]
    fn ports_that_stay_free_are_asked_for() {
        let mut rounds = Rounds::default();
        for _ in 1..SETTLED {
            assert_eq!(rounds.round(true, 0, NOW), Step::Wait);
        }
        assert_eq!(rounds.round(true, 0, NOW), Step::Ask);
    }

    /// A port free for a moment is a server being restarted, not a port
    /// jiyu may take: the run has to start again from nothing.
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

    /// The guard against a daemon that stops itself over and over: the
    /// asking outlives the daemon that did it, and the one that follows
    /// waits out the rest of the cooldown before asking again.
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

    /// The ordinary case costs nothing because nothing runs: a daemon with
    /// the ports, and one launchd did not start, both leave this alone.
    #[test]
    fn only_a_launchd_daemon_without_the_ports_looks_for_them() {
        assert_eq!(wanted(true, false), cfg!(target_os = "macos"));
        assert!(!wanted(true, true), "a daemon that has the ports must not look");
        assert!(!wanted(false, false), "without launchd there is no job to load");
    }
}
