//! What has ports 80 and 443 when launchd could not give them to jiyu
//! (ADR 0006, requirements: 使用ポート).
//!
//! Two things can be said about that, and neither is at hand when `jiyu
//! doctor` runs. launchd gives its reason once, to the `launchctl
//! bootstrap` that asked for the sockets, which is `jiyu init` or `jiyu
//! doctor --fix`; the daemon `doctor` is diagnosing was started by launchd
//! at some earlier login, and nothing asks launchd again in between. So
//! the reason is written down when it is heard, or it is lost. The holder
//! is read live instead, because the process listening now is the one
//! worth naming now.
//!
//! What can be read live is only this user's own processes: without
//! privilege macOS says nothing about another user's sockets, and
//! `listening_tcp` walks the pids of this user for that reason. Binding
//! the port to find out is no help either, since a bind on 443 fails with
//! EACCES whether or not anything holds it. Where the holder cannot be
//! seen, the report says so and says why, because "another user on this
//! machine has it" tells the user to go and ask an administrator, and a
//! hedge tells them nothing (#107).

use std::fmt::Write as _;
use std::path::PathBuf;

use jiyu_platform::listen::ListeningSocket;
use serde::{Deserialize, Serialize};

use crate::store::{read_json_or_default, write_json};

/// The ports jiyu asks launchd for (ADR 0006).
const STANDARD: [u16; 2] = [80, 443];

/// What is known about the standard ports between one asking and the next.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Refusal {
    /// launchd's own words. Empty when it opened the ports, so that
    /// freeing a port and fixing it again leaves nothing stale behind.
    message: String,
    /// When the daemon last loaded the `LaunchAgent` again by itself to ask
    /// for the ports, in seconds since the Unix epoch, or zero for never.
    ///
    /// It is written here because it has to outlive the daemon that wrote
    /// it: the asking is what stops that daemon, and the one that takes its
    /// place is the one that must not ask again straight away
    /// (`jiyu::daemon::retake`).
    #[serde(default)]
    asked_at: u64,
}

fn path() -> anyhow::Result<PathBuf> {
    Ok(jiyu_platform::paths::data_dir()?.join("ports.json"))
}

fn load() -> Refusal {
    path().map(|path| read_json_or_default(&path)).unwrap_or_default()
}

/// Writes down what launchd said when it refused the standard ports, or
/// clears it when it opened them. For whoever loaded the `LaunchAgent`.
pub(crate) fn record(refusal: Option<&str>) -> anyhow::Result<()> {
    let mut kept = load();
    refusal.unwrap_or_default().trim().clone_into(&mut kept.message);
    write_json(&path()?, &kept)?;
    Ok(())
}

/// Writes down that jiyu is about to ask launchd for the ports by itself.
///
/// Written before the asking rather than after it, because what it guards
/// against is asking over and over, and an attempt that ends in a daemon
/// too broken to write anything down is exactly the attempt that must not
/// be repeated at once.
pub(crate) fn note_ask() -> anyhow::Result<()> {
    let mut kept = load();
    kept.asked_at = crate::daemon::starts::now();
    write_json(&path()?, &kept)?;
    Ok(())
}

/// When jiyu last asked by itself, or zero if it never has.
pub(crate) fn asked_at() -> u64 {
    load().asked_at
}

fn recorded() -> Option<String> {
    let message = load().message;
    (!message.is_empty()).then_some(message)
}

/// Why jiyu does not have the standard ports, as this machine will tell it.
///
/// The full listing of listeners walks every file descriptor of every
/// process of this user, which is why it runs only here, where the ports
/// are already known to be missing, and not on every `jiyu doctor`.
pub(crate) fn explanation() -> String {
    let sockets = jiyu_platform::listen::listening_tcp().unwrap_or_default();
    explain(recorded().as_deref(), &holders(sockets))
}

/// This user's processes that are in jiyu's way on a standard port.
///
/// launchd binds 127.0.0.1 and `::1` (ADR 0006), and macOS lets a wildcard
/// bind take those addresses with them, so a listener on a loopback or on
/// the wildcard is a holder and one bound to a LAN address of its own is
/// not.
fn holders(sockets: Vec<ListeningSocket>) -> Vec<ListeningSocket> {
    sockets
        .into_iter()
        .filter(|socket| {
            STANDARD.contains(&socket.addr.port())
                && (socket.addr.ip().is_loopback() || socket.addr.ip().is_unspecified())
        })
        .collect()
}

