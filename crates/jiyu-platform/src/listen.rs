//! Listing TCP listeners and inspecting the processes behind them.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ListeningSocket {
    pub pid: u32,
    pub process_name: String,
    pub executable: String,
    pub addr: SocketAddr,
}

#[derive(Debug, thiserror::Error)]
#[error("listing listening sockets failed: {0}")]
pub struct ListError(String);

pub fn listening_tcp() -> Result<Vec<ListeningSocket>, ListError> {
    #[cfg(target_os = "macos")]
    {
        Ok(macos::listening_tcp())
    }
    #[cfg(not(target_os = "macos"))]
    {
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
}

pub fn processes_of_this_user() -> Option<Vec<u32>> {
    #[cfg(target_os = "macos")]
    {
        Some(
            macos::pids_of_this_user()
                .iter()
                .map(|pid| pid.unsigned_abs())
                .collect(),
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

pub fn activity_summary(watched: &[u32]) -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        Some(macos::activity_summary(watched))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = watched;
        None
    }
}

#[derive(Debug, Default)]
pub struct PeerOwners {
    last: std::sync::Mutex<HashMap<SocketAddr, u32>>,
}

impl PeerOwners {
    pub fn owner(&self, local: SocketAddr, peer: SocketAddr) -> Option<u32> {
        let mut last = self
            .last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let found = owner_of_peer(local, peer, last.get(&peer).copied(), Side::Server);
        match found {
            Some(pid) => last.insert(peer, pid),
            None => last.remove(&peer),
        };
        found
    }
}

#[derive(Debug, Default)]
pub struct ClientOwners {
    last: std::sync::Mutex<Option<u32>>,
}

impl ClientOwners {
    pub fn owner(&self, local: SocketAddr, peer: SocketAddr) -> Option<u32> {
        let mut last = self
            .last
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let found = owner_of_peer(local, peer, *last, Side::Client);
        if found.is_some() {
            *last = found;
        }
        found
    }

    pub fn is_this_user(&self, local: SocketAddr, peer: SocketAddr) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.owner(local, peer).is_some()
        }
        #[cfg(not(target_os = "macos"))]
        {
            procnet::connecting_uid(local, peer) == Some(crate::current_uid())
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Server,
    Client,
}

pub fn owner_of_peer(local: SocketAddr, peer: SocketAddr, hint: Option<u32>, side: Side) -> Option<u32> {
    #[cfg(target_os = "macos")]
    {
        let serves = |pid: i32| macos::serves_peer(pid, local, peer, side);
        if let Some(hinted) = hint.and_then(|pid| i32::try_from(pid).ok())
            && macos::owned_by_this_user(hinted)
            && serves(hinted)
        {
            return u32::try_from(hinted).ok();
        }
        macos::pids_of_this_user()
            .into_iter()
            .find(|pid| serves(*pid))
            .and_then(|pid| u32::try_from(pid).ok())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = hint;
        let pids = procnet::serving(local, peer, side);
        let uid = crate::current_uid();
        let owners = Processes::new().inspect(&pids);
        pids.into_iter()
            .find(|pid| owners.get(pid).and_then(|info| info.uid) == Some(uid))
    }
}

fn covers(listening: SocketAddr, peer: SocketAddr) -> bool {
    listening.port() == peer.port() && (listening.ip() == peer.ip() || listening.ip().is_unspecified())
}

#[cfg(not(target_os = "macos"))]
mod procnet;

#[cfg(target_os = "macos")]
#[allow(
    clippy::struct_field_names,
    dead_code,
    reason = "the structs are the header's, field for field, so that the ones jiyu reads sit where the kernel writes them"
)]
mod macos {
    use std::collections::hash_map::DefaultHasher;
    use std::ffi::{CStr, c_int, c_short, c_uchar, c_uint, c_ushort};
    use std::hash::{Hash as _, Hasher as _};
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

    use super::{Lineage, ListeningSocket, MAX_ANCESTORS, RUN_MARKER};

    const PROC_UID_ONLY: u32 = 4;

    const PROC_PIDFDSOCKETINFO: c_int = 3;

    const SOCKINFO_TCP: c_int = 2;

    const LISTEN: c_int = 1;

    /// `insi_vflag`: which slot of `insi_laddr` holds the address. The
    /// family does not say, because an `AF_INET6` socket bound to an
    /// IPv4-mapped address keeps it in the four-byte slot.
    const INI_IPV4: u8 = 0x1;
    const INI_IPV6: u8 = 0x2;

    const PATH_MAX: usize = 4096;

    pub(super) fn listening_tcp() -> Vec<ListeningSocket> {
        let mut found = Vec::new();
        for pid in pids_of_this_user() {
            let addrs = listening_addrs(pid);
            if addrs.is_empty() {
                continue;
            }
            let name = process_name(pid);
            let executable = process_path(pid);
            let Ok(pid_u32) = u32::try_from(pid) else {
                continue;
            };
            found.extend(addrs.into_iter().map(|addr| ListeningSocket {
                pid: pid_u32,
                process_name: name.clone(),
                executable: executable.clone(),
                addr,
            }));
        }
        found
    }

    fn listening_addrs(pid: i32) -> Vec<SocketAddr> {
        socket_fds(pid)
            .iter()
            .filter_map(|fd| listening_addr(pid, *fd))
            .collect()
    }

    fn listening_addr(pid: i32, fd: i32) -> Option<SocketAddr> {
        let tcp = tcp_socket(pid, fd)?;
        if tcp.tcpsi_state != LISTEN {
            return None;
        }
        let inet = tcp.tcpsi_ini;
        end(inet.insi_vflag, inet.insi_lport, &inet.insi_laddr)
    }

