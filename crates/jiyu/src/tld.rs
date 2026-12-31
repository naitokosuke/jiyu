use std::net::{SocketAddr, ToSocketAddrs};
use std::path::Path;

pub use jiyu_core::tld::Tld;

pub const DNS_PORT: u16 = 8453;

pub fn resolves(tld: &str) -> bool {
    let resolved: Vec<_> = (format!("jiyu-doctor.{tld}"), 443)
        .to_socket_addrs()
        .map_or_default(std::iter::Iterator::collect);
    this_machine_alone(&resolved)
}

fn this_machine_alone(addrs: &[SocketAddr]) -> bool {
    !addrs.is_empty() && addrs.iter().all(|addr| addr.ip().is_loopback())
}

pub fn configured() -> Tld {
    let Ok(dir) = crate::config::dir() else {
        return Tld::default();
    };
    let read = crate::config::load(&dir).map(|config| config.tld);
    match crate::ca::dir() {
        Ok(ca_dir) => asked(read.ok(), &ca_dir),
        Err(_) => read.unwrap_or_default(),
    }
}

fn asked(read: Option<Tld>, ca_dir: &Path) -> Tld {
    read.unwrap_or_else(|| in_effect(Tld::default(), ca_dir))
}

pub fn current() -> Tld {
    in_effect_now(configured())
}

pub fn in_effect_now(configured: Tld) -> Tld {
    match crate::ca::dir() {
        Ok(dir) => in_effect(configured, &dir),
        Err(_) => configured,
    }
}

pub fn in_effect(configured: Tld, ca_dir: &Path) -> Tld {
    match vouched_for(ca_dir) {
        Some(tld) if !covers(ca_dir, configured) => tld,
        _ => configured,
    }
}

pub fn covers(ca_dir: &Path, tld: Tld) -> bool {
    vouched_for(ca_dir).is_none() || vouched(ca_dir).iter().any(|t| t == tld.as_str())
}

pub fn vouched_for(ca_dir: &Path) -> Option<Tld> {
    if !jiyu_pki::ca::exists(ca_dir) {
        return None;
    }
    Some(
        vouched(ca_dir)
            .iter()
            .find_map(|t| t.parse().ok())
            .unwrap_or_default(),
    )
}

fn vouched(ca_dir: &Path) -> Vec<String> {
    jiyu_pki::ca::permitted_tlds(ca_dir).unwrap_or_else(|| vec![Tld::LOCALHOST.to_string()])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test() -> Tld {
        "test".parse().unwrap()
    }

    #[test]
    fn names_resolve_only_when_every_address_is_this_machine() {
        let addrs = |ips: &[&str]| -> Vec<SocketAddr> {
            let addr = |ip: &&str| SocketAddr::new(ip.parse().unwrap(), 443);
            ips.iter().map(addr).collect()
        };
        assert!(this_machine_alone(&addrs(&["127.0.0.1", "::1"])));
        assert!(!this_machine_alone(&addrs(&["127.0.0.1", "192.0.2.1"])));
        assert!(!this_machine_alone(&[]));
    }

    #[test]
    fn a_new_tld_waits_for_a_ca_that_vouches_for_it() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            in_effect(test(), dir.path()),
            test(),
            "no CA yet: the next one is made for it"
        );

        jiyu_pki::ca::generate(dir.path(), &["localhost"]).unwrap();
        assert_eq!(in_effect(test(), dir.path()), Tld::LOCALHOST);
        assert!(!covers(dir.path(), test()));
        assert_eq!(in_effect(Tld::LOCALHOST, dir.path()), Tld::LOCALHOST);

        jiyu_pki::ca::renew(dir.path(), &["localhost", "test"]).unwrap();
        assert_eq!(in_effect(test(), dir.path()), test());
        assert_eq!(in_effect(Tld::LOCALHOST, dir.path()), Tld::LOCALHOST);

        jiyu_pki::ca::renew(dir.path(), &["test"]).unwrap();
        assert_eq!(in_effect(test(), dir.path()), test());
        assert_eq!(vouched_for(dir.path()), Some(test()));
    }

    #[test]
    fn an_unreadable_config_asks_for_the_tld_in_effect() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(asked(None, dir.path()), Tld::default(), "no CA yet");

        jiyu_pki::ca::generate(dir.path(), &["test"]).unwrap();
        assert_eq!(asked(None, dir.path()), test());
        assert_eq!(asked(Some(Tld::LOCALHOST), dir.path()), Tld::LOCALHOST);
        assert_eq!(asked(Some(test()), dir.path()), test());
    }

    #[test]
    fn a_ca_from_before_the_record_is_taken_for_localhost() {
        let dir = tempfile::tempdir().unwrap();
        jiyu_pki::ca::generate(dir.path(), &["localhost"]).unwrap();
        std::fs::remove_file(dir.path().join("permitted")).unwrap();
        assert_eq!(in_effect(test(), dir.path()), Tld::LOCALHOST);
        assert!(covers(dir.path(), Tld::LOCALHOST));
    }
}
