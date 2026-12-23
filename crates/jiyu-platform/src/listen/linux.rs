use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use super::{Lineage, ListError, ListeningSocket, MAX_ANCESTORS, Processes, RUN_MARKER, covers};

/// `TCP_LISTEN` as the `st` column of `/proc/net/tcp` writes it.
const LISTEN: &str = "0A";

/// Every process that holds a listening socket, each with its own entry:
/// a server that forks shares one socket with its workers, and the daemon
/// tells the supervisor from them by which was there first (#130).
pub(super) fn listening_tcp() -> Result<Vec<ListeningSocket>, ListError> {
    let mut addrs: HashMap<u64, SocketAddr> = HashMap::new();
    for (table, v6) in [("/proc/net/tcp", false), ("/proc/net/tcp6", true)] {
        let text = match std::fs::read_to_string(table) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(ListError(format!("{table}: {err}"))),
        };
        addrs.extend(text.lines().skip(1).filter_map(|line| listening_entry(line, v6)));
    }
    let procs = std::fs::read_dir("/proc").map_err(|err| ListError(format!("/proc: {err}")))?;
    let mut found = Vec::new();
    for entry in procs.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let dir = entry.path();
        let mut held = held_addrs(&dir, &addrs);
        if held.is_empty() {
            continue;
        }
        held.sort_unstable();
        held.dedup();
        let process_name = std::fs::read_to_string(dir.join("comm"))
            .map_or_else(|_| String::new(), |name| name.trim_end_matches('\n').to_owned());
        let executable = std::fs::read_link(dir.join("exe"))
            .map_or_else(|_| String::new(), |path| path.to_string_lossy().into_owned());
        found.extend(held.into_iter().map(|addr| ListeningSocket {
            pid,
            process_name: process_name.clone(),
            executable: executable.clone(),
            addr,
        }));
    }
    Ok(found)
}

fn held_addrs(dir: &Path, addrs: &HashMap<u64, SocketAddr>) -> Vec<SocketAddr> {
    let Ok(fds) = std::fs::read_dir(dir.join("fd")) else {
        return Vec::new();
    };
    fds.flatten()
        .filter_map(|fd| {
            let link = std::fs::read_link(fd.path()).ok()?;
            let inode: u64 = link
                .to_str()?
                .strip_prefix("socket:[")?
                .strip_suffix(']')?
                .parse()
                .ok()?;
            addrs.get(&inode).copied()
        })
        .collect()
}

/// One row of `/proc/net/tcp` or `tcp6`, if it is a listener: its inode and
/// address. The kernel writes each 32-bit word of the address as the hex of
/// its value in host order, so the word's native bytes are the address's.
fn listening_entry(line: &str, v6: bool) -> Option<(u64, SocketAddr)> {
    let fields: Vec<&str> = line.split_whitespace().collect();
    if fields.get(3) != Some(&LISTEN) {
        return None;
    }
    let (ip, port) = fields.get(1)?.split_once(':')?;
    let port = u16::from_str_radix(port, 16).ok()?;
    let words: Vec<[u8; 4]> = (0..ip.len() / 8)
        .map(|i| {
            ip.get(i * 8..i * 8 + 8)
                .and_then(|w| u32::from_str_radix(w, 16).ok())
                .map(u32::to_ne_bytes)
        })
        .collect::<Option<_>>()?;
    let ip = match (v6, words.as_slice()) {
        (false, [a]) => IpAddr::V4(Ipv4Addr::from(*a)),
        (true, [a, b, c, d]) => IpAddr::V6(Ipv6Addr::from(
            <[u8; 16]>::try_from([*a, *b, *c, *d].concat()).ok()?,
        )),
        _ => return None,
    };
    let inode: u64 = fields.get(9)?.parse().ok()?;
    (inode != 0).then_some((inode, SocketAddr::new(ip, port)))
}

pub(super) fn owner_of_peer(peer: SocketAddr) -> Option<u32> {
    let pids: Vec<u32> = listening_tcp()
        .ok()?
        .into_iter()
        .filter(|socket| covers(socket.addr, peer))
        .map(|socket| socket.pid)
        .collect();
    let uid = crate::current_uid();
    let owners = Processes::new().inspect(&pids);
    pids.into_iter()
        .find(|pid| owners.get(pid).and_then(|info| info.uid) == Some(uid))
}

pub(super) fn lineage(system: &mut System, pid: u32) -> Lineage {
    let mut lineage = Lineage::default();
    let mut next = Some(Pid::from_u32(pid));
    for step in 0..MAX_ANCESTORS {
        let Some(current) = next.take() else { break };
        let mut kind = ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always);
        if step == 0 {
            kind = kind.with_environ(UpdateKind::Always);
        }
        system.refresh_processes_specifics(ProcessesToUpdate::Some(&[current]), true, kind);
        let Some(process) = system.process(current) else {
            break;
        };
        lineage.pids.push(current.as_u32());
        if step == 0 {
            lineage.marked = process
                .environ()
                .iter()
                .any(|entry| entry.as_encoded_bytes().starts_with(RUN_MARKER.as_bytes()));
        }
        let command: Vec<String> = process
            .cmd()
            .iter()
            .map(|word| word.to_string_lossy().into_owned())
            .collect();
        if !command.is_empty() {
            lineage.commands.push(command);
            lineage.command_pids.push(current.as_u32());
        }
        next = process.parent().filter(|parent| parent.as_u32() > 1);
    }
    lineage
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_listeners_from_the_tables_rows() {
        let v4 = "   0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 4242 1 0 100 0 0 10 0";
        assert_eq!(
            listening_entry(v4, false),
            Some((4242, "127.0.0.1:8080".parse().unwrap()))
        );
        let v6 = "   0: 00000000000000000000000001000000:1F90 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 4243 1 0 100 0 0 10 0";
        assert_eq!(
            listening_entry(v6, true),
            Some((4243, "[::1]:8080".parse().unwrap()))
        );
        let established = v4.replace(" 0A ", " 01 ");
        assert_eq!(listening_entry(&established, false), None);
        assert_eq!(
            listening_entry("  sl  local_address rem_address   st", false),
            None
        );
    }
}
