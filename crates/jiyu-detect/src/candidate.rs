use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;

pub use jiyu_core::judge::Exclusion;
use jiyu_core::judge::{Facts, Judgement, judge};
pub use jiyu_core::server::ServerId;
use jiyu_platform::listen::{ListeningSocket, ProcessInfo};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub id: ServerId,
    pub process_name: String,
    pub executable: String,
    pub addrs: BTreeSet<IpAddr>,
    pub cwd: Option<PathBuf>,
    pub started_at: Option<u64>,
}

impl Candidate {
    pub fn connect_addr(&self) -> SocketAddr {
        jiyu_core::proxy::connect_address(self.id.port, self.addrs.iter().copied())
            .expect("a candidate has at least one address")
    }
}

pub fn sort(
    sockets: &[ListeningSocket],
    processes: &BTreeMap<u32, ProcessInfo>,
    own_pid: u32,
    own_uid: u32,
    held: &BTreeMap<u16, String>,
) -> (Vec<Candidate>, Vec<(Candidate, Exclusion)>) {
    let mut grouped: BTreeMap<ServerId, Candidate> = BTreeMap::new();
    for socket in sockets {
        let id = ServerId {
            pid: socket.pid,
            port: socket.addr.port(),
        };
        if id.pid == own_pid && held.contains_key(&id.port) {
            continue;
        }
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
        let reserved = held.get(&id.port).map(String::as_str);
        match exclusion(&candidate, uid, own_pid, own_uid, reserved) {
            Some(reason) => excluded.push((candidate, reason)),
            None => candidates.push(candidate),
        }
    }
    (candidates, excluded)
}

fn exclusion(
    candidate: &Candidate,
    uid: Option<u32>,
    own_pid: u32,
    own_uid: u32,
    reserved: Option<&str>,
) -> Option<Exclusion> {
    let facts = Facts {
        own_process: candidate.id.pid == own_pid,
        own_user: uid == Some(own_uid),
        cwd: candidate.cwd.as_deref(),
        process_name: &candidate.process_name,
        port: candidate.id.port,
        reserved,
        tied: false,
        ignored: None,
        started: None,
    };
    match judge(&facts) {
        Judgement::Excluded(reason) => Some(reason),
        Judgement::DevServer | Judgement::AskWhatStartedIt => None,
    }
}

#[cfg(test)]
mod tests {
    use jiyu_core::judge::KNOWN_SERVICES;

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

