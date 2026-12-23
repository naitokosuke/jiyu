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