/// The clause the `Standard ports` finding ends with.
fn explain(refusal: Option<&str>, holders: &[ListeningSocket]) -> String {
    // One entry per process, so a server holding both ports is named once.
    let mut named: Vec<(u32, String, Vec<u16>)> = Vec::new();
    let mut unseen: Vec<u16> = Vec::new();
    for port in STANDARD {
        let Some(holder) = holders.iter().find(|socket| socket.addr.port() == port) else {
            unseen.push(port);
            continue;
        };
        match named.iter_mut().find(|(pid, _, _)| *pid == holder.pid) {
            Some((_, _, ports)) => ports.push(port),
            None => named.push((holder.pid, program(holder), vec![port])),
        }
    }

    let mut parts: Vec<String> = Vec::new();
    if !named.is_empty() {
        let held: Vec<String> = named
            .iter()
            .map(|(pid, program, ports)| format!("{} held by {program} (pid {pid})", which(ports)))
            .collect();
        let whose = if named.len() == 1 {
            "a process of yours"
        } else {
            "processes of yours"
        };
        parts.push(format!("{}, {whose}", held.join(", ")));
    }
    if !unseen.is_empty() {
        parts.push(unexplained(refusal, &unseen));
    }
    parts.join("; ")
}

/// What is left to say about a standard port no process of this user has.
fn unexplained(refusal: Option<&str>, unseen: &[u16]) -> String {
    let one = unseen.len() == 1;
    let them = if one { "it" } else { "them" };
    let whose = if one { "whose it is" } else { "whose they are" };
    let mut out = format!("nothing of yours listens on {}", which(unseen));
    match refusal {
        // The one refusal that says some other process is on the port,
        // rather than something being wrong with the plist or the session.
        Some(message) if in_use(message) => {
            let lsof: Vec<String> = unseen.iter().map(|port| format!("-iTCP:{port}")).collect();
            let _ = write!(
                out,
                ", so another user on this machine has {them}; launchd said \"{message}\", \
                 and only an administrator can see {whose} (sudo lsof -nP {} -sTCP:LISTEN)",
                lsof.join(" ")
            );
        }
        Some(message) => {
            let _ = write!(out, "; launchd refused {them} with \"{message}\"");
        }
        None => {
            let _ = write!(
                out,
                ", and launchd's reason was not kept, so nothing here can see what has {them}; \
                 `jiyu doctor --fix` asks launchd again and writes down its answer"
            );
        }
    }
    out
}

/// launchd reports the errno of the bind it could not make by the words
/// `strerror` gives it, so `EADDRINUSE` arrives as this phrase.
fn in_use(message: &str) -> bool {
    message.to_ascii_lowercase().contains("address already in use")
}

fn which(ports: &[u16]) -> String {
    let ports: Vec<String> = ports.iter().map(u16::to_string).collect();
    match ports.as_slice() {
        [one] => format!("port {one}"),
        _ => format!("ports {}", ports.join(" and ")),
    }
}

