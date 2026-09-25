//! Turning listening sockets into dev server candidates, and excluding the
//! ones that are clearly not dev servers before anything connects to them.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;

pub use jiyu_core::server::ServerId;
use jiyu_platform::listen::{ListeningSocket, ProcessInfo};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub id: ServerId,
    pub process_name: String,
    /// Path of the executable; empty when it could not be read.
    pub executable: String,
    /// Addresses the server listens on, sorted.
    pub addrs: BTreeSet<IpAddr>,
    pub cwd: Option<PathBuf>,
    /// When the listening process started, to the microsecond, which is
    /// what tells it from a later process wearing the same pid; `None`
    /// where the platform cannot say. The name a dev server is given is
    /// recorded against this (#135).
    pub started_at: Option<u64>,
}

impl Candidate {
    /// The address to connect to. Wildcard listeners are reached through the
    /// loopback address of the same family, and IPv4 is preferred.
    pub fn connect_addr(&self) -> SocketAddr {
        let has = |ip: IpAddr| self.addrs.contains(&ip);
        let ip = if has(Ipv4Addr::LOCALHOST.into()) || has(Ipv4Addr::UNSPECIFIED.into()) {
            Ipv4Addr::LOCALHOST.into()
        } else if has(Ipv6Addr::LOCALHOST.into()) || has(Ipv6Addr::UNSPECIFIED.into()) {
            Ipv6Addr::LOCALHOST.into()
        } else {
            *self.addrs.first().expect("a candidate has at least one address")
        };
        SocketAddr::new(ip, self.id.port)
    }
}

/// Why a listening process gets no URL. Shown by `jiyu ls --all`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Exclusion {
    /// The jiyu daemon itself.
    OwnProcess,
    /// Owned by another user; jiyu serves only the current user's servers.
    OtherUser,
    /// A port published by Docker.
    Docker,
    /// A known non-HTTP service (a database, a cache, a language server).
    KnownService { name: String },
    /// A port a runtime opens for a debugger rather than for the application.
    Debugger { name: String },
    /// The working directory could not be read, so the server cannot be named.
    UnknownDirectory,
    /// Matched the user's ignore list in the config file.
    Ignored { rule: String },
    /// Not started by a registered command (ADR 0023). Carries the command
    /// lines of the process and its ancestors, so the user can see what to
    /// register.
    NotRegistered { commands: Vec<String> },
    /// The process wrote a title of its own over the region that held its
    /// command line, so there is nothing left saying what it ran, and no
    /// command to register (#127). Carries the title, which is all it says
    /// about itself.
    Renamed { title: String },
}

impl std::fmt::Display for Exclusion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Exclusion::OwnProcess => write!(f, "the jiyu daemon itself"),
            Exclusion::OtherUser => write!(f, "owned by another user"),
            Exclusion::Docker => write!(f, "published by Docker"),
            Exclusion::KnownService { name } => write!(
                f,
                "known non-HTTP service ({name}); an explicit start does not overrule this \
                 → tie the port with `jiyu register`"
            ),
            Exclusion::Debugger { name } => write!(f, "a debugger port ({name})"),
            Exclusion::UnknownDirectory => write!(f, "working directory could not be read"),
            Exclusion::Ignored { rule } => write!(f, "ignored by the config ({rule})"),
            Exclusion::NotRegistered { commands } => {
                write!(f, "not started by a registered command")?;
                if let Some(ran) = commands.first() {
                    write!(f, " (ran: {ran}")?;
                    if let Some(under) = commands.get(1) {
                        write!(f, ", under: {under}")?;
                    }
                    write!(f, ")")?;
                }
                Ok(())
            }
            Exclusion::Renamed { title } => write!(
                f,
                "does not say what it ran; it renamed itself \"{title}\" \
                 → start it with `jiyu run`, or tie the port with `jiyu register`"
            ),
        }
    }
}

/// Process names of Docker's port forwarders.
const DOCKER_PROCESSES: &[&str] = &[
    "com.docker.backend",
    "com.docker.vpnkit",
    "vpnkit",
    "docker-proxy",
];

/// Process names of services that are not HTTP. Probing some of them logs
/// warnings (Redis reports a possible attack), so they are never contacted.
///
/// A name here decides before anything the user said is read, and nothing
/// the user says overrules it but `jiyu register` (#151). What makes that
/// safe is the rule for getting on the list: only a name that means one
/// service, never the name of a runtime. `beam.smp` was on the list and is
/// not such a name — it is what every BEAM process runs under — so it ruled
/// out Phoenix, Plug, Bandit and Livebook along with the broker, and ruled
/// them out here, before the registered command and the `jiyu run` mark
/// were looked at (#146). The test below holds the list to that rule.
const KNOWN_SERVICES: &[&str] = &[
    "postgres",
    "postmaster",
    "mysqld",
    "mariadbd",
    "redis-server",
    "valkey-server",
    "mongod",
    "memcached",
    "rabbitmq-server",
    "epmd",
    "rust-analyzer",
    "gopls",
    "sshd",
];

