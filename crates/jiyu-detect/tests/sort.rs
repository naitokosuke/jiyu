//! Properties of `candidate::sort` over any set of listening sockets.
//!
//! The examples beside `sort` show one case each; these hold the rules the
//! detector relies on for every input: no listener is lost or listed twice,
//! a candidate always has an address to connect to (`Candidate::connect_addr`
//! expects one), and the daemon's own listener on a port it holds is never
//! reported beside the reservation (#292).

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;

use jiyu_detect::ServerId;
use jiyu_detect::candidate::sort;
use jiyu_platform::listen::{ListeningSocket, ProcessInfo};
use proptest::prelude::*;

const ME: u32 = 501;
const DAEMON: u32 = 10;
const PIDS: [u32; 4] = [DAEMON, 1, 2, 3];
const PORTS: [u16; 5] = [80, 443, 3000, 5173, 54952];
const NAMES: [&str; 3] = ["jiyu", "node", "postgres"];
const ADDRS: [IpAddr; 4] = [
    IpAddr::V4(Ipv4Addr::LOCALHOST),
    IpAddr::V4(Ipv4Addr::UNSPECIFIED),
    IpAddr::V6(Ipv6Addr::LOCALHOST),
    IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2)),
];

fn any_socket() -> impl Strategy<Value = ListeningSocket> {
    (0..PIDS.len(), 0..PORTS.len(), 0..NAMES.len(), 0..ADDRS.len()).prop_map(|(pid, port, name, addr)| {
        ListeningSocket {
            pid: PIDS[pid],
            process_name: NAMES[name].into(),
            executable: format!("/opt/homebrew/bin/{}", NAMES[name]),
            addr: SocketAddr::new(ADDRS[addr], PORTS[port]),
        }
    })
}

fn any_processes() -> impl Strategy<Value = BTreeMap<u32, ProcessInfo>> {
    proptest::collection::btree_map(
        proptest::sample::select(PIDS.to_vec()),
        (any::<bool>(), any::<bool>()).prop_map(|(mine, has_cwd)| ProcessInfo {
            uid: Some(if mine { ME } else { 0 }),
            cwd: has_cwd.then(|| PathBuf::from("/src/shop")),
            started_at: Some(1),
        }),
        0..=PIDS.len(),
    )
}

fn any_held() -> impl Strategy<Value = BTreeMap<u16, String>> {
    proptest::collection::btree_map(
        proptest::sample::select(PORTS.to_vec()),
        Just("shop".to_owned()),
        0..3,
    )
}

fn id(socket: &ListeningSocket) -> ServerId {
    ServerId {
        pid: socket.pid,
        port: socket.addr.port(),
    }
}

proptest! {
    #[test]
    fn every_listener_is_sorted_once_except_the_daemons_reservations(
        sockets in proptest::collection::vec(any_socket(), 0..12),
        processes in any_processes(),
        held in any_held(),
    ) {
        let (candidates, excluded) = sort(&sockets, &processes, DAEMON, ME, &held);
        let listed: Vec<ServerId> = candidates
            .iter()
            .chain(excluded.iter().map(|(c, _)| c))
            .map(|c| c.id)
            .collect();
        let expected: BTreeSet<ServerId> = sockets
            .iter()
            .map(id)
            .filter(|id| processes.contains_key(&id.pid))
            .filter(|id| !(id.pid == DAEMON && held.contains_key(&id.port)))
            .collect();
        prop_assert_eq!(listed.len(), expected.len(), "no server is listed twice");
        prop_assert_eq!(listed.into_iter().collect::<BTreeSet<_>>(), expected);
    }

    #[test]
    fn a_server_holds_exactly_the_addresses_it_listens_on(
        sockets in proptest::collection::vec(any_socket(), 0..12),
        processes in any_processes(),
        held in any_held(),
    ) {
        let (candidates, excluded) = sort(&sockets, &processes, DAEMON, ME, &held);
        for candidate in candidates.iter().chain(excluded.iter().map(|(c, _)| c)) {
            let addrs: BTreeSet<IpAddr> = sockets
                .iter()
                .filter(|s| id(s) == candidate.id)
                .map(|s| s.addr.ip())
                .collect();
            prop_assert_eq!(&candidate.addrs, &addrs);
            // An unspecified address answers on loopback too, which is where
            // `connect_address` sends it.
            let to = candidate.connect_addr();
            let answers = addrs.iter().any(|&ip| {
                ip == to.ip() || (ip.is_unspecified() && to.ip().is_loopback() && ip.is_ipv4() == to.is_ipv4())
            });
            prop_assert_eq!(to.port(), candidate.id.port);
            prop_assert!(answers, "connect_addr reaches the server on one of its addresses");
        }
    }

    #[test]
    fn the_daemons_own_process_is_never_a_dev_server(
        sockets in proptest::collection::vec(any_socket(), 0..12),
        processes in any_processes(),
        held in any_held(),
    ) {
        let (candidates, _) = sort(&sockets, &processes, DAEMON, ME, &held);
        prop_assert!(candidates.iter().all(|c| c.id.pid != DAEMON));
    }
}