/// What to call the holder. `proc_name` truncates at sixteen characters,
/// and gives nothing at all for a process that ended between the listing
/// and the question, so the executable's own name stands in for it.
fn program(socket: &ListeningSocket) -> String {
    if !socket.process_name.is_empty() {
        return socket.process_name.clone();
    }
    std::path::Path::new(&socket.executable).file_name().map_or_else(
        || "a program with no name".to_owned(),
        |name| name.to_string_lossy().into_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const IN_USE: &str = "Bootstrap failed: 48: Address already in use";

    fn socket(pid: u32, name: &str, addr: &str) -> ListeningSocket {
        ListeningSocket {
            pid,
            process_name: name.to_owned(),
            executable: format!("/usr/local/bin/{name}"),
            addr: addr.parse().expect("a socket address"),
        }
    }

    /// The case jiyu can settle on its own: the user left something of
    /// their own on the ports, so the report names it instead of guessing.
    #[test]
    fn a_holder_of_this_users_own_is_named_with_its_pid() {
        let holders = [
            socket(4210, "caddy", "127.0.0.1:80"),
            socket(4210, "caddy", "127.0.0.1:443"),
        ];
        let detail = explain(Some(IN_USE), &holders);
        assert_eq!(
            detail,
            "ports 80 and 443 held by caddy (pid 4210), a process of yours"
        );

        let two = explain(
            Some(IN_USE),
            &[
                socket(12, "caddy", "127.0.0.1:80"),
                socket(34, "nginx", "[::1]:443"),
            ],
        );
        assert_eq!(
            two,
            "port 80 held by caddy (pid 12), port 443 held by nginx (pid 34), processes of yours"
        );
    }

    /// The case the requirement calls out by name: another user's jiyu, or
    /// anything else of theirs, which macOS will not show this user. Saying
    /// so is worth a line, because the next step is to ask an administrator.
    #[test]
    fn a_holder_this_user_cannot_see_is_said_to_belong_to_another_user() {
        let detail = explain(Some(IN_USE), &[]);
        assert_eq!(
            detail,
            "nothing of yours listens on ports 80 and 443, so another user on this machine has \
             them; launchd said \"Bootstrap failed: 48: Address already in use\", and only an \
             administrator can see whose they are (sudo lsof -nP -iTCP:80 -iTCP:443 -sTCP:LISTEN)"
        );
        assert!(!detail.contains("may be"), "no hedge is left: {detail}");
    }

    /// A refusal that is not a busy port is quoted rather than read as one:
    /// launchd turns a plist or a session down for reasons of its own, and
    /// blaming another user for those would be a new guess.
    #[test]
    fn another_refusal_is_quoted_as_launchd_gave_it() {
        let detail = explain(
            Some("Bootstrap failed: 125: Domain does not support specified action"),
            &[],
        );
        assert!(detail.contains("launchd refused them with"), "{detail}");
        assert!(detail.contains("Domain does not support"), "{detail}");
        assert!(!detail.contains("another user"), "{detail}");
    }

    /// Nothing of this user's, and no reason kept, which is what a plist
    /// installed by an older jiyu leaves behind. The report says both, and
    /// what would get an answer, rather than guessing at a program.
    #[test]
    fn with_nothing_to_go_on_the_report_says_so_and_says_why() {
        let detail = explain(None, &[]);
        assert_eq!(
            detail,
            "nothing of yours listens on ports 80 and 443, and launchd's reason was not kept, \
             so nothing here can see what has them; `jiyu doctor --fix` asks launchd again and \
             writes down its answer"
        );
    }

    /// One port named and one not, which is what a stray container that
    /// publishes only 443 looks like.
    #[test]
    fn a_port_with_a_holder_and_one_without_are_both_reported() {
        let detail = explain(Some(IN_USE), &[socket(12, "caddy", "127.0.0.1:80")]);
        assert!(
            detail.starts_with("port 80 held by caddy (pid 12), a process of yours; "),
            "{detail}"
        );
        assert!(
            detail.contains("nothing of yours listens on port 443"),
            "{detail}"
        );
        assert!(detail.contains("-iTCP:443 -sTCP:LISTEN"), "{detail}");
    }

    /// launchd binds the loopbacks, and a wildcard bind takes those with
    /// it, so only those are in jiyu's way.
    #[test]
    fn only_a_listener_that_is_in_jiyus_way_counts_as_a_holder() {
        let sockets = vec![
            socket(1, "wildcard", "0.0.0.0:443"),
            socket(2, "loopback", "127.0.0.1:80"),
            socket(3, "lan", "192.168.1.5:443"),
            socket(4, "fallback", "127.0.0.1:8443"),
        ];
        let kept: Vec<u32> = holders(sockets).iter().map(|socket| socket.pid).collect();
        assert_eq!(kept, vec![1, 2]);
    }

    /// A process macOS would not name is still worth a pid and a path.
    #[test]
    fn a_holder_without_a_name_falls_back_to_its_executable() {
        let mut nameless = socket(7, "podman", "127.0.0.1:443");
        nameless.process_name = String::new();
        assert!(
            explain(None, &[nameless]).contains("podman (pid 7)"),
            "the executable stands in for the name"
        );
    }
}
