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

use std::fmt::Write as _;
use std::path::PathBuf;

use jiyu_platform::listen::ListeningSocket;
use serde::{Deserialize, Serialize};

use crate::store::{read_json_or_default, write_json};

const STANDARD: [u16; 2] = [80, 443];

#[derive(Debug, Default, Serialize, Deserialize)]
struct Refusal {
    message: String,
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
    path().map_or_default(|path| read_json_or_default(&path))
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn record(refusal: Option<&str>) -> anyhow::Result<()> {
    let mut kept = load();
    refusal.unwrap_or_default().trim().clone_into(&mut kept.message);
    write_json(&path()?, &kept)?;
    Ok(())
}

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

pub(crate) fn asked_at() -> u64 {
    load().asked_at
}

fn recorded() -> Option<String> {
    let message = load().message;
    (!message.is_empty()).then_some(message)
}

/// The full listing of listeners walks every file descriptor of every
/// process of this user, which is why it runs only here, where the ports
/// are already known to be missing, and not on every `jiyu doctor`.
pub(crate) fn explanation() -> String {
    let sockets = jiyu_platform::listen::listening_tcp().unwrap_or_default();
    explain(recorded().as_deref(), &holders(sockets))
}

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

pub(crate) fn held_by_this_user() -> Option<String> {
    let sockets = jiyu_platform::listen::listening_tcp().unwrap_or_default();
    name_holders(&holders(sockets)).0
}

fn explain(refusal: Option<&str>, holders: &[ListeningSocket]) -> String {
    let (named, unseen) = name_holders(holders);
    let mut parts: Vec<String> = named.into_iter().collect();
    if !unseen.is_empty() {
        parts.push(unexplained(refusal, &unseen));
    }
    parts.join("; ")
}

fn name_holders(holders: &[ListeningSocket]) -> (Option<String>, Vec<u16>) {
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

    if named.is_empty() {
        return (None, unseen);
    }
    let held: Vec<String> = named
        .iter()
        .map(|(pid, program, ports)| format!("{} held by {program} (pid {pid})", which(ports)))
        .collect();
    let whose = if named.len() == 1 {
        "a process of yours"
    } else {
        "processes of yours"
    };
    (Some(format!("{}, {whose}", held.join(", "))), unseen)
}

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
pub(crate) fn program(socket: &ListeningSocket) -> String {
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

#[cfg(test)]
mod file_contract {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_refusal_is_pinned() {
        let refusal = Refusal {
            message: "Bootstrap failed: 48: Address already in use".to_owned(),
            asked_at: 1_700_000_000,
        };
        assert_eq!(
            serde_json::to_value(&refusal).unwrap(),
            json!({"message": "Bootstrap failed: 48: Address already in use", "asked_at": 1_700_000_000})
        );
        assert_eq!(
            serde_json::to_value(Refusal::default()).unwrap(),
            json!({"message": "", "asked_at": 0})
        );
    }

    #[test]
    fn a_refusal_written_before_the_asking_was_noted_still_reads() {
        let refusal: Refusal =
            serde_json::from_value(json!({"message": "Bootstrap failed: 5: Input/output error"})).unwrap();
        assert_eq!(refusal.message, "Bootstrap failed: 5: Input/output error");
        assert_eq!(refusal.asked_at, 0);
    }
}
