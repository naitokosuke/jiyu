use jiyu_core::health::Item;
use std::collections::BTreeSet;
use std::net::ToSocketAddrs;

use crate::doctor::{Finding, Fix, State};
use crate::tld::Tld;

/// Whether a name under `tld` resolves to loopback on this machine.
///
/// This asks the question rather than the OS's version, which is the only
/// way to get it right: `*.localhost` is resolved natively by macOS 26 and
/// later and by a Linux with systemd-resolved, by jiyu's own DNS where a
/// resolver file points at it, and by nothing at all elsewhere. A version
/// test would answer for the first case and be wrong the moment anything
/// moves (ADR 0003).
///
/// It goes through `getaddrinfo`, which is what Safari, curl, and every
/// SSR runtime use; the browsers that resolve `.localhost` in their own
/// code are not asked and do not need to be.
pub fn resolves(tld: &str) -> bool {
    let resolved: Vec<_> = (format!("jiyu-doctor.{tld}"), 443)
        .to_socket_addrs()
        .map_or_default(std::iter::Iterator::collect);
    !resolved.is_empty() && resolved.iter().all(|a| a.ip().is_loopback())
}

/// Whether the names jiyu hands out resolve, and what jiyu can do about it
/// when they do not (ADR 0003).
///
/// Where the machine does not resolve them by itself, the way out is a
/// resolver file pointing at jiyu's own DNS, which `--fix` can write. That
/// is a macOS path: `/etc/resolver` is where macOS looks and there is no
/// equivalent elsewhere, so on Linux this line says what would make the
/// names work rather than offering a fix jiyu does not have.
///
/// `assigned` is every name jiyu has given out, when the daemon answered.
pub fn name_resolution(tld: Tld, declined: bool, assigned: Option<&BTreeSet<String>>) -> Finding {
    let ours = jiyu_platform::resolver::points_at(tld.as_str(), crate::daemon::dns::PORT);
    let registered = jiyu_platform::hosts::HostsFile::system()
        .registered()
        .unwrap_or_default();
    let lacking =
        assigned.and_then(|assigned| crate::hosts::lacking(&registered, assigned.iter().map(String::as_str)));
    name_resolution_finding(tld, resolves(tld.as_str()), ours, declined, lacking.as_deref())
}