    pub(super) fn serves_peer(pid: i32, local: SocketAddr, peer: SocketAddr, side: super::Side) -> bool {
        socket_fds(pid)
            .iter()
            .filter_map(|fd| tcp_socket(pid, *fd))
            .any(|tcp| {
                let inet = tcp.tcpsi_ini;
                let Some(here) = end(inet.insi_vflag, inet.insi_lport, &inet.insi_laddr) else {
                    return false;
                };
                if tcp.tcpsi_state == LISTEN {
                    return side == super::Side::Server && super::covers(here, peer);
                }
                here == peer && end(inet.insi_vflag, inet.insi_fport, &inet.insi_faddr) == Some(local)
            })
    }

    pub(super) fn owned_by_this_user(pid: i32) -> bool {
        bsd_info(pid).is_some_and(|info| info.pbi_uid == crate::current_uid())
    }

    fn end(vflag: u8, raw_port: c_int, addr: &InAddr46) -> Option<SocketAddr> {
        let port = u16::from_be(u16::try_from(raw_port & 0xffff).ok()?);
        let ip = local_addr(vflag, addr)?;
        Some(SocketAddr::new(ip, port))
    }

    fn tcp_socket(pid: i32, fd: i32) -> Option<TcpSockinfo> {
        // SAFETY: socket_fdinfo is plain data, so zeroes are a valid value.
        let mut info = unsafe { std::mem::zeroed::<SocketFdInfo>() };
        let size = c_int::try_from(size_of::<SocketFdInfo>()).ok()?;
        // SAFETY: the buffer is one whole `socket_fdinfo`, as the call is told.
        let read = unsafe {
            libc::proc_pidfdinfo(
                pid,
                fd,
                PROC_PIDFDSOCKETINFO,
                std::ptr::from_mut(&mut info).cast(),
                size,
            )
        };
        if read < size || info.psi.soi_kind != SOCKINFO_TCP {
            return None;
        }
        // SAFETY: `soi_kind` says the TCP arm of the union is the live one.
        Some(unsafe { info.psi.soi_proto.pri_tcp })
    }

    fn local_addr(vflag: u8, addr: &InAddr46) -> Option<IpAddr> {
        if vflag & INI_IPV6 != 0 {
            // SAFETY: the flag says the sixteen-byte slot is the live one.
            let raw = unsafe { addr.ina_6.addr8 };
            return Some(IpAddr::V6(Ipv6Addr::from(raw)));
        }
        if vflag & INI_IPV4 != 0 {
            // SAFETY: the flag says the four-byte slot is the live one.
            let raw = unsafe { addr.ina_46.i46a_addr4.s_addr };
            return Some(IpAddr::V4(Ipv4Addr::from(u32::from_be(raw))));
        }
        None
    }

