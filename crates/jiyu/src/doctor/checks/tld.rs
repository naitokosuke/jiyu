use crate::doctor::{Finding, Fix, State};
use crate::tld::Tld;

/// Only while the config asks for a TLD the CA cannot vouch for: the
/// switch waits for a new CA, and making one is `--fix`'s (ADR 0032).
pub(super) fn tld_finding(configured: Tld, in_effect: Tld, trusts: bool) -> Option<Finding> {
    if configured == in_effect {
        return None;
    }
    let trusted = if trusts { ", trusts it" } else { "" };
    Some(Finding {
        title: "TLD",
        state: State::Failing,
        detail: format!(
            "the config asks for .{configured}, but jiyu's CA vouches only for .{in_effect}, so \
             every URL still ends in .{in_effect}; `--fix` makes a CA for .{configured}{trusted} \
             and restarts the daemon, and the names jiyu has given out move to .{configured}"
        ),
        fix: Some(Fix::Tld(configured)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doctor::checks::name_resolution::name_resolution_finding;

    #[test]
    fn a_tld_the_ca_cannot_vouch_for_waits_for_the_fix() {
        let test: Tld = "test".parse().unwrap();
        assert_eq!(tld_finding(Tld::LOCALHOST, Tld::LOCALHOST, true), None);

        let pending = tld_finding(test, Tld::LOCALHOST, true).expect("a switch to make");
        assert_eq!(pending.state, State::Failing);
        assert_eq!(pending.fix, Some(Fix::Tld(test)));
        assert!(pending.detail.contains("asks for .test"), "{}", pending.detail);
        assert!(
            pending.detail.contains("still ends in .localhost"),
            "{}",
            pending.detail
        );
        assert!(pending.detail.contains("trusts it"), "{}", pending.detail);

        // Untrusted by the user's choice: the new CA is made, not trusted.
        let untrusted = tld_finding(test, Tld::LOCALHOST, false).expect("a switch to make");
        assert!(!untrusted.detail.contains("trusts it"), "{}", untrusted.detail);

        // Resolution is checked for the TLD asked for, not the one in effect.
        let finding = name_resolution_finding(test, false, false, false, None);
        assert!(finding.detail.starts_with("*.test"), "{}", finding.detail);
        assert!(!finding.detail.contains("Chrome"), "{}", finding.detail);
        if cfg!(target_os = "macos") {
            assert!(
                finding.detail.contains("/etc/resolver/test"),
                "{}",
                finding.detail
            );
        }
    }
}
