//! Announcing the shared names on the local network (ADR 0012).
//!
//! The announcing is the OS's: on macOS, mDNSResponder, asked through the
//! DNS-SD API in libSystem for one address record per name and interface.
//! The records live as long as the connection that registered them, so a
//! daemon that exits, however it exits, takes its names off the network.
//!
//! Linux would ask Avahi, over D-Bus; that is not built, and the
//! [`Advertiser`] there says so.
//!
//! Checked on macOS 27.2 (arm64), 2026-11-09: [`interfaces`] lists `en0`
//! with its Wi-Fi address and leaves out `lo0`, the `utun*` tunnels, and
//! the interfaces with no IPv4 address.
//! [`Bonjour`] has not been checked against a second machine; a test that
//! announced would publish on the network the machine is on, so none does.

use std::collections::BTreeSet;
use std::net::Ipv4Addr;

/// An interface the names can be announced on: up, able to multicast, and
/// neither the loopback nor a point-to-point link (a VPN's tunnel).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Interface {
    pub name: String,
    pub index: u32,
    pub addr: Ipv4Addr,
}

/// One name announced on one interface.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Record {
    /// `main-shop.local`
    pub name: String,
    pub interface: u32,
    pub addr: Ipv4Addr,
}

/// What the network said back.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Heard {
    /// Names another device already answers for, heard since the last call.
    pub conflicts: BTreeSet<String>,
    /// Why nothing can be announced, for as long as that is so.
    pub refusal: Option<Refusal>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// macOS asks before an app takes part in the local network, and the
    /// answer was no, or the question is still open (System Settings,
    /// Privacy & Security, Local Network).
    NoPermission,
    Failed(String),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::NoPermission => f.write_str(
                "macOS has not let jiyu use the local network (System Settings, Privacy & \
                 Security, Local Network)",
            ),
            Refusal::Failed(why) => f.write_str(why),
        }
    }
}

/// The OS boundary for announcing names, so that the daemon's side of it
/// runs in tests against a fake.
pub trait Advertiser: Send {
    /// Makes `records` the ones on the network, adding and withdrawing what
    /// differs from the last call, and returns what was heard since then.
    fn advertise(&mut self, records: &BTreeSet<Record>) -> Heard;
}

/// The settings pane where the permission is given.
pub const PERMISSION_SETTINGS_URL: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_LocalNetwork";

/// The platform's advertiser.
pub fn advertiser() -> Box<dyn Advertiser> {
    #[cfg(target_os = "macos")]
    {
        Box::new(bonjour::Bonjour::start())
    }
    #[cfg(not(target_os = "macos"))]
    {
        Box::new(Unsupported)
    }
}

#[cfg(not(target_os = "macos"))]
struct Unsupported;

#[cfg(not(target_os = "macos"))]
impl Advertiser for Unsupported {
    fn advertise(&mut self, _records: &BTreeSet<Record>) -> Heard {
        Heard {
            conflicts: BTreeSet::new(),
            refusal: Some(Refusal::Failed(
                "sharing on the local network is built for macOS only; Avahi is not asked yet".to_owned(),
            )),
        }
    }
}

pub fn interfaces() -> Vec<Interface> {
    let mut found = Vec::new();
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `list` is a valid out-pointer; on success it receives a list
    // freed below with `freeifaddrs`.
    if unsafe { libc::getifaddrs(&raw mut list) } != 0 {
        return found;
    }
    let mut cursor = list;
    while !cursor.is_null() {
        // SAFETY: `cursor` is a node of the list `getifaddrs` returned,
        // which stays valid until `freeifaddrs`.
        let entry = unsafe { &*cursor };
        cursor = entry.ifa_next;
        let flags = entry.ifa_flags;
        let has = |flag: libc::c_int| flags & flag.cast_unsigned() != 0;
        let wanted = has(libc::IFF_UP)
            && has(libc::IFF_RUNNING)
            && has(libc::IFF_MULTICAST)
            && !has(libc::IFF_LOOPBACK)
            && !has(libc::IFF_POINTOPOINT);
        if !wanted || entry.ifa_addr.is_null() {
            continue;
        }
        // SAFETY: `ifa_addr` is non-null and points at a sockaddr whose
        // family says how to read the rest.
        if i32::from(unsafe { (*entry.ifa_addr).sa_family }) != libc::AF_INET {
            continue;
        }
        // SAFETY: an AF_INET address is a `sockaddr_in`.
        let sin = unsafe { &*entry.ifa_addr.cast::<libc::sockaddr_in>() };
        let addr = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
        if addr.is_link_local() {
            continue;
        }
        // SAFETY: `ifa_name` is a NUL-terminated string owned by the list.
        let name = unsafe { std::ffi::CStr::from_ptr(entry.ifa_name) };
        // SAFETY: as above.
        let index = unsafe { libc::if_nametoindex(entry.ifa_name) };
        if index == 0 {
            continue;
        }
        found.push(Interface {
            name: name.to_string_lossy().into_owned(),
            index,
            addr,
        });
    }
    // SAFETY: `list` came from a successful `getifaddrs` and is freed once.
    unsafe { libc::freeifaddrs(list) };
    found.sort();
    found.dedup();
    found
}

