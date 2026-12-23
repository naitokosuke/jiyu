//! Which TLD jiyu assigns names under (ADR 0032).
//!
//! The config says which one the user wants, and the CA says which one
//! jiyu can serve: a name outside the CA's name constraints gets a
//! certificate no client accepts. So a TLD written into the config takes
//! effect when `jiyu doctor --fix` makes a CA for it, and until then every
//! part of jiyu goes on with the one the CA vouches for.

use std::path::Path;

pub use jiyu_core::tld::Tld;

/// A config file that cannot be read asks for no TLD, so it means the one
/// in effect rather than the default; `jiyu doctor` names the error on its
/// `Config` line (#836).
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

/// Whether the CA in `ca_dir` can vouch for names under `tld`; true when
/// there is no CA yet, since the one made next is made for it.
pub fn covers(ca_dir: &Path, tld: Tld) -> bool {
    vouched_for(ca_dir).is_none() || vouched(ca_dir).iter().any(|t| t == tld.as_str())
}

/// The TLD jiyu was serving with the CA in `ca_dir`, if there is one.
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

/// A CA made before jiyu recorded its scope was made for `.localhost`, the
/// only TLD jiyu had then.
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