/// Default ports of the services above, for processes with other names
/// (a database started through a wrapper, for example).
///
/// `rabbitmq-server` has three of them because the node it starts is a
/// `beam.smp`, whose name says nothing: 5672 is AMQP, 25672 is distribution,
/// 15672 is the management plugin, the one that matters — it answers HTTP,
/// so nothing downstream would tell it from a dev server.
const KNOWN_SERVICE_PORTS: &[(u16, &str)] = &[
    (5432, "postgres"),
    (3306, "mysql"),
    (6379, "redis"),
    (27017, "mongodb"),
    (11211, "memcached"),
    (5672, "rabbitmq"),
    (15672, "rabbitmq management"),
    (25672, "rabbitmq distribution"),
    (4369, "epmd"),
];

/// Ports a runtime opens for a debugger to attach to, not for the
/// application. They speak HTTP and WebSocket, so answering a probe does not
/// tell them apart from a dev server, and a dev server started with the flag
/// listens on both at once.
const DEBUGGER_PORTS: &[(u16, &str)] = &[
    (9229, "node --inspect"),
    (9230, "node --inspect-brk"),
    (6499, "node worker thread"),
];

/// Groups `sockets` by process and port, and splits them into candidates
/// and exclusions.
///
/// `processes` holds the owner and working directory of each PID; PIDs
/// missing from it have exited and are dropped.
pub fn sort(
    sockets: &[ListeningSocket],
    processes: &BTreeMap<u32, ProcessInfo>,
    own_pid: u32,
    own_uid: u32,
) -> (Vec<Candidate>, Vec<(Candidate, Exclusion)>) {
    let mut grouped: BTreeMap<ServerId, Candidate> = BTreeMap::new();
    for socket in sockets {
        let id = ServerId {
            pid: socket.pid,
            port: socket.addr.port(),
        };
        let Some(info) = processes.get(&socket.pid) else {
            continue;
        };
        grouped
            .entry(id)
            .or_insert_with(|| Candidate {
                id,
                process_name: socket.process_name.clone(),
                executable: socket.executable.clone(),
                addrs: BTreeSet::new(),
                cwd: info.cwd.clone(),
                started_at: info.started_at,
            })
            .addrs
            .insert(socket.addr.ip());
    }

    let mut candidates = Vec::new();
    let mut excluded = Vec::new();
    for (id, candidate) in grouped {
        let uid = processes.get(&id.pid).and_then(|info| info.uid);
        match exclusion(&candidate, uid, own_pid, own_uid) {
            Some(reason) => excluded.push((candidate, reason)),
            None => candidates.push(candidate),
        }
    }
    (candidates, excluded)
}

