use crate::doctor::{Finding, Fix, State};
use jiyu_core::health::Item;

pub(super) fn trust_finding(
    trusted: bool,
    wider: Option<&str>,
    refused: Option<&str>,
    supported: bool,
    root: &std::path::Path,
    state: State,
) -> Finding {
    let detail = match (trusted, wider, refused) {
        (true, None, _) => "the System keychain trusts jiyu's root CA".to_owned(),
        (true, Some(scope), _) => format!(
            "the System keychain trusts jiyu's root CA, which can vouch for {scope} rather than \
             only jiyu's own names; `jiyu trust --renew` makes one that cannot"
        ),
        (false, _, _) if !supported => format!(
            "this OS has no trust store jiyu can register with; browsers and curl warn about \
             jiyu's certificates, and {} is the root to take to the clients that need it",
            root.display()
        ),
        (false, _, _) if state == State::Declined => {
            "browsers and curl warn about jiyu's certificates, as you chose".to_owned()
        }
        (false, _, Some(reason)) => format!(
            "browsers and curl warn about jiyu's certificates, and jiyu will not trust the root CA \
             on disk: {reason}; `jiyu trust --renew` makes a new CA in {} that vouches only for \
             jiyu's own names, and trusts it",
            root.parent().unwrap_or(root).display()
        ),
        (false, _, None) => format!(
            "browsers and curl warn about jiyu's certificates\n{}",
            crate::ca::manual_steps(root)
        ),
    };
    Finding {
        title: Item::Trust.title(),
        state,
        detail,
        fix: (!trusted && supported && refused.is_none()).then_some(Fix::Trust),
    }
}

pub(super) fn refusal(ca_dir: &std::path::Path, tld: crate::tld::Tld, trusted: bool) -> Option<String> {
    if trusted || !jiyu_pki::ca::exists(ca_dir) {
        return None;
    }
    crate::ca::checked(ca_dir, tld)
        .err()
        .map(|refused| match refused {
            crate::ca::Trusted::Rejected(reason) => reason,
            other => other.said(),
        })
}

pub(super) fn wider_scope(ca_dir: &std::path::Path, tld: crate::tld::Tld) -> Option<String> {
    if !jiyu_pki::ca::exists(ca_dir) || jiyu_pki::ca::permits_only(ca_dir, &[tld.as_str()]) {
        return None;
    }
    Some(jiyu_pki::root::scope(ca_dir).map_or_else(
        || "names jiyu cannot read from the certificate".to_owned(),
        |scope| scope.said(),
    ))
}

