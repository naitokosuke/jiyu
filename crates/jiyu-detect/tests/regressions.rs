//! Past fixes to how listening sockets become candidates, each held as a
//! property over generated sockets so that the bug cannot come back in a
//! shape the fix's own example did not have.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;

use jiyu_detect::candidate::sort;
use jiyu_platform::listen::{ListeningSocket, ProcessInfo};
use proptest::prelude::*;

const ME: u32 = 501;
const DAEMON: u32 = 10;
const PIDS: [u32; 3] = [DAEMON, 20, 30];
const PORTS: [u16; 4] = [443, 3000, 5173, 8080];
const HOSTS: [&str; 3] = ["127.0.0.1", "[::1]", "0.0.0.0"];

fn listening(pid: usize, host: usize, port: usize) -> ListeningSocket {
    ListeningSocket {
        pid: PIDS[pid],
        process_name: if PIDS[pid] == DAEMON { "jiyu" } else { "node" }.to_owned(),
        executable: "/usr/local/bin/node".to_owned(),
        addr: format!("{}:{}", HOSTS[host], PORTS[port])
            .parse::<SocketAddr>()
            .expect("an address"),
    }
}

proptest! {
    /// #293: the daemon's own listener on a port it holds is the
    /// reservation, not a server beside it, so it is neither a candidate
    /// nor an exclusion; every other listener is still one or the other.
    #[test]
    fn the_daemons_listener_on_a_held_port_is_never_listed(
        sockets in proptest::collection::vec((0..PIDS.len(), 0..HOSTS.len(), 0..PORTS.len()), 0..12),
        held in proptest::collection::btree_set(0..PORTS.len(), 0..=PORTS.len()),
    ) {
        let sockets: Vec<_> = sockets.into_iter().map(|(p, h, port)| listening(p, h, port)).collect();
        let held: BTreeMap<u16, String> = held.into_iter().map(|p| (PORTS[p], "shop".to_owned())).collect();
        let processes: BTreeMap<u32, ProcessInfo> = PIDS
            .iter()
            .map(|&pid| (pid, ProcessInfo { uid: Some(ME), cwd: Some("/src/shop".into()), started_at: Some(1) }))
            .collect();

        let (candidates, excluded) = sort(&sockets, &processes, DAEMON, ME, &held);
        let listed: Vec<_> = candidates.iter().chain(excluded.iter().map(|(c, _)| c)).map(|c| c.id).collect();
        for id in &listed {
            prop_assert!(
                !(id.pid == DAEMON && held.contains_key(&id.port)),
                "the reservation on {} is listed", id.port
            );
        }
        let expected: BTreeSet<_> = sockets
            .iter()
            .filter(|s| !(s.pid == DAEMON && held.contains_key(&s.addr.port())))
            .map(|s| (s.pid, s.addr.port()))
            .collect();
        let got: BTreeSet<_> = listed.iter().map(|id| (id.pid, id.port)).collect();
        prop_assert_eq!(listed.len(), got.len(), "each listener once");
        prop_assert_eq!(got, expected);
    }
}