    fn nothing_held() -> BTreeMap<u16, String> {
        BTreeMap::new()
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
    fn a_listener_on_a_held_port_is_excluded_before_anything_connects_to_it() {
        let sockets = [socket(1, "node", "0.0.0.0:3000")];
        let held = BTreeMap::from([(3000, "shop".to_owned())]);
        let (candidates, excluded) = sort(&sockets, &owned_by(ME, &[1]), DAEMON, ME, &held);
        assert!(candidates.is_empty());
        assert!(matches!(
            excluded.as_slice(),
            [(_, Exclusion::OnReservedPort { project })] if project == "shop"
        ));
    }

    #[test]
    fn the_daemons_own_listener_on_a_held_port_is_not_a_server_beside_it() {
        let sockets = [
            socket(DAEMON, "jiyu", "127.0.0.1:3000"),
            socket(DAEMON, "jiyu", "[::1]:3000"),
            socket(DAEMON, "jiyu", "127.0.0.1:443"),
        ];
        let held = BTreeMap::from([(3000, "shop".to_owned())]);
        let (candidates, excluded) = sort(&sockets, &owned_by(ME, &[DAEMON]), DAEMON, ME, &held);
        assert!(candidates.is_empty());
        let ports: Vec<_> = excluded.iter().map(|(c, _)| c.id.port).collect();
        assert_eq!(
            ports,
            [443],
            "the reservation is not listed; the daemon's other ports still are"
        );
    }

    #[test]
    fn dual_stack_listeners_are_one_server() {
        let sockets = [socket(1, "node", "0.0.0.0:5173"), socket(1, "node", "[::]:5173")];
        let (candidates, excluded) = sort(&sockets, &owned_by(ME, &[1]), DAEMON, ME, &nothing_held());
        assert!(excluded.is_empty());
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].addrs.len(), 2);
        assert_eq!(candidates[0].connect_addr(), "127.0.0.1:5173".parse().unwrap());
    }

    #[test]
    fn a_dev_server_started_with_a_debugger_gets_one_url_for_the_application() {
        let sockets = [
            socket(1, "node", "127.0.0.1:5173"),
            socket(1, "node", "127.0.0.1:9229"),
        ];
        let (candidates, excluded) = sort(&sockets, &owned_by(ME, &[1]), DAEMON, ME, &nothing_held());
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
        let (candidates, _) = sort(&sockets, &owned_by(ME, &[1]), DAEMON, ME, &nothing_held());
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

        let (candidates, excluded) = sort(&sockets, &processes, DAEMON, ME, &nothing_held());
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

    #[test]
    fn a_beam_process_is_left_to_what_started_it() {
        let sockets = [socket(1, "beam.smp", "127.0.0.1:4000")];
        let (candidates, excluded) = sort(&sockets, &owned_by(ME, &[1]), DAEMON, ME, &nothing_held());
        assert_eq!(candidates.iter().map(|c| c.id.port).collect::<Vec<_>>(), [4000]);
        assert!(excluded.is_empty());
    }

    #[test]
    fn rabbitmqs_own_ports_are_excluded_whatever_the_process_is_called() {
        let sockets = [
            socket(1, "beam.smp", "127.0.0.1:5672"),
            socket(2, "beam.smp", "127.0.0.1:15672"),
            socket(3, "beam.smp", "127.0.0.1:25672"),
            socket(4, "beam.smp", "127.0.0.1:4369"),
        ];
        let (candidates, excluded) = sort(
            &sockets,
            &owned_by(ME, &[1, 2, 3, 4]),
            DAEMON,
            ME,
            &nothing_held(),
        );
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

    #[test]
    fn a_docker_port_says_that_a_tie_opts_it_in() {
        assert_eq!(
            Exclusion::Docker.to_string(),
            "published by Docker, which names no project → tie the port with `jiyu register`"
        );
    }

    #[test]
    fn where_a_process_runs_from_no_longer_excludes_it() {
        let mut control_center = socket(737, "ControlCenter", "0.0.0.0:7000");
        control_center.executable =
            "/System/Library/CoreServices/ControlCenter.app/Contents/MacOS/ControlCenter".into();
        let dev = socket(2000, "node", "127.0.0.1:5173");
        let processes = BTreeMap::from([in_dir(737, "/"), in_dir(2000, "/Users/a/src/shop")]);

        let (candidates, excluded) = sort(&[control_center, dev], &processes, DAEMON, ME, &nothing_held());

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
            "not started by a dev command (ran: node server.js, under: zsh) → start it with \
             `jiyu run -- <command>`, add the command to `dev_commands`, or tie the port with \
             `jiyu register <port>`"
        );
    }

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
    fn a_process_whose_owner_or_directory_cannot_be_read_is_excluded() {
        let sockets = [
            socket(1, "node", "127.0.0.1:3000"),
            socket(2, "node", "127.0.0.1:3001"),
        ];
        let processes = BTreeMap::from([
            (
                1,
                ProcessInfo {
                    uid: None,
                    started_at: Some(1),
                    cwd: Some(PathBuf::from("/src/shop")),
                },
            ),
            (
                2,
                ProcessInfo {
                    uid: Some(ME),
                    started_at: Some(1),
                    cwd: None,
                },
            ),
        ]);
        let (candidates, excluded) = sort(&sockets, &processes, DAEMON, ME, &nothing_held());
        assert!(candidates.is_empty());
        let reasons: Vec<_> = excluded.into_iter().map(|(c, r)| (c.id.pid, r)).collect();
        assert_eq!(
            reasons,
            [(1, Exclusion::OtherUser), (2, Exclusion::UnknownDirectory)]
        );
    }

    #[test]
    fn a_candidate_carries_what_its_socket_and_process_say_about_it() {
        let sockets = [socket(1, "node", "127.0.0.1:5173")];
        let processes = BTreeMap::from([(
            1,
            ProcessInfo {
                uid: Some(ME),
                started_at: Some(1_700_000_000_123_456),
                cwd: Some(PathBuf::from("/Users/a/src/shop")),
            },
        )]);
        let (candidates, _) = sort(&sockets, &processes, DAEMON, ME, &nothing_held());
        assert_eq!(
            candidates,
            [Candidate {
                id: ServerId { pid: 1, port: 5173 },
                process_name: "node".into(),
                executable: "/opt/homebrew/bin/node".into(),
                addrs: BTreeSet::from(["127.0.0.1".parse().unwrap()]),
                cwd: Some(PathBuf::from("/Users/a/src/shop")),
                started_at: Some(1_700_000_000_123_456),
            }]
        );
    }

    #[test]
    fn two_processes_on_one_port_are_two_candidates() {
        let sockets = [
            socket(1, "node", "127.0.0.1:3000"),
            socket(2, "node", "127.0.0.1:3000"),
        ];
        let (candidates, excluded) = sort(&sockets, &owned_by(ME, &[1, 2]), DAEMON, ME, &nothing_held());
        assert!(excluded.is_empty());
        let ids: Vec<_> = candidates.iter().map(|c| (c.id.pid, c.id.port)).collect();
        assert_eq!(ids, [(1, 3000), (2, 3000)]);
    }

    #[test]
    fn exited_processes_are_dropped() {
        let sockets = [socket(7, "node", "127.0.0.1:3000")];
        let (candidates, excluded) = sort(&sockets, &BTreeMap::new(), DAEMON, ME, &nothing_held());
        assert!(candidates.is_empty() && excluded.is_empty());
    }
}