pub(super) fn turned_off_trust_finding() -> Finding {
    Finding {
        title: Item::Trust.title(),
        state: State::Declined,
        detail: "not registered, as `trust = false` in the config asks; browsers and curl warn \
                 about jiyu's certificates"
            .to_owned(),
        fix: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_untrusted_root_says_how_to_trust_it_by_hand() {
        let root = std::path::Path::new("/data/ca/root.pem");
        let finding = trust_finding(false, None, None, true, root, State::Failing);
        assert!(finding.detail.contains("/data/ca/root.pem"), "{}", finding.detail);
        assert!(finding.detail.contains("add-trusted-cert"), "{}", finding.detail);
        assert!(finding.detail.contains("Keychain Access"), "{}", finding.detail);
        assert_eq!(finding.fix, Some(Fix::Trust));

        let ok = trust_finding(true, None, None, true, root, State::Ok);
        assert_eq!(ok.detail, "the System keychain trusts jiyu's root CA");
        assert_eq!(ok.fix, None);
    }

    #[test]
    fn a_trust_the_user_turned_down_is_shown_without_the_steps_to_undo_it() {
        let root = std::path::Path::new("/data/ca/root.pem");
        let finding = trust_finding(false, None, None, true, root, State::Declined);
        assert!(finding.detail.contains("warn"), "{}", finding.detail);
        assert!(!finding.detail.contains("add-trusted-cert"), "{}", finding.detail);
        assert!(!finding.detail.contains("Keychain Access"), "{}", finding.detail);
        let said = crate::doctor::report(&[finding]);
        assert!(said.contains("you turned this down"), "{said}");
        assert!(!said.contains("jiyu init"), "{said}");
    }

    #[test]
    fn the_setting_not_to_register_is_shown_without_offering_to_register() {
        let finding = turned_off_trust_finding();
        assert!(finding.detail.contains("trust = false"), "{}", finding.detail);
        let said = crate::doctor::report(&[finding]);
        assert!(said.starts_with("- Trust"), "{said}");
        assert!(!said.contains("--fix"), "{said}");
        assert!(!said.contains("sudo"), "{said}");
    }

    #[test]
    fn an_os_without_a_trust_store_is_offered_no_fix() {
        let root = std::path::Path::new("/data/ca/root.pem");
        let finding = trust_finding(false, None, None, false, root, State::Failing);
        assert_eq!(finding.fix, None);
        assert!(!finding.detail.contains("sudo"), "{}", finding.detail);
        assert!(finding.detail.contains("no trust store"), "{}", finding.detail);
        assert!(finding.detail.contains("/data/ca/root.pem"), "{}", finding.detail);

        let unfixable = trust_finding(false, None, None, false, root, State::Declined);
        let said = crate::doctor::report(&[unfixable]);
        assert!(said.starts_with("- Trust"), "{said}");
        assert!(said.contains("no trust store"), "{said}");
        assert!(!said.contains("turned this down"), "{said}");
    }

    #[test]
    fn the_scope_reported_is_the_one_the_certificate_carries() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(wider_scope(dir.path(), crate::tld::Tld::LOCALHOST), None);
        jiyu_pki::ca::generate(dir.path(), &["localhost", "test"]).unwrap();
        std::fs::write(
            dir.path().join("permitted"),
            "dns:localhost\nip:127.0.0.1/32\nip:::1/128\n",
        )
        .unwrap();
        let wider =
            wider_scope(dir.path(), crate::tld::Tld::LOCALHOST).expect("a root wider than .localhost");
        assert_eq!(
            wider,
            "names under .localhost and .test and for the loopback addresses"
        );

        let root = std::path::Path::new("/data/ca/root.pem");
        let finding = trust_finding(true, Some(&wider), None, true, root, State::Ok);
        assert!(finding.detail.contains(".test"), "{}", finding.detail);
        assert!(
            finding.detail.contains("jiyu trust --renew"),
            "{}",
            finding.detail
        );

        jiyu_pki::ca::renew(dir.path(), &["localhost"]).unwrap();
        assert_eq!(wider_scope(dir.path(), crate::tld::Tld::LOCALHOST), None);
    }

    #[test]
    fn a_root_jiyu_will_not_trust_is_handed_over_neither_by_hand_nor_as_a_fix() {
        let root = std::path::Path::new("/data/ca/root.pem");
        let reason = "the root can vouch for every name, not only for names under .localhost";
        let finding = trust_finding(false, None, Some(reason), true, root, State::Failing);
        assert!(finding.detail.contains(reason), "{}", finding.detail);
        assert!(
            finding.detail.contains("jiyu trust --renew"),
            "{}",
            finding.detail
        );
        assert!(finding.detail.contains("/data/ca"), "{}", finding.detail);
        assert!(!finding.detail.contains("add-trusted-cert"), "{}", finding.detail);
        assert!(!finding.detail.contains("Keychain Access"), "{}", finding.detail);
        assert_eq!(finding.fix, None);
    }

    #[test]
    fn the_refusal_is_the_question_jiyu_trust_asks() {
        let dir = tempfile::tempdir().unwrap();
        let tld = crate::tld::Tld::LOCALHOST;
        assert_eq!(refusal(dir.path(), tld, false), None);

        jiyu_pki::ca::generate(dir.path(), &["localhost"]).unwrap();
        assert_eq!(refusal(dir.path(), tld, false), None);

        jiyu_pki::ca::renew(dir.path(), &["localhost", "test"]).unwrap();
        let refused = refusal(dir.path(), tld, false).expect("a root wider than .localhost");
        assert!(refused.contains(".test"), "{refused}");
        assert_eq!(refusal(dir.path(), tld, true), None);

        jiyu_pki::ca::renew(dir.path(), &["localhost"]).unwrap();
        assert_eq!(refusal(dir.path(), tld, false), None);
    }
}
