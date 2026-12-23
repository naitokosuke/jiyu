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
use std::ffi::CStr;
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
    let Some(list) = IfAddrs::get() else {
        return Vec::new();
    };
    let index_of = |name: &CStr| {
        // SAFETY: `name` is NUL-terminated, and the call only reads it.
        unsafe { libc::if_nametoindex(name.as_ptr()) }
    };
    // SAFETY: the list is the one `getifaddrs` returned, which `list` owns
    // and keeps alive until it is dropped, after this call.
    let mut found = unsafe { read(list.0, index_of) };
    found.sort();
    found.dedup();
    found
}

/// The list `getifaddrs` returned, freed when this is dropped, so that no
/// way out of [`interfaces`] — a panic included — leaves it allocated.
struct IfAddrs(*mut libc::ifaddrs);

impl IfAddrs {
    fn get() -> Option<Self> {
        let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
        // SAFETY: `list` is a valid out-pointer. On failure nothing is
        // allocated and there is nothing to free.
        (unsafe { libc::getifaddrs(&raw mut list) } == 0).then_some(Self(list))
    }
}

impl Drop for IfAddrs {
    fn drop(&mut self) {
        // SAFETY: the list came from a successful `getifaddrs`, and this is
        // the only place it is freed.
        unsafe { libc::freeifaddrs(self.0) };
    }
}