fn exclusion(candidate: &Candidate, uid: Option<u32>, own_pid: u32, own_uid: u32) -> Option<Exclusion> {
    if candidate.id.pid == own_pid {
        return Some(Exclusion::OwnProcess);
    }
    if uid != Some(own_uid) {
        return Some(Exclusion::OtherUser);
    }
    let Some(cwd) = &candidate.cwd else {
        return Some(Exclusion::UnknownDirectory);
    };
    let name = candidate.process_name.as_str();
    if DOCKER_PROCESSES.contains(&name) {
        return Some(Exclusion::Docker);
    }
    if KNOWN_SERVICES.contains(&name) {
        return Some(Exclusion::KnownService {
            name: name.to_owned(),
        });
    }
    if let Some((_, name)) = KNOWN_SERVICE_PORTS
        .iter()
        .find(|(port, _)| *port == candidate.id.port)
    {
        return Some(Exclusion::KnownService {
            name: (*name).to_owned(),
        });
    }
    if let Some((_, name)) = DEBUGGER_PORTS.iter().find(|(port, _)| *port == candidate.id.port) {
        return Some(Exclusion::Debugger {
            name: (*name).to_owned(),
        });
    }
    // What the process was started by decides the rest (ADR 0023); the
    // command lines are read only for the candidates that get this far.
    //
    // Everything above is decided from a name, a port and a uid, and makes
    // no system call, which is why it comes first: reading what started a
    // process costs a command line per ancestor, and putting it before this
    // would read the lineage of every `postgres`, `redis-server` and `sshd`
    // on the machines that run them.
    //
    // So an explicit start — `jiyu run`, or a registered command — does not
    // overrule a name or a port above, and that stands (#151). Nothing on
    // those lists names anything but one service, so letting the start
    // through would give nothing a URL that has none: the probe would reach
    // a database, be answered with what is not HTTP — or with nothing, and
    // then retried once a second for a minute — and exclude it one step
    // later, having logged a possible attack in Redis on the way. The way
    // out is the one ADR 0024 already gives, and `Exclusion::KnownService`
    // names it: a tie made by hand replaces whatever detection made of the
    // port.
    let _ = cwd;
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: u32 = 501;
    const DAEMON: u32 = 10;

    fn socket(pid: u32, name: &str, addr: &str) -> ListeningSocket {
        ListeningSocket {
            pid,
            process_name: name.into(),
            executable: format!("/opt/homebrew/bin/{name}"),
            addr: addr.parse().unwrap(),
        }
    }

    fn in_dir(pid: u32, dir: &str) -> (u32, ProcessInfo) {
        let info = ProcessInfo {
            uid: Some(ME),
            started_at: Some(1),
            cwd: Some(PathBuf::from(dir)),
        };
        (pid, info)
    }

    fn owned_by(uid: u32, pids: &[u32]) -> BTreeMap<u32, ProcessInfo> {
        pids.iter()
            .map(|&pid| {
                (
                    pid,
                    ProcessInfo {
                        uid: Some(uid),
                        started_at: Some(1),
                        cwd: Some(PathBuf::from("/src/shop")),
                    },
                )
            })
            .collect()
    }

    #[test]
    fn dual_stack_listeners_are_one_server() {
        let sockets = [socket(1, "node", "0.0.0.0:5173"), socket(1, "node", "[::]:5173")];
        let (candidates, excluded) = sort(&sockets, &owned_by(ME, &[1]), DAEMON, ME);
        assert!(excluded.is_empty());
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].addrs.len(), 2);
        assert_eq!(candidates[0].connect_addr(), "127.0.0.1:5173".parse().unwrap());
    }

    /// `node --inspect` answers HTTP on 9229 beside the dev server's own
    /// port, so without this the same process would get two URLs.
    #[test]
    fn a_dev_server_started_with_a_debugger_gets_one_url_for_the_application() {
        let sockets = [
            socket(1, "node", "127.0.0.1:5173"),
            socket(1, "node", "127.0.0.1:9229"),
        ];
        let (candidates, excluded) = sort(&sockets, &owned_by(ME, &[1]), DAEMON, ME);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].id.port, 5173);
        assert!(matches!(
            excluded.as_slice(),
            [(c, Exclusion::Debugger { .. })] if c.id.port == 9229
        ));
    }

    #[test]
    fn ipv6_only_listeners_are_reached_over_ipv6_loopback() {
        let sockets = [socket(1, "node", "[::1]:3000")];
        let (candidates, _) = sort(&sockets, &owned_by(ME, &[1]), DAEMON, ME);
        assert_eq!(candidates[0].connect_addr(), "[::1]:3000".parse().unwrap());
    }

    #[test]
    fn excludes_the_daemon_other_users_docker_and_known_services() {
        let sockets = [
            socket(DAEMON, "jiyu", "127.0.0.1:443"),
            socket(2, "node", "127.0.0.1:3001"),
            socket(3, "com.docker.backend", "0.0.0.0:8080"),
            socket(4, "redis-server", "127.0.0.1:6380"),
            socket(5, "node", "127.0.0.1:5432"),
            socket(6, "node", "127.0.0.1:5173"),
        ];
        let mut processes = owned_by(ME, &[DAEMON, 3, 4, 5, 6]);
        processes.extend(owned_by(0, &[2]));

        let (candidates, excluded) = sort(&sockets, &processes, DAEMON, ME);
        assert_eq!(candidates.iter().map(|c| c.id.pid).collect::<Vec<_>>(), [6]);
        let reasons: Vec<_> = excluded.into_iter().map(|(c, r)| (c.id.pid, r)).collect();
        assert_eq!(
            reasons,
            [
                (2, Exclusion::OtherUser),
                (3, Exclusion::Docker),
                (
                    4,
                    Exclusion::KnownService {
                        name: "redis-server".into()
                    }
                ),
                (
                    5,
                    Exclusion::KnownService {
                        name: "postgres".into()
                    }
                ),
                (DAEMON, Exclusion::OwnProcess),
            ]
        );
    }

    /// `beam.smp` is the name of a runtime, not of a service, so what
    /// started the process decides (ADR 0023) — as it does for `node` and
    /// `ruby`. Phoenix listening on 4000 never reached that question while
    /// the name was excluded here (#146).
    #[test]
    fn a_beam_process_is_left_to_what_started_it() {
        let sockets = [socket(1, "beam.smp", "127.0.0.1:4000")];
        let (candidates, excluded) = sort(&sockets, &owned_by(ME, &[1]), DAEMON, ME);
        assert_eq!(candidates.iter().map(|c| c.id.port).collect::<Vec<_>>(), [4000]);
        assert!(excluded.is_empty());
    }

    /// What keeps the broker out once `beam.smp` means only "a BEAM
    /// process": its own ports. The management plugin on 15672 is the one
    /// that would otherwise pass a probe, because it does answer HTTP.
    #[test]
    fn rabbitmqs_own_ports_are_excluded_whatever_the_process_is_called() {
        let sockets = [
            socket(1, "beam.smp", "127.0.0.1:5672"),
            socket(2, "beam.smp", "127.0.0.1:15672"),
            socket(3, "beam.smp", "127.0.0.1:25672"),
            socket(4, "beam.smp", "127.0.0.1:4369"),
        ];
        let (candidates, excluded) = sort(&sockets, &owned_by(ME, &[1, 2, 3, 4]), DAEMON, ME);
        assert!(candidates.is_empty());
        let names: Vec<_> = excluded
            .into_iter()
            .map(|(_, reason)| match reason {
                Exclusion::KnownService { name } => name,
                other => panic!("{other}"),
            })
            .collect();
        assert_eq!(
            names,
            ["rabbitmq", "rabbitmq management", "rabbitmq distribution", "epmd",]
        );
    }

    /// The list decides before the registered command and the `jiyu run`
    /// mark are read, and only `jiyu register` gets past it (#151), so a
    /// name that means a runtime rather than a service rules out every dev
    /// server written for that runtime. `beam.smp` did, and the whole of
    /// Elixir and Erlang went with it (#146).
    #[test]
    fn a_runtimes_name_is_never_a_known_service() {
        for runtime in [
            "beam.smp", "erl", "node", "deno", "bun", "ruby", "python", "python3", "php", "java", "perl",
            "dotnet",
        ] {
            assert!(
                !KNOWN_SERVICES.contains(&runtime),
                "{runtime} is what a runtime is called, so the name says nothing about what it \
                 is running; keep the service out by its own port instead"
            );
        }
    }

    /// The dead end is signposted: `jiyu run` is what the user reaches for
    /// first and it changes nothing here, so the reason says so and names
    /// the one way out (ADR 0024). Without that, #146 read as jiyu ignoring
    /// an explicit start for no stated reason.
    #[test]
    fn a_known_service_says_that_only_a_tie_gets_past_it() {
        let reason = Exclusion::KnownService {
            name: "redis-server".into(),
        };
        assert_eq!(
            reason.to_string(),
            "known non-HTTP service (redis-server); an explicit start does not overrule this \
             → tie the port with `jiyu register`"
        );
    }

    /// Apps and processes running from `/` are no longer excluded here:
    /// whether a registered command started them decides (ADR 0023), and
    /// that is read later, for the candidates that get this far.
    #[test]
    fn where_a_process_runs_from_no_longer_excludes_it() {
        let mut control_center = socket(737, "ControlCenter", "0.0.0.0:7000");
        control_center.executable =
            "/System/Library/CoreServices/ControlCenter.app/Contents/MacOS/ControlCenter".into();
        let dev = socket(2000, "node", "127.0.0.1:5173");
        let processes = BTreeMap::from([in_dir(737, "/"), in_dir(2000, "/Users/a/src/shop")]);

        let (candidates, excluded) = sort(&[control_center, dev], &processes, DAEMON, ME);

        assert_eq!(
            candidates.iter().map(|c| c.id.pid).collect::<Vec<_>>(),
            [737, 2000]
        );
        assert!(excluded.is_empty());
    }

    #[test]
    fn an_unregistered_process_says_what_it_ran() {
        let reason = Exclusion::NotRegistered {
            commands: vec!["node server.js".into(), "zsh".into()],
        };
        assert_eq!(
            reason.to_string(),
            "not started by a registered command (ran: node server.js, under: zsh)"
        );
    }

    /// A process whose command line is gone is never described by whatever
    /// bytes lie where it used to be: the environment used to be read as
    /// though it were the command line, and `jiyu ls --all` printed it
    /// (#127).
    #[test]
    fn a_renamed_process_says_it_cannot_say_what_it_ran() {
        let reason = Exclusion::Renamed {
            title: "puma 8.0.2 (tcp://127.0.0.1:3003) [rails]".into(),
        };
        assert_eq!(
            reason.to_string(),
            "does not say what it ran; it renamed itself \"puma 8.0.2 (tcp://127.0.0.1:3003) [rails]\" \
             → start it with `jiyu run`, or tie the port with `jiyu register`"
        );
    }

    #[test]
    fn exited_processes_are_dropped() {
        let sockets = [socket(7, "node", "127.0.0.1:3000")];
        let (candidates, excluded) = sort(&sockets, &BTreeMap::new(), DAEMON, ME);
        assert!(candidates.is_empty() && excluded.is_empty());
    }
}