#[cfg(target_os = "macos")]
mod bonjour {
    //! mDNSResponder through `dns_sd.h`. The connection lives on a thread
    //! of its own, which is the only one that touches it: the API is not
    //! thread-safe, and its replies arrive on a socket that has to be read.

    use std::collections::{BTreeMap, BTreeSet};
    use std::ffi::{CString, c_char, c_int, c_void};
    use std::sync::mpsc::{self, RecvTimeoutError};
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    use super::{Advertiser, Heard, Record, Refusal};

    type ServiceRef = *mut c_void;
    type RecordRef = *mut c_void;
    type Reply = extern "C" fn(ServiceRef, RecordRef, u32, i32, *mut c_void);

    // SAFETY: these are the declarations of `dns_sd.h`, which libSystem
    // exports on every macOS jiyu supports.
    unsafe extern "C" {
        fn DNSServiceCreateConnection(sd: *mut ServiceRef) -> i32;
        fn DNSServiceRegisterRecord(
            sd: ServiceRef,
            record: *mut RecordRef,
            flags: u32,
            interface: u32,
            fullname: *const c_char,
            rrtype: u16,
            rrclass: u16,
            rdlen: u16,
            rdata: *const c_void,
            ttl: u32,
            callback: Reply,
            context: *mut c_void,
        ) -> i32;
        fn DNSServiceRemoveRecord(sd: ServiceRef, record: RecordRef, flags: u32) -> i32;
        fn DNSServiceProcessResult(sd: ServiceRef) -> i32;
        fn DNSServiceRefSockFD(sd: ServiceRef) -> c_int;
        fn DNSServiceRefDeallocate(sd: ServiceRef);
    }

    const FLAGS_UNIQUE: u32 = 0x20;
    const TYPE_A: u16 = 1;
    const CLASS_IN: u16 = 1;
    /// The default mDNSResponder picks for host records.
    const TTL: u32 = 120;
    const ERR_NAME_CONFLICT: i32 = -65548;
    const ERR_POLICY_DENIED: i32 = -65570;

    /// How long the thread waits for new records before it reads the
    /// replies again.
    const TICK: Duration = Duration::from_millis(250);

    pub(super) struct Bonjour {
        wanted: mpsc::Sender<BTreeSet<Record>>,
        sent: Option<BTreeSet<Record>>,
        heard: Arc<Mutex<Heard>>,
    }

    impl Bonjour {
        pub(super) fn start() -> Self {
            let (wanted, rx) = mpsc::channel();
            let heard = Arc::new(Mutex::new(Heard::default()));
            let shared = heard.clone();
            std::thread::Builder::new()
                .name("jiyu-mdns".to_owned())
                .spawn(move || run(&rx, &shared))
                .expect("a thread can be started");
            Self {
                wanted,
                sent: None,
                heard,
            }
        }
    }

    impl Advertiser for Bonjour {
        fn advertise(&mut self, records: &BTreeSet<Record>) -> Heard {
            if self.sent.as_ref() != Some(records) {
                let _ = self.wanted.send(records.clone());
                self.sent = Some(records.clone());
            }
            let mut heard = self.heard.lock().unwrap_or_else(PoisonError::into_inner);
            Heard {
                conflicts: std::mem::take(&mut heard.conflicts),
                refusal: heard.refusal.clone(),
            }
        }
    }