/// Reads the interfaces worth announcing out of an `ifaddrs` list. Apart
/// from `index_of`, it calls nothing, which is what lets Miri check the
/// pointer walk (docs/tech-notes/verification-tools-2026-09.md).
///
/// # Safety
///
/// `list` is null or the head of a list in which every `ifa_next` is null
/// or another such node, every `ifa_name` is a NUL-terminated string, and
/// every `ifa_addr` is null or points at a socket address as long as its
/// family says, all of it valid for the whole call.
unsafe fn read(list: *const libc::ifaddrs, index_of: impl Fn(&CStr) -> u32) -> Vec<Interface> {
    let mut found = Vec::new();
    let mut cursor = list;
    while !cursor.is_null() {
        // SAFETY: a non-null node of the list, valid by the contract.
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
        // SAFETY: `ifa_addr` is non-null, so it points at a socket address,
        // and every socket address starts with its family.
        if i32::from(unsafe { (*entry.ifa_addr).sa_family }) != libc::AF_INET {
            continue;
        }
        // SAFETY: an address of the AF_INET family is a `sockaddr_in`.
        let sin = unsafe { &*entry.ifa_addr.cast::<libc::sockaddr_in>() };
        let addr = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
        if addr.is_link_local() {
            continue;
        }
        // SAFETY: `ifa_name` is NUL-terminated by the contract.
        let name = unsafe { CStr::from_ptr(entry.ifa_name) };
        let index = index_of(name);
        if index == 0 {
            continue;
        }
        found.push(Interface {
            name: name.to_string_lossy().into_owned(),
            index,
            addr,
        });
    }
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

    /// Dropped, it deallocates the connection, which withdraws every record
    /// registered on it; only then are the slots in `records` freed, so no
    /// reply can reach one that is gone.
    struct Connection {
        sd: ServiceRef,
        records: BTreeMap<Record, (RecordRef, Owned)>,
        heard: Arc<Mutex<Heard>>,
    }

    /// What a reply needs to say which name it is about.
    struct Slot {
        name: String,
        heard: Arc<Mutex<Heard>>,
    }

    /// A slot on the heap, held through a raw pointer rather than a `Box`:
    /// mDNSResponder keeps a copy of the pointer, and moving a `Box` would
    /// assert that nothing else points at what it owns. Freed on drop.
    struct Owned(*mut Slot);

    impl Owned {
        fn new(slot: Slot) -> Self {
            Self(Box::into_raw(Box::new(slot)))
        }

        fn context(&self) -> *mut c_void {
            self.0.cast()
        }
    }

    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: the pointer came from `Box::into_raw` in `new` and is
            // freed here once.
            drop(unsafe { Box::from_raw(self.0) });
        }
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
            let slot = Owned::new(Slot {
                name: record.name.clone(),
                heard: self.heard.clone(),
            });
            let mut reference: RecordRef = std::ptr::null_mut();
            // SAFETY: every pointer is valid for the call, and the name and
            // the address are copied before it returns. The slot outlives
            // the record: both leave `records` together, the record first.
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
                    slot.context(),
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
        // SAFETY: the context is the `Owned` slot registered with this
        // record, which is freed only after the record is withdrawn, and
        // is only read here.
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

    /// No mDNSResponder here: the reply is called the way the client
    /// library calls it, with the context the record was registered with,
    /// so that Miri checks the pointer behind it.
    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_reply_reaches_the_slot_it_was_registered_with() {
            let heard = Arc::new(Mutex::new(Heard::default()));
            let slot = Owned::new(Slot {
                name: "main-shop.local".to_owned(),
                heard: heard.clone(),
            });
            let none = std::ptr::null_mut();
            replied(none, none, 0, ERR_POLICY_DENIED, slot.context());
            assert_eq!(heard.lock().unwrap().refusal, Some(Refusal::NoPermission));
            replied(none, none, 0, 0, slot.context());
            assert_eq!(heard.lock().unwrap().refusal, None);
            replied(none, none, 0, ERR_NAME_CONFLICT, slot.context());

            // Moved the way `records` moves it, the slot is still the one
            // the reply points at.
            let moved = vec![slot];
            replied(none, none, 0, ERR_NAME_CONFLICT, moved[0].context());
            drop(moved);
            let heard = heard.lock().unwrap();
            assert_eq!(heard.conflicts, BTreeSet::from(["main-shop.local".to_owned()]));
        }

        #[test]
        fn any_other_error_is_reported_with_its_code() {
            let heard = Arc::new(Mutex::new(Heard::default()));
            let slot = Owned::new(Slot {
                name: "main-shop.local".to_owned(),
                heard: heard.clone(),
            });
            let none = std::ptr::null_mut();
            replied(none, none, 0, -65537, slot.context());
            let refusal = heard.lock().unwrap().refusal.clone().unwrap();
            assert_eq!(
                refusal.to_string(),
                "mDNSResponder refused the names (DNS-SD error -65537)"
            );
            assert!(heard.lock().unwrap().conflicts.is_empty());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One node of a list built the way `getifaddrs` builds it, in memory
    /// the test owns, so that Miri can follow the pointers.
    struct Node {
        name: std::ffi::CString,
        addr: Option<Box<libc::sockaddr_in>>,
        flags: libc::c_int,
    }

    fn node(name: &str, addr: Option<[u8; 4]>, flags: libc::c_int) -> Node {
        let addr = addr.map(|octets| {
            // SAFETY: every field of `sockaddr_in` is an integer or an array
            // of them, for which zero is a value.
            let mut sin: libc::sockaddr_in = unsafe { std::mem::zeroed() };
            sin.sin_family = libc::sa_family_t::try_from(libc::AF_INET).unwrap();
            sin.sin_addr.s_addr = u32::from(Ipv4Addr::from(octets)).to_be();
            Box::new(sin)
        });
        Node {
            name: std::ffi::CString::new(name).unwrap(),
            addr,
            flags,
        }
    }

    fn read_nodes(nodes: &mut [Node]) -> Vec<Interface> {
        let mut list: Vec<libc::ifaddrs> = nodes
            .iter_mut()
            .map(|node| {
                // SAFETY: zero is a value for every field of `ifaddrs`:
                // integers and pointers, which null makes absent.
                let mut entry: libc::ifaddrs = unsafe { std::mem::zeroed() };
                entry.ifa_name = node.name.as_ptr().cast_mut();
                entry.ifa_flags = node.flags.cast_unsigned();
                entry.ifa_addr = node
                    .addr
                    .as_mut()
                    .map_or(std::ptr::null_mut(), |sin| (&raw mut **sin).cast());
                entry
            })
            .collect();
        let base = list.as_mut_ptr();
        for i in 1..list.len() {
            // SAFETY: `i` and `i - 1` are within `list`, which is not moved
            // again before it is read.
            unsafe { (*base.add(i - 1)).ifa_next = base.add(i) };
        }
        let head = if list.is_empty() {
            std::ptr::null()
        } else {
            base.cast_const()
        };
        // SAFETY: a list as `read` asks for, alive until the end of this
        // function.
        unsafe { read(head, |name| u32::from(name.to_bytes() != b"gone")) }
    }

    const UP: libc::c_int = libc::IFF_UP | libc::IFF_RUNNING | libc::IFF_MULTICAST;

    #[test]
    fn a_refusal_says_where_to_give_the_permission_or_what_failed() {
        assert!(
            Refusal::NoPermission
                .to_string()
                .contains("Privacy & Security, Local Network")
        );
        assert_eq!(Refusal::Failed("it broke".into()).to_string(), "it broke");
    }

    #[test]
    fn reading_the_list_keeps_only_the_interfaces_a_device_could_reach() {
        let found = read_nodes(&mut [
            node("en0", Some([192, 168, 1, 5]), UP),
            node("lo0", Some([127, 0, 0, 1]), UP | libc::IFF_LOOPBACK),
            node("utun0", Some([10, 8, 0, 2]), UP | libc::IFF_POINTOPOINT),
            node("en1", None, UP),
            node("en2", Some([169, 254, 3, 4]), UP),
            node("en3", Some([192, 168, 2, 9]), libc::IFF_UP),
            node("gone", Some([192, 168, 3, 1]), UP),
        ]);
        assert_eq!(
            found,
            [Interface {
                name: "en0".to_owned(),
                index: 1,
                addr: Ipv4Addr::new(192, 168, 1, 5),
            }]
        );
        assert!(read_nodes(&mut []).is_empty(), "an empty list is no interface");
    }

    #[test]
    fn no_interface_listed_is_the_loopback_or_link_local() {
        for interface in interfaces() {
            assert!(!interface.addr.is_loopback(), "{interface:?}");
            assert!(!interface.addr.is_link_local(), "{interface:?}");
            assert_ne!(interface.index, 0, "{interface:?}");
        }
    }
}
