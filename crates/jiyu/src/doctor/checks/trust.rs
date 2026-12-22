use crate::doctor::{Finding, Fix, State};

pub(super) fn trust_finding(
    trusted: bool,
    narrow: bool,
    supported: bool,
    root: &std::path::Path,
    state: State,
) -> Finding {
    let detail = match (trusted, narrow) {
        (true, true) => "the System keychain trusts jiyu's root CA".to_owned(),
        (true, false) => "the System keychain trusts jiyu's root CA, which was made by an older \
                          jiyu and can vouch for .local names as well; `jiyu trust --renew` \
                          makes one that cannot"
            .to_owned(),
        (false, _) if !supported => format!(
            "this OS has no trust store jiyu can register with; browsers and curl warn about \
             jiyu's certificates, and {} is the root to take to the clients that need it",
            root.display()
        ),
        (false, _) if state == State::Declined => {
            "browsers and curl warn about jiyu's certificates, as you chose".to_owned()
        }
        (false, _) => format!(
            "browsers and curl warn about jiyu's certificates\n{}",
            crate::ca::manual_steps(root)
        ),
    };
    Finding {
        title: "Trust",
        state,
        detail,
        fix: (!trusted && supported).then_some(Fix::Trust),
    }
}

/// No fix to offer: registering is what the setting asks jiyu not to do
/// (ADR 0029).
pub(super) fn turned_off_trust_finding() -> Finding {
    Finding {
        title: "Trust",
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
        let finding = trust_finding(false, true, true, root, State::Failing);
        assert!(finding.detail.contains("/data/ca/root.pem"), "{}", finding.detail);
        assert!(finding.detail.contains("add-trusted-cert"), "{}", finding.detail);
        assert!(finding.detail.contains("Keychain Access"), "{}", finding.detail);
        assert_eq!(finding.fix, Some(Fix::Trust));

        // A root the OS trusts has nothing to hand over.
        let ok = trust_finding(true, true, true, root, State::Ok);
        assert_eq!(ok.detail, "the System keychain trusts jiyu's root CA");
        assert_eq!(ok.fix, None);
    }

    #[test]
    fn a_trust_the_user_turned_down_is_shown_without_the_steps_to_undo_it() {
        // `jiyu init` and `jiyu untrust` both end here, so the line names
        // neither (requirements: 縮退と修復).
        let root = std::path::Path::new("/data/ca/root.pem");
        let finding = trust_finding(false, true, true, root, State::Declined);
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
        let finding = trust_finding(false, true, false, root, State::Failing);
        assert_eq!(finding.fix, None);
        assert!(!finding.detail.contains("sudo"), "{}", finding.detail);
        assert!(finding.detail.contains("no trust store"), "{}", finding.detail);
        assert!(finding.detail.contains("/data/ca/root.pem"), "{}", finding.detail);
    }
}