/// The line itself, given what the machine answers. Split out because the
/// machine jiyu is developed on resolves these names natively, so the
/// failing half of this — the half the whole feature is for — would
/// otherwise be reachable by no test here.
///
/// `jiyu hosts add` is named only where the other two ways have nothing
/// left to offer: on an OS without `/etc/resolver`, and where the user
/// turned the resolver file down (ADR 0003).
pub(super) fn name_resolution_finding(
    tld: Tld,
    resolves: bool,
    ours: bool,
    declined: bool,
    lacking: Option<&[String]>,
) -> Finding {
    let helper = jiyu_platform::resolver::path(tld.as_str());
    if resolves {
        return Finding {
            title: Item::NameResolution.title(),
            state: State::Ok,
            // Two facts rather than one cause: with the file in place the
            // names would also resolve on a machine that does it natively,
            // and which of the two answered is not something this can see.
            detail: if ours {
                format!(
                    "*.{tld} resolves to loopback, and {} sends those names to jiyu's own DNS",
                    helper.display()
                )
            } else {
                format!("*.{tld} resolves to loopback")
            },
            fix: None,
        };
    }
    match lacking {
        Some([]) => {
            return Finding {
                title: Item::NameResolution.title(),
                state: State::Ok,
                detail: format!(
                    "*.{tld} does not resolve to loopback by itself, and {} has every name jiyu \
                     has given out",
                    jiyu_platform::hosts::PATH
                ),
                fix: None,
            };
        }
        Some(lacking) => {
            return Finding {
                title: Item::NameResolution.title(),
                state: State::Failing,
                detail: crate::hosts::lacking_cause(tld, lacking),
                fix: None,
            };
        }
        None => {}
    }
    let lost = format!(
        "*.{tld} does not resolve to loopback; {} cannot reach jiyu's names",
        crate::hosts::left_out(tld)
    );
    if !jiyu_platform::resolver::is_supported() {
        return Finding {
            title: Item::NameResolution.title(),
            state: State::Failing,
            detail: if tld.browsers_resolve() {
                format!(
                    "{lost}. Chrome, Firefox, and Edge resolve them on their own; for the rest, \
                     this OS needs systemd-resolved, or `jiyu hosts add` to write the names into \
                     /etc/hosts"
                )
            } else {
                format!("{lost}. `jiyu hosts add` writes the names into /etc/hosts")
            },
            fix: None,
        };
    }
    // The file is there and the names still do not resolve, which means
    // jiyu's DNS is not answering: the daemon takes it up at its start,
    // and it was started before the file was written, or not at all. Both
    // are mended by the restart `--fix` does anyway.
    let detail = if ours {
        format!(
            "{lost}; {} points at jiyu's DNS, which is not answering, so the daemon has to be \
             started again",
            helper.display()
        )
    } else if declined {
        format!(
            "{lost}; {} would send them to jiyu's own DNS, or `jiyu hosts add` writes the names \
             into /etc/hosts",
            helper.display()
        )
    } else {
        format!("{lost}; {} would send them to jiyu's own DNS", helper.display())
    };
    Finding {
        title: Item::NameResolution.title(),
        state: if declined { State::Declined } else { State::Failing },
        detail,
        fix: Some(Fix::NameResolution),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_machine_that_cannot_resolve_the_names_is_offered_the_resolver_file() {
        let finding = name_resolution_finding(Tld::LOCALHOST, false, false, false, None);
        assert_eq!(finding.state, State::Failing);
        assert!(finding.detail.contains("does not resolve"), "{}", finding.detail);
        if cfg!(target_os = "macos") {
            assert_eq!(finding.fix, Some(Fix::NameResolution));
            assert!(
                finding.detail.contains("/etc/resolver/localhost"),
                "{}",
                finding.detail
            );
            assert!(crate::doctor::report(&[finding]).contains("fix: jiyu doctor --fix"));
        } else {
            // There is no /etc/resolver to write, so the line says what
            // would make the names work rather than offering a fix jiyu
            // does not have.
            assert_eq!(finding.fix, None);
            assert!(finding.detail.contains("systemd-resolved"), "{}", finding.detail);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_resolver_file_with_nothing_answering_is_called_out_as_that() {
        let finding = name_resolution_finding(Tld::LOCALHOST, false, true, false, None);
        assert_eq!(finding.state, State::Failing);
        assert!(finding.detail.contains("not answering"), "{}", finding.detail);
        assert_eq!(finding.fix, Some(Fix::NameResolution));

        // Turned down in `jiyu init`: the user's choice, not a failure,
        // and `--fix` asks before turning it on (requirements: 縮退と修復).
        let declined = name_resolution_finding(Tld::LOCALHOST, false, false, true, None);
        assert_eq!(declined.state, State::Declined);
        assert!(crate::doctor::report(&[declined]).contains("you turned this down"));
    }

    #[test]
    fn a_working_machine_says_whether_jiyu_is_what_makes_it_work() {
        let native = name_resolution_finding(Tld::LOCALHOST, true, false, false, None);
        assert_eq!(native.state, State::Ok);
        assert_eq!(native.fix, None);
        assert!(!native.detail.contains("/etc/resolver"), "{}", native.detail);

        let through_jiyu = name_resolution_finding(Tld::LOCALHOST, true, true, false, None);
        assert_eq!(through_jiyu.state, State::Ok);
        assert!(
            through_jiyu.detail.contains("jiyu's own DNS"),
            "{}",
            through_jiyu.detail
        );
    }

    #[test]
    fn the_hosts_file_is_named_only_where_the_other_ways_have_failed() {
        let hosts = "`jiyu hosts add`";

        // Names that resolve, or, where there is /etc/resolver, a resolver
        // file still to write or to wake.
        let supported = jiyu_platform::resolver::is_supported();
        for (resolves, ours) in [(true, false), (true, true), (false, true), (false, false)] {
            let finding = name_resolution_finding(Tld::LOCALHOST, resolves, ours, false, None);
            assert_eq!(
                finding.detail.contains(hosts),
                !resolves && !supported,
                "{}",
                finding.detail
            );
        }

        // The resolver file turned down: what is left is the hosts file.
        let declined = name_resolution_finding(Tld::LOCALHOST, false, false, true, None);
        assert!(declined.detail.contains(hosts), "{}", declined.detail);

        // jiyu's lines are there and hold every name.
        let covered = name_resolution_finding(Tld::LOCALHOST, false, false, true, Some(&[]));
        assert_eq!(covered.state, State::Ok);
        assert!(covered.detail.contains("/etc/hosts"), "{}", covered.detail);

        // A name given out since the last `jiyu hosts add`.
        let lacking = ["new.shop.localhost".to_owned()];
        let behind = name_resolution_finding(Tld::LOCALHOST, false, false, false, Some(&lacking));
        assert_eq!(behind.state, State::Failing);
        assert!(behind.detail.contains("new.shop.localhost"), "{}", behind.detail);
        assert!(behind.detail.contains(hosts), "{}", behind.detail);
    }
}