    /// Ends when the [`Bonjour`] is dropped, and takes every name off the
    /// network as it does.
    fn run(rx: &mpsc::Receiver<BTreeSet<Record>>, heard: &Arc<Mutex<Heard>>) {
        let mut wanted = BTreeSet::new();
        let mut connection: Option<Connection> = None;
        loop {
            // With nothing announced there are no replies to read, so the
            // thread sleeps until there is something to announce.
            let next = if wanted.is_empty() {
                rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
            } else {
                rx.recv_timeout(TICK)
            };
            match next {
                Ok(records) => wanted = records,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            if wanted.is_empty() {
                connection = None;
                heard.lock().unwrap_or_else(PoisonError::into_inner).refusal = None;
                continue;
            }
            if connection.is_none() {
                connection = Connection::open(heard);
            }
            let Some(open) = connection.as_mut() else {
                continue;
            };
            open.sync(&wanted);
            if !open.read_replies() {
                // mDNSResponder went away; a new connection registers
                // everything again.
                connection = None;
            }
        }
    }

    struct Connection {
        sd: ServiceRef,
        records: BTreeMap<Record, (RecordRef, Box<Slot>)>,
        heard: Arc<Mutex<Heard>>,
    }

    /// What a reply needs to say which name it is about. Boxed so its
    /// address stays put while the reply can still arrive.
    struct Slot {
        name: String,
        heard: Arc<Mutex<Heard>>,
    }

    impl Connection {
        fn open(heard: &Arc<Mutex<Heard>>) -> Option<Self> {
            let mut sd: ServiceRef = std::ptr::null_mut();
            // SAFETY: `sd` is a valid out-pointer.
            let err = unsafe { DNSServiceCreateConnection(&raw mut sd) };
            if err != 0 {
                set_refusal(heard, refusal(err));
                return None;
            }
            Some(Self {
                sd,
                records: BTreeMap::new(),
                heard: heard.clone(),
            })
        }

        fn sync(&mut self, wanted: &BTreeSet<Record>) {
            let gone: Vec<Record> = self
                .records
                .keys()
                .filter(|record| !wanted.contains(*record))
                .cloned()
                .collect();
            for record in gone {
                if let Some((reference, _slot)) = self.records.remove(&record) {
                    // SAFETY: `reference` was registered on this connection
                    // and is removed once; the slot is dropped after it, so
                    // no reply can reach a freed slot.
                    unsafe { DNSServiceRemoveRecord(self.sd, reference, 0) };
                }
            }
            for record in wanted {
                if !self.records.contains_key(record) {
                    self.register(record);
                }
            }
        }

        fn register(&mut self, record: &Record) {
            let Ok(fullname) = CString::new(format!("{}.", record.name)) else {
                return;
            };
            let rdata = record.addr.octets();
            let slot = Box::new(Slot {
                name: record.name.clone(),
                heard: self.heard.clone(),
            });
            let mut reference: RecordRef = std::ptr::null_mut();
            // SAFETY: every pointer is valid for the call; `slot` outlives
            // the record, since both leave `records` together.
            let err = unsafe {
                DNSServiceRegisterRecord(
                    self.sd,
                    &raw mut reference,
                    FLAGS_UNIQUE,
                    record.interface,
                    fullname.as_ptr(),
                    TYPE_A,
                    CLASS_IN,
                    4,
                    rdata.as_ptr().cast(),
                    TTL,
                    replied,
                    (&raw const *slot).cast_mut().cast(),
                )
            };
            if err != 0 {
                set_refusal(&self.heard, refusal(err));
                return;
            }
            self.records.insert(record.clone(), (reference, slot));
        }

        /// False once the connection is broken.
        fn read_replies(&mut self) -> bool {
            // SAFETY: `sd` is an open connection.
            let fd = unsafe { DNSServiceRefSockFD(self.sd) };
            loop {
                let mut poll = libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: one valid pollfd, no waiting.
                if unsafe { libc::poll(&raw mut poll, 1, 0) } <= 0 {
                    return true;
                }
                // SAFETY: the socket is readable, so this does not block;
                // the replies it calls run on this thread.
                let err = unsafe { DNSServiceProcessResult(self.sd) };
                if err != 0 {
                    set_refusal(&self.heard, refusal(err));
                    return false;
                }
            }
        }
    }

    impl Drop for Connection {
        fn drop(&mut self) {
            // SAFETY: deallocating the connection withdraws and frees every
            // record on it; the slots are dropped after, with `records`.
            unsafe { DNSServiceRefDeallocate(self.sd) };
        }
    }

    extern "C" fn replied(_sd: ServiceRef, _record: RecordRef, _flags: u32, err: i32, context: *mut c_void) {
        // SAFETY: the context is the slot registered with this record,
        // alive until the record is removed.
        let slot = unsafe { &*context.cast::<Slot>() };
        let mut heard = slot.heard.lock().unwrap_or_else(PoisonError::into_inner);
        match err {
            0 => heard.refusal = None,
            ERR_NAME_CONFLICT => {
                heard.conflicts.insert(slot.name.clone());
            }
            err => heard.refusal = Some(refusal(err)),
        }
    }

    fn refusal(err: i32) -> Refusal {
        if err == ERR_POLICY_DENIED {
            Refusal::NoPermission
        } else {
            Refusal::Failed(format!("mDNSResponder refused the names (DNS-SD error {err})"))
        }
    }

    fn set_refusal(heard: &Arc<Mutex<Heard>>, refusal: Refusal) {
        heard.lock().unwrap_or_else(PoisonError::into_inner).refusal = Some(refusal);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_interface_listed_is_the_loopback_or_link_local() {
        for interface in interfaces() {
            assert!(!interface.addr.is_loopback(), "{interface:?}");
            assert!(!interface.addr.is_link_local(), "{interface:?}");
            assert_ne!(interface.index, 0, "{interface:?}");
        }
    }
}