    fn process_name(pid: i32) -> String {
        let mut buf = [0i8; 64];
        // SAFETY: the call writes at most `buf.len()` bytes, ending in NUL.
        let written = unsafe {
            libc::proc_name(
                pid,
                buf.as_mut_ptr().cast(),
                u32::try_from(buf.len()).unwrap_or(0),
            )
        };
        if written <= 0 {
            return String::new();
        }
        // SAFETY: the call NUL-terminates what it writes.
        unsafe { CStr::from_ptr(buf.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    }

    fn process_path(pid: i32) -> String {
        let mut buf = vec![0u8; PATH_MAX];
        // SAFETY: the call writes at most `buf.len()` bytes, ending in NUL.
        let written = unsafe {
            libc::proc_pidpath(
                pid,
                buf.as_mut_ptr().cast(),
                u32::try_from(buf.len()).unwrap_or(0),
            )
        };
        let Ok(written) = usize::try_from(written) else {
            return String::new();
        };
        buf.truncate(written);
        String::from_utf8_lossy(&buf).into_owned()
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SocketFdInfo {
        pfi: ProcFileInfo,
        psi: SocketInfo,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct ProcFileInfo {
        fi_openflags: u32,
        fi_status: u32,
        fi_offset: i64,
        fi_type: i32,
        fi_guardflags: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SocketInfo {
        soi_stat: VinfoStat,
        soi_so: u64,
        soi_pcb: u64,
        soi_type: c_int,
        soi_protocol: c_int,
        soi_family: c_int,
        soi_options: c_short,
        soi_linger: c_short,
        soi_state: c_short,
        soi_qlen: c_short,
        soi_incqlen: c_short,
        soi_qlimit: c_short,
        soi_timeo: c_short,
        soi_error: c_ushort,
        soi_oobmark: u32,
        soi_rcv: SockbufInfo,
        soi_snd: SockbufInfo,
        soi_kind: c_int,
        rfu_1: u32,
        soi_proto: SocketInfoProto,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct VinfoStat {
        vst_dev: u32,
        vst_mode: u16,
        vst_nlink: u16,
        vst_ino: u64,
        vst_uid: c_uint,
        vst_gid: c_uint,
        vst_atime: i64,
        vst_atimensec: i64,
        vst_mtime: i64,
        vst_mtimensec: i64,
        vst_ctime: i64,
        vst_ctimensec: i64,
        vst_birthtime: i64,
        vst_birthtimensec: i64,
        vst_size: i64,
        vst_blocks: i64,
        vst_blksize: i32,
        vst_flags: u32,
        vst_gen: u32,
        vst_rdev: u32,
        vst_qspare: [i64; 2],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SockbufInfo {
        sbi_cc: u32,
        sbi_hiwat: u32,
        sbi_mbcnt: u32,
        sbi_mbmax: u32,
        sbi_lowat: u32,
        sbi_flags: c_short,
        sbi_timeo: c_short,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    union SocketInfoProto {
        pri_tcp: TcpSockinfo,
        _align: [u64; 66],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct TcpSockinfo {
        tcpsi_ini: InSockinfo,
        tcpsi_state: c_int,
        tcpsi_timer: [c_int; 4],
        tcpsi_mss: c_int,
        tcpsi_flags: u32,
        rfu_1: u32,
        tcpsi_tp: u64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct InSockinfo {
        insi_fport: c_int,
        insi_lport: c_int,
        insi_gencnt: u64,
        insi_flags: u32,
        insi_flow: u32,
        insi_vflag: u8,
        insi_ip_ttl: u8,
        rfu_1: u32,
        insi_faddr: InAddr46,
        insi_laddr: InAddr46,
        insi_v4: InSockinfoV4,
        insi_v6: InSockinfoV6,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    union InAddr46 {
        ina_46: In4in6Addr,
        ina_6: In6Addr,
        _align: [u32; 4],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct In4in6Addr {
        i46a_pad32: [c_uint; 3],
        i46a_addr4: InAddr,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct InAddr {
        s_addr: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct In6Addr {
        addr8: [u8; 16],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct InSockinfoV4 {
        in4_tos: c_uchar,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct InSockinfoV6 {
        in6_hlim: u8,
        in6_cksum: c_int,
        in6_ifindex: c_ushort,
        in6_hops: c_short,
    }

    pub(super) fn activity_summary(watched: &[u32]) -> u64 {
        let mut hasher = DefaultHasher::new();
        for pid in watched {
            let Ok(pid) = i32::try_from(*pid) else { continue };
            let addrs = listening_addrs(pid);
            if addrs.is_empty() {
                continue;
            }
            pid.hash(&mut hasher);
            addrs.hash(&mut hasher);
        }
        hasher.finish()
    }

    pub(super) fn pids_of_this_user() -> Vec<i32> {
        let uid = crate::current_uid();
        let mut pids = vec![0i32; 4096];
        loop {
            let Ok(capacity) = i32::try_from(pids.len() * size_of::<i32>()) else {
                return Vec::new();
            };
            // SAFETY: the call fills at most `capacity` bytes of the buffer.
            let bytes =
                unsafe { libc::proc_listpids(PROC_UID_ONLY, uid, pids.as_mut_ptr().cast(), capacity) };
            let Ok(bytes) = usize::try_from(bytes) else {
                return Vec::new();
            };
            let count = bytes / size_of::<i32>();
            // A full buffer may mean there were more processes than it holds.
            if count == pids.len() && pids.len() < 65_536 {
                pids = vec![0i32; pids.len() * 2];
                continue;
            }
            pids.truncate(count);
            pids.retain(|pid| *pid > 0);
            pids.sort_unstable();
            return pids;
        }
    }

    fn socket_fds(pid: i32) -> Vec<i32> {
        // SAFETY: asking with no buffer returns the size one would need.
        let size = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, std::ptr::null_mut(), 0) };
        let Ok(size) = usize::try_from(size) else {
            return Vec::new();
        };
        let capacity = size / size_of::<libc::proc_fdinfo>();
        let Ok(bytes) = i32::try_from(capacity * size_of::<libc::proc_fdinfo>()) else {
            return Vec::new();
        };
        // SAFETY: proc_fdinfo is plain data, so zeroes are a valid value.
        let mut fds = vec![unsafe { std::mem::zeroed::<libc::proc_fdinfo>() }; capacity];
        // SAFETY: the buffer holds `capacity` entries, as the call asked for.
        let read =
            unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, fds.as_mut_ptr().cast(), bytes) };
        let read = usize::try_from(read).unwrap_or(0) / size_of::<libc::proc_fdinfo>();
        fds.truncate(read.min(capacity));
        fds.iter()
            .filter(|fd| fd.proc_fdtype == libc::PROX_FDTYPE_SOCKET as u32)
            .map(|fd| fd.proc_fd)
            .collect()
    }

    pub(super) fn bsd_info(pid: i32) -> Option<libc::proc_bsdinfo> {
        // SAFETY: proc_bsdinfo is plain data, so zeroes are a valid value.
        let mut info = unsafe { std::mem::zeroed::<libc::proc_bsdinfo>() };
        let size = c_int::try_from(size_of::<libc::proc_bsdinfo>()).ok()?;
        // SAFETY: the buffer is one whole `proc_bsdinfo`, as the call is told.
        let read = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                std::ptr::from_mut(&mut info).cast(),
                size,
            )
        };
        (read >= size).then_some(info)
    }

    pub(super) fn started_at(info: &libc::proc_bsdinfo) -> u64 {
        info.pbi_start_tvsec
            .saturating_mul(1_000_000)
            .saturating_add(info.pbi_start_tvusec)
    }

    pub(super) fn lineage(pid: u32) -> Lineage {
        let mut lineage = Lineage::default();
        let mut next = i32::try_from(pid).ok();
        for step in 0..MAX_ANCESTORS {
            let Some(current) = next.take() else { break };
            let Some(info) = bsd_info(current) else { break };
            let Ok(current_u32) = u32::try_from(current) else {
                break;
            };
            lineage.pids.push(current_u32);
            record(&mut lineage, step, current_u32, arguments(current));
            next = (info.pbi_ppid > 1).then(|| i32::try_from(info.pbi_ppid).unwrap_or(0));
        }
        lineage
    }

    fn record(lineage: &mut Lineage, step: usize, pid: u32, arguments: Arguments) {
        match arguments {
            Arguments::Read { argv, marked } => {
                if step == 0 {
                    lineage.marked = marked;
                }
                if !argv.is_empty() {
                    lineage.commands.push(argv);
                    lineage.command_pids.push(pid);
                }
            }
            // An ancestor's title is matched as its command line: npm
            // writes `npm run dev` there, and Puma's title matches nothing.
            Arguments::Renamed { title } if step > 0 => {
                let words: Vec<String> = title.split_whitespace().map(str::to_owned).collect();
                if !words.is_empty() {
                    lineage.commands.push(words);
                    lineage.command_pids.push(pid);
                }
            }
            Arguments::Renamed { title } => lineage.renamed = Some(title),
            Arguments::Unknown => {}
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    enum Arguments {
        Read { argv: Vec<String>, marked: bool },
        Renamed { title: String },
        Unknown,
    }

    fn arguments(pid: i32) -> Arguments {
        let Some(buf) = proc_args(pid) else {
            return Arguments::Unknown;
        };
        parse_proc_args(&buf)
    }

    /// This is not a copy the kernel took at `exec`: it reads the region at
    /// the top of the process's own stack, which is why a process that
    /// writes over it leaves nothing for anyone to read (#127).
    fn proc_args(pid: i32) -> Option<Vec<u8>> {
        let mut max: c_int = 0;
        let mut size = size_of::<c_int>();
        let mut mib = [libc::CTL_KERN, libc::KERN_ARGMAX];
        // SAFETY: the call writes one `c_int`, as `size` says.
        let read = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                2,
                std::ptr::from_mut(&mut max).cast(),
                &raw mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        let capacity = usize::try_from(max).ok()?;
        if read != 0 || capacity == 0 {
            return None;
        }
        let mut buf = vec![0u8; capacity];
        let mut size = capacity;
        let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
        // SAFETY: the buffer holds `size` bytes, as the call is told.
        let read = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                3,
                buf.as_mut_ptr().cast(),
                &raw mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if read != 0 {
            return None;
        }
        buf.truncate(size.min(capacity));
        Some(buf)
    }

    /// Only the kernel's count of arguments is read, and never a byte past
    /// it. Reading on past it is how the environment came to be printed as
    /// though it were the command line (#127).
    ///
    /// A process that writes a title over the region keeps the count and
    /// the first string, and leaves NULs where the rest of the command
    /// line was, so an argument that reads as empty, or a count that is
    /// never met, is the tell. A process that really ran with one argument
    /// and renamed itself cannot be told from one that did not, and jiyu
    /// takes it at its word.
    ///
    /// The environment is not part of that judgement, because a missing
    /// environment means nothing: macOS keeps the environment of a binary
    /// Apple signed out of this answer, so `/bin/zsh` has none here while
    /// a Ruby from Nix has its own. That also means the marker `jiyu run`
    /// sets is invisible for such a binary, which is the other reason
    /// `jiyu run` leaves a mark that does not live in the process.
    fn parse_proc_args(buf: &[u8]) -> Arguments {
        let Some((count, rest)) = buf.split_at_checked(size_of::<c_int>()) else {
            return Arguments::Unknown;
        };
        let argc = c_int::from_ne_bytes(count.try_into().unwrap_or([0; 4]));
        let Ok(argc) = usize::try_from(argc) else {
            return Arguments::Unknown;
        };
        let mut strings = rest.split(|byte| *byte == 0);
        // The path the process was executed from, then the padding that
        // aligns what follows. This is the only run of NULs jiyu skips:
        // the arguments and the environment sit one after another.
        if strings.next().is_none() {
            return Arguments::Unknown;
        }
        let mut strings = strings.skip_while(|word| word.is_empty());
        // Not reserved by `argc`: the count is read out of the answer, and
        // the loop below is bounded by the answer's own length anyway.
        let mut argv = Vec::new();
        for _ in 0..argc {
            let Some(word) = strings.next() else {
                break;
            };
            if word.is_empty() && !argv.is_empty() {
                return renamed(&argv);
            }
            argv.push(String::from_utf8_lossy(word).into_owned());
        }
        if argv.len() < argc || argv.is_empty() {
            return renamed(&argv);
        }
        // The environment ends at the empty string standing for the NULL
        // that terminates it; what follows is dyld's own, not the user's.
        let marked = strings
            .take_while(|entry| !entry.is_empty())
            .any(|entry| entry.split(|byte| *byte == b'=').next() == Some(RUN_MARKER.as_bytes()));
        Arguments::Read { argv, marked }
    }

    fn renamed(argv: &[String]) -> Arguments {
        match argv.first() {
            Some(title) => Arguments::Renamed {
                title: title.trim_end().to_owned(),
            },
            None => Arguments::Unknown,
        }
    }

    #[cfg(test)]
    mod properties {
        use proptest::prelude::*;

        use super::*;

        fn word() -> impl Strategy<Value = String> {
            "[ -~]{1,12}"
        }

        fn answer(argc: usize, exec_path: &str, padding: usize, strings: &[String]) -> Vec<u8> {
            let mut buf = c_int::try_from(argc).unwrap().to_ne_bytes().to_vec();
            buf.extend_from_slice(exec_path.as_bytes());
            buf.resize(buf.len() + 1 + padding, 0);
            for word in strings {
                buf.extend_from_slice(word.as_bytes());
                buf.push(0);
            }
            buf
        }

        proptest! {
            #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

            #[test]
            fn a_command_line_and_its_marker_are_read_as_the_kernel_wrote_them(
                exec_path in "[a-z/]{0,16}",
                padding in 0usize..8,
                argv in prop::collection::vec(word(), 1..5),
                environment in prop::collection::vec("[A-Z_]{1,8}=[ -~]{0,8}", 0..4),
                marked in any::<bool>(),
            ) {
                let mut strings = argv.clone();
                strings.extend(environment.iter().cloned());
                if marked {
                    strings.push(format!("{RUN_MARKER}=1"));
                }
                strings.extend([String::new(), format!("{RUN_MARKER}=dyld")]);
                let buf = answer(argv.len(), &exec_path, padding, &strings);
                let marked = marked || environment.iter().any(|entry| entry.split('=').next() == Some(RUN_MARKER));
                prop_assert_eq!(parse_proc_args(&buf), Arguments::Read { argv, marked });
            }

            #[test]
            fn any_answer_from_the_kernel_is_read_without_panicking(
                buf in prop::collection::vec(any::<u8>(), 0..96),
                argc in prop_oneof![Just(None), any::<c_int>().prop_map(Some)],
            ) {
                let mut buf = buf;
                if let Some(argc) = argc {
                    buf.splice(..buf.len().min(size_of::<c_int>()), argc.to_ne_bytes());
                }
                let _ = parse_proc_args(&buf);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn answer(argc: i32, exec_path: &str, strings: &[&str], padding: usize) -> Vec<u8> {
            let mut buf = argc.to_ne_bytes().to_vec();
            buf.extend_from_slice(exec_path.as_bytes());
            buf.push(0);
            // The kernel aligns what follows the path.
            buf.resize(buf.len() + padding, 0);
            for word in strings {
                buf.extend_from_slice(word.as_bytes());
                buf.push(0);
            }
            buf
        }

        /// Taken from a `ruby server.rb` on this Mac.
        #[test]
        fn a_command_line_is_read_up_to_the_count_the_kernel_gives() {
            let buf = answer(
                2,
                "/nix/store/x-ruby-3.4.9/bin/ruby",
                &[
                    "ruby",
                    "server.rb",
                    "SHELL=/bin/zsh",
                    "TERM=xterm",
                    "",
                    "ptr_munge=",
                ],
                7,
            );
            assert_eq!(
                parse_proc_args(&buf),
                Arguments::Read {
                    argv: vec!["ruby".to_owned(), "server.rb".to_owned()],
                    marked: false,
                }
            );
        }

        #[test]
        fn the_marker_is_read_from_the_environment_beside_the_command_line() {
            let buf = answer(1, "/bin/x", &["x", "JIYU_RUN=1", "TERM=xterm"], 0);
            assert_eq!(
                parse_proc_args(&buf),
                Arguments::Read {
                    argv: vec!["x".to_owned()],
                    marked: true,
                }
            );
            // A variable whose name merely begins the same way is not it.
            let buf = answer(1, "/bin/x", &["x", "JIYU_RUNNER=1"], 0);
            assert!(matches!(
                parse_proc_args(&buf),
                Arguments::Read { marked: false, .. }
            ));
        }

        /// Taken from the playground's Rails server, which runs under Puma:
        /// the count still says two arguments, and the second of them, and
        /// the whole environment, are NULs (#127).
        #[test]
        fn a_process_that_wrote_a_title_over_its_command_line_says_nothing_but_the_title() {
            let buf = answer(
                2,
                "/nix/store/x-ruby-3.4.9/bin/ruby",
                &["puma 8.0.2 (tcp://127.0.0.1:3003) [rails] ", "", "", ""],
                7,
            );
            assert_eq!(
                parse_proc_args(&buf),
                Arguments::Renamed {
                    title: "puma 8.0.2 (tcp://127.0.0.1:3003) [rails]".to_owned(),
                }
            );
        }

        /// Taken from `npm run dev` on this Mac, under the Vite it started:
        /// npm writes the command it was given over its command line, and
        /// for an ancestor that title is the only thing left to match a
        /// registered command against (#270). The process itself is still
        /// taken for one that says nothing but its title.
        #[test]
        fn an_ancestor_that_wrote_a_title_over_its_command_line_is_read_by_the_title() {
            let vite = answer(
                3,
                "/nix/store/x-nodejs-slim-26.13.0/bin/node",
                &["node", "/src/shop/node_modules/vite/bin/vite.js", "dev"],
                0,
            );
            let npm = answer(
                4,
                "/nix/store/x-nodejs-slim-26.13.0/bin/node",
                &["npm run dev", "", "", ""],
                0,
            );
            let mut lineage = Lineage::default();
            record(&mut lineage, 0, 20, parse_proc_args(&vite));
            record(&mut lineage, 1, 10, parse_proc_args(&npm));
            assert_eq!(lineage.commands[1], ["npm", "run", "dev"]);
            assert_eq!(lineage.command_pids, [20, 10]);
            assert_eq!(lineage.renamed, None);

            let mut alone = Lineage::default();
            record(&mut alone, 0, 10, parse_proc_args(&npm));
            assert!(alone.commands.is_empty());
            assert_eq!(alone.renamed.as_deref(), Some("npm run dev"));
        }

        /// The region ends part-way through the arguments, with no NUL
        /// after the last of them, so the loop runs out rather than
        /// meeting an empty word. What was read is a title, not a command
        /// line the count says is longer than it is.
        #[test]
        fn a_region_that_ends_before_the_count_is_met_is_a_title() {
            let mut buf = 3i32.to_ne_bytes().to_vec();
            buf.extend_from_slice(b"/bin/x\0");
            buf.extend_from_slice(b"puma 8.0.2\0[rails]");
            assert_eq!(
                parse_proc_args(&buf),
                Arguments::Renamed {
                    title: "puma 8.0.2".to_owned(),
                }
            );
        }

        /// A count of none leaves nothing to read, and nothing read is not
        /// a command line a dev server can be judged by (ADR 0022).
        #[test]
        fn a_count_of_no_arguments_says_nothing() {
            assert_eq!(parse_proc_args(&answer(0, "/bin/x", &[], 0)), Arguments::Unknown);
            assert_eq!(
                parse_proc_args(&answer(0, "/bin/x", &["TERM=xterm"], 0)),
                Arguments::Unknown,
                "an environment without a command line is still no command line"
            );
        }

        /// The same process, its title short enough that the region ends
        /// before the count of arguments is met.
        #[test]
        fn a_command_line_that_runs_out_before_the_count_is_a_title_too() {
            let buf = answer(3, "/bin/x", &["puma 8.0.2 [rails]"], 3);
            assert_eq!(
                parse_proc_args(&buf),
                Arguments::Renamed {
                    title: "puma 8.0.2 [rails]".to_owned(),
                }
            );
        }

        /// Measured on this Mac: macOS answers for `/bin/zsh -l` with its
        /// two arguments and nothing else, because the environment of a
        /// binary Apple signed is kept out of this answer. Such a process
        /// says what it ran perfectly well, and taking a missing
        /// environment for a rewritten command line would put every
        /// Apple-signed program in the wrong bucket.
        #[test]
        fn a_binary_whose_environment_macos_hides_still_says_what_it_ran() {
            let buf = answer(2, "/bin/zsh", &["-/bin/zsh", "-l"], 7);
            assert_eq!(
                parse_proc_args(&buf),
                Arguments::Read {
                    argv: vec!["-/bin/zsh".to_owned(), "-l".to_owned()],
                    marked: false,
                }
            );
        }

        #[test]
        fn an_answer_the_kernel_could_not_fill_says_nothing() {
            assert_eq!(parse_proc_args(&[]), Arguments::Unknown);
            assert_eq!(parse_proc_args(&1i32.to_ne_bytes()), Arguments::Unknown);
        }

        /// The reading above against the real thing: this process knows
        /// what it was run with and when it started.
        #[test]
        fn this_process_reads_as_what_it_was_run_with() {
            let pid = i32::try_from(std::process::id()).unwrap();
            let own: Vec<String> = std::env::args().collect();
            let Arguments::Read { argv, .. } = arguments(pid) else {
                panic!("a test binary does not rename itself");
            };
            assert_eq!(argv, own);
            assert!(bsd_info(pid).is_some_and(|info| started_at(&info) > 0));
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProcessInfo {
    pub uid: Option<u32>,
    pub cwd: Option<PathBuf>,
    /// When it started, as [`started_at`] reads it, so that this process
    /// can be told from a later one wearing the same pid; `None` where the
    /// platform cannot say.
    pub started_at: Option<u64>,
}

/// The environment variable `jiyu run` sets, which its children inherit
/// (ADR 0023).
pub const RUN_MARKER: &str = "JIYU_RUN";

/// How far up the process tree to read. A dev server is a few levels below
/// the shell that started it.
const MAX_ANCESTORS: usize = 16;

/// When a process started, in microseconds since the epoch, as the kernel
/// took it down at fork.
///
/// It survives `exec`, so it still names the process after `jiyu run` has
/// replaced itself with the command it was given, and it tells a process
/// apart from a later one that happens to have the same pid (#127).
///
/// `None` where it is not implemented, which means a mark left by
/// `jiyu run` cannot be checked and is not believed.
pub fn started_at(pid: u32) -> Option<u64> {
    #[cfg(target_os = "macos")]
    {
        macos::bsd_info(i32::try_from(pid).ok()?).map(|info| macos::started_at(&info))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = pid;
        None
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lineage {
    /// The process itself first, then its ancestors. A process that does
    /// not say what it ran is left out, except an ancestor that wrote a
    /// title over its command line, which is there as its title's words.
    pub commands: Vec<Vec<String>>,
    /// The pid each of `commands` was read from, in the same order, so that
    /// the ancestor a registered command matched can be asked where it
    /// runs — which is where the user started the server (#147).
    pub command_pids: Vec<u32>,
    /// The process itself first, then its ancestors, whether or not each
    /// said what it ran. What a mark from `jiyu run` is looked up by.
    pub pids: Vec<u32>,
    pub marked: bool,
    /// The process wrote a title of its own over the region that held its
    /// command line, so there is nothing left to read; this is the title
    /// (#127). Puma does this, and Unicorn, gunicorn and Sidekiq with it.
    pub renamed: Option<String>,
}

pub struct Processes {
    system: System,
}

impl Default for Processes {
    fn default() -> Self {
        Self::new()
    }
}

/// A process table with nothing read into it yet. `sysinfo` fails this only
/// on a platform it does not support, and macOS and Linux, the only ones jiyu
/// builds for, are not that.
fn empty_system() -> System {
    System::new().expect("sysinfo supports macOS and Linux")
}

impl Processes {
    pub fn new() -> Self {
        Self {
            system: empty_system(),
        }
    }

    /// Reads the owner and working directory of `pids`. Processes that have
    /// exited are missing from the result.
    pub fn inspect(&mut self, pids: &[u32]) -> HashMap<u32, ProcessInfo> {
        let pids: Vec<Pid> = pids.iter().map(|&pid| Pid::from_u32(pid)).collect();
        let kind = ProcessRefreshKind::nothing()
            .with_user(UpdateKind::Always)
            .with_cwd(UpdateKind::Always);
        // A table of its own for every call. One kept across scans answers
        // for a pid with what it read the last time that pid was asked
        // about, and a pid comes round again: the daemon would then name a
        // dev server after another process's directory
        // (docs/design/README.md, 観測の写真).
        let mut system = empty_system();
        system.refresh_processes_specifics(ProcessesToUpdate::Some(&pids), true, kind);
        pids.iter()
            .filter_map(|pid| {
                let process = system.process(*pid)?;
                let info = ProcessInfo {
                    uid: process.user_id().map(|uid| **uid),
                    cwd: process.cwd().map(PathBuf::from),
                    // The kernel's own microsecond, not the seconds
                    // `sysinfo` reports: it is what names one process and
                    // no other (#127, #135).
                    started_at: started_at(pid.as_u32()),
                };
                Some((pid.as_u32(), info))
            })
            .collect()
    }

    /// Reads the command line of `pid` and of its ancestors, and whether it
    /// runs under `jiyu run`.
    ///
    /// Only the marker is read from the environment; the rest of a process's
    /// environment may hold secrets and is not kept.
    ///
    /// macOS reads this from the kernel itself, so that the arguments are
    /// counted the way the kernel counts them (see `macos::parse_proc_args`);
    /// the buffers `sysinfo` keeps are for [`Processes::inspect`] there.
    pub fn lineage(&mut self, pid: u32) -> Lineage {
        #[cfg(target_os = "macos")]
        {
            let _ = &mut self.system;
            macos::lineage(pid)
        }
        #[cfg(not(target_os = "macos"))]
        {
            self.lineage_through_sysinfo(pid)
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn lineage_through_sysinfo(&mut self, pid: u32) -> Lineage {
        let mut lineage = Lineage::default();
        let mut next = Some(Pid::from_u32(pid));
        for step in 0..MAX_ANCESTORS {
            let Some(current) = next.take() else { break };
            // The environment is only read for the process itself; children
            // inherit the marker, so an ancestor cannot add one it lacks.
            let mut kind = ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always);
            if step == 0 {
                kind = kind.with_environ(UpdateKind::Always);
            }
            self.system
                .refresh_processes_specifics(ProcessesToUpdate::Some(&[current]), true, kind);
            let Some(process) = self.system.process(current) else {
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_far_end_of_a_connection_to_this_process_is_this_process() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let peer = listener.local_addr().unwrap();
        let stream = std::net::TcpStream::connect(peer).unwrap();
        let local = stream.local_addr().unwrap();
        let own = Some(std::process::id());

        assert_eq!(
            owner_of_peer(local, peer, None, Side::Server),
            own,
            "before accept"
        );
        let (_accepted, _) = listener.accept().unwrap();
        assert_eq!(
            owner_of_peer(local, peer, None, Side::Server),
            own,
            "after accept"
        );
        assert_eq!(
            owner_of_peer(local, peer, Some(1), Side::Server),
            own,
            "a wrong hint"
        );

        let owners = PeerOwners::default();
        assert_eq!(owners.owner(local, peer), own);
        assert_eq!(owners.owner(local, peer), own, "from the hint");

        drop(listener);
        let free = SocketAddr::from(([127, 0, 0, 1], peer.port()));
        let elsewhere = SocketAddr::from(([127, 0, 0, 1], local.port().wrapping_add(1)));
        assert_eq!(
            owner_of_peer(elsewhere, free, own, Side::Server),
            None,
            "nobody listens there now"
        );
    }

    #[test]
    fn the_near_end_of_a_connection_from_this_process_is_this_process() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let _stream = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (accepted, client) = listener.accept().unwrap();
        let local = accepted.local_addr().unwrap();
        let own = Some(std::process::id());

        assert_eq!(owner_of_peer(local, client, None, Side::Client), own);
        assert_eq!(
            owner_of_peer(local, client, Some(1), Side::Client),
            own,
            "a wrong hint"
        );

        let owners = ClientOwners::default();
        assert_eq!(owners.owner(local, client), own);
        assert_eq!(owners.owner(local, client), own, "from the hint");

        let gone = SocketAddr::from(([127, 0, 0, 1], client.port().wrapping_add(1)));
        assert_eq!(owners.owner(local, gone), None, "nobody connects from there");
        assert_eq!(
            owners.owner(local, client),
            own,
            "a stranger changes nothing for the next client"
        );
    }

    #[cfg(target_os = "linux")]
    const UNDUMPABLE_CONNECT: &str = "JIYU_TEST_UNDUMPABLE_CONNECT";

    #[cfg(target_os = "linux")]
    #[test]
    #[allow(
        clippy::undocumented_unsafe_blocks,
        reason = "prctl with PR_SET_DUMPABLE takes plain integers and touches no memory of this process"
    )]
    fn helper_undumpable_client() {
        let Some(target) = std::env::var_os(UNDUMPABLE_CONNECT) else {
            return;
        };
        let target: SocketAddr = target.to_str().unwrap().parse().unwrap();
        assert_eq!(unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) }, 0);
        let _stream = std::net::TcpStream::connect(target).unwrap();
        std::thread::sleep(std::time::Duration::from_secs(30));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_client_of_this_user_that_is_not_dumpable_is_still_this_user() {
        use std::os::unix::fs::MetadataExt;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "listen::tests::helper_undumpable_client"])
            .env(UNDUMPABLE_CONNECT, listener.local_addr().unwrap().to_string())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let (accepted, client) = listener.accept().unwrap();
        let local = accepted.local_addr().unwrap();
        let fds_owner = std::fs::metadata(format!("/proc/{}/fd", child.id())).map(|meta| meta.uid());
        let owners = ClientOwners::default();
        let this_user = owners.is_this_user(local, client);
        let stranger = SocketAddr::from(([127, 0, 0, 1], client.port().wrapping_add(1)));
        let nobody = owners.is_this_user(local, stranger);
        child.kill().unwrap();
        child.wait().unwrap();

        assert_eq!(fds_owner.unwrap(), 0, "the client is not dumpable");
        assert!(this_user);
        assert!(!nobody, "no row connects from there");
    }

    #[test]
    fn a_listener_of_this_process_does_not_vouch_for_a_client_on_its_port() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap();
        let local = SocketAddr::from(([127, 0, 0, 1], 8481));
        let own = Some(std::process::id());

        assert_eq!(owner_of_peer(local, port, None, Side::Server), own);
        assert_eq!(owner_of_peer(local, port, None, Side::Client), None);
        assert_eq!(
            owner_of_peer(local, port, own, Side::Client),
            None,
            "with this process as the hint"
        );
        assert_eq!(ClientOwners::default().owner(local, port), None);
    }

    #[test]
    fn a_listener_covers_its_own_address_and_any_on_its_port() {
        let peer: SocketAddr = "127.0.0.1:3000".parse().unwrap();
        assert!(covers(peer, peer));
        assert!(covers("0.0.0.0:3000".parse().unwrap(), peer));
        assert!(covers("[::]:3000".parse().unwrap(), peer));
        assert!(!covers("[::1]:3000".parse().unwrap(), peer));
        assert!(!covers("127.0.0.1:3001".parse().unwrap(), peer));
    }

    #[test]
    fn finds_a_socket_this_process_listens_on() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let sockets = listening_tcp().unwrap();
        let ours = sockets
            .iter()
            .find(|s| s.addr == addr)
            .expect("own listener is listed");
        assert_eq!(ours.pid, std::process::id());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn every_listener_matches_the_reference_crate() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        assert!(
            listening_tcp().unwrap().iter().any(|s| s.addr == addr),
            "a listener this test just opened is found"
        );

        // Dev servers start and stop on a developer's machine while this
        // runs, and one that began listening after jiyu's listing would
        // read here as a socket jiyu cannot see. So the reference crate is
        // asked on either side of jiyu's listing, and only what it found
        // both times — and which was therefore listening throughout — is
        // held against it.
        let before = theirs();
        let ours: std::collections::BTreeSet<Socket> = listening_tcp()
            .unwrap()
            .iter()
            .map(|s| socket(s.pid, s.addr))
            .collect();
        let after = theirs();

        // Only this user's processes are ours to read at all.
        let uid = crate::current_uid();
        let pids: Vec<u32> = before.iter().map(|(pid, ..)| *pid).collect();
        let mine: std::collections::BTreeSet<u32> = Processes::new()
            .inspect(&pids)
            .into_iter()
            .filter(|(_, info)| info.uid == Some(uid))
            .map(|(pid, _)| pid)
            .collect();

        let missing: Vec<&Socket> = before
            .intersection(&after)
            .filter(|(pid, ..)| mine.contains(pid))
            .filter(|socket| !ours.contains(socket))
            .collect();
        assert!(
            missing.is_empty(),
            "the reference crate found listeners jiyu did not: {missing:?}"
        );
    }

    #[cfg(target_os = "macos")]
    type Socket = (u32, Option<std::net::IpAddr>, u16);

    #[cfg(target_os = "macos")]
    fn socket(pid: u32, addr: SocketAddr) -> Socket {
        let ip = (!addr.ip().is_unspecified()).then(|| addr.ip());
        (pid, ip, addr.port())
    }

    #[cfg(target_os = "macos")]
    fn theirs() -> std::collections::BTreeSet<Socket> {
        listeners::get_all()
            .expect("the reference crate lists listeners")
            .into_iter()
            .filter(|l| {
                l.protocol == listeners::Protocol::TCP
                    && l.state == listeners::SocketState::Listen
                    && l.process.pid != std::process::id()
            })
            .map(|l| socket(l.process.pid, l.socket))
            .collect()
    }

    #[test]
    fn the_summary_changes_when_a_watched_process_opens_a_listener() {
        let watched = [std::process::id()];
        let Some(before) = activity_summary(&watched) else {
            return; // Not implemented on this OS; the daemon lists every time.
        };
        // Only the change is asserted: tests run side by side in one
        // process, so another test may have moved the summary already.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        assert_ne!(
            Some(before),
            activity_summary(&watched),
            "a new listener in a watched process changes the summary"
        );
        drop(listener);
    }

    #[test]
    fn a_process_the_summary_was_not_given_does_not_change_it() {
        if activity_summary(&[]).is_none() {
            return; // Not implemented on this OS; the daemon lists every time.
        }
        // The watched process is a `sleep`, not this one: the tests of this
        // crate run side by side in one process and open sockets of their
        // own, which would move a summary taken over it.
        let mut watched_child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let watched = [watched_child.id()];
        let before = activity_summary(&watched);
        let mut other = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        assert_eq!(
            before,
            activity_summary(&watched),
            "a process that is not watched does not change the summary"
        );
        other.kill().unwrap();
        other.wait().unwrap();
        watched_child.kill().unwrap();
        watched_child.wait().unwrap();
    }

    #[test]
    fn reads_the_command_lines_of_this_process_and_its_ancestors() {
        let lineage = Processes::new().lineage(std::process::id());
        let own = lineage.commands.first().expect("the process itself is read");
        assert!(
            own[0].contains("jiyu_platform") || own[0].contains("deps"),
            "the test binary names itself: {own:?}"
        );
        assert!(
            lineage.commands.len() > 1,
            "the test runner is an ancestor: {:?}",
            lineage.commands
        );
        // The marker is only set by `jiyu run`.
        assert!(!lineage.marked);
    }

    const IDLE: &str = "JIYU_TEST_IDLE";

    #[test]
    fn helper_idle() {
        if std::env::var_os(IDLE).is_some() {
            std::thread::sleep(std::time::Duration::from_secs(30));
        }
    }

    /// The process does not listen, so no daemon on this machine takes it
    /// for a dev server (#233).
    #[test]
    fn reads_the_marker_a_process_was_started_with() {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "listen::tests::helper_idle"])
            .env(IDLE, "1")
            .env(RUN_MARKER, "1")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // `spawn` returns once the exec has closed the child's descriptors,
        // which on Linux is before the new image's arguments and environment
        // can be read: until then the child reads as this test binary with
        // no arguments and no marker.
        let mut processes = Processes::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let lineage = loop {
            let lineage = processes.lineage(child.id());
            let execed = lineage
                .commands
                .first()
                .is_some_and(|command| command.iter().any(|word| word == "--exact"));
            if execed || std::time::Instant::now() > deadline {
                break lineage;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(lineage.marked, "{:?}", lineage.commands.first());
    }

    #[test]
    fn reads_the_owner_and_working_directory_of_this_process() {
        let pid = std::process::id();
        let info = Processes::new().inspect(&[pid]).remove(&pid).unwrap();
        assert_eq!(info.uid, Some(crate::current_uid()));
        assert_eq!(info.cwd, Some(std::env::current_dir().unwrap()));
    }
}
