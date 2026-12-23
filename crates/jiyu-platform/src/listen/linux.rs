use std::net::SocketAddr;

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use super::{Lineage, ListError, ListeningSocket, MAX_ANCESTORS, Processes, RUN_MARKER, covers};

pub(super) fn listening_tcp() -> Result<Vec<ListeningSocket>, ListError> {
    let all = listeners::get_all().map_err(|err| ListError(err.to_string()))?;
    Ok(all
        .into_iter()
        .filter(|l| l.protocol == listeners::Protocol::TCP && l.state == listeners::SocketState::Listen)
        .map(|l| ListeningSocket {
            pid: l.process.pid,
            process_name: l.process.name,
            executable: l.process.path,
            addr: l.socket,
        })
        .collect())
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

pub(super) fn started_at(pid: u32) -> Option<u64> {
    let ticks = start_ticks(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)?;
    let boot = boot_seconds(&std::fs::read_to_string("/proc/stat").ok()?)?;
    micros(boot, ticks, clock_ticks_per_second()?)
}

fn start_ticks(stat: &str) -> Option<u64> {
    let (_, after_name) = stat.rsplit_once(')')?;
    after_name.split_whitespace().nth(19)?.parse().ok()
}

fn boot_seconds(stat: &str) -> Option<u64> {
    stat.lines()
        .find_map(|line| line.strip_prefix("btime "))?
        .trim()
        .parse()
        .ok()
}

fn micros(boot: u64, ticks: u64, per_second: u64) -> Option<u64> {
    let after_boot = u64::try_from(u128::from(ticks) * 1_000_000 / u128::from(per_second)).ok()?;
    boot.checked_mul(1_000_000)?.checked_add(after_boot)
}

#[expect(
    clippy::undocumented_unsafe_blocks,
    reason = "sysconf takes no pointer and only reads a constant of the running system"
)]
fn clock_ticks_per_second() -> Option<u64> {
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    u64::try_from(ticks).ok().filter(|ticks| *ticks > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_start_is_read_after_the_last_parenthesis_of_the_name() {
        let plain = "4210 (node) S 4100 4210 4100 0 -1 4194560 1 0 0 0 3 1 0 0 20 0 11 0 987654 1 2 3";
        assert_eq!(start_ticks(plain), Some(987_654));
        let tricky = "4210 (a) b) c 1 2 3) S 4100 4210 4100 0 -1 4194560 1 0 0 0 3 1 0 0 20 0 11 0 42 1";
        assert_eq!(start_ticks(tricky), Some(42));
        assert_eq!(start_ticks("4210 (node) S 1 2"), None);
        assert_eq!(start_ticks("garbage"), None);
    }

    #[test]
    fn the_boot_time_is_the_btime_line() {
        let stat = "cpu  1 2 3\nintr 9\nbtime 1798022362\nprocesses 3\n";
        assert_eq!(boot_seconds(stat), Some(1_798_022_362));
        assert_eq!(boot_seconds("cpu 1\n"), None);
    }

    #[test]
    fn ticks_after_boot_become_microseconds_since_the_epoch() {
        assert_eq!(micros(1_798_022_362, 210_681, 100), Some(1_798_024_468_810_000));
        assert_eq!(micros(10, 3, 1000), Some(10_003_000));
        assert_eq!(micros(u64::MAX, 0, 100), None);
    }
}
