//! The names a URL is shared under on the local network (ADR 0012).
//!
//! `api.main.shop.localhost` is shared as `api-main-shop.local`: one label,
//! since that is the form every mDNS implementation answers for. Joining
//! the labels can make two hosts one name, and another machine on the
//! network can already hold a name; both are settled the way the URLs
//! themselves are (ADR 0017), with a suffix on the label.

use std::collections::{BTreeMap, BTreeSet};

use crate::label;
use crate::routes::Routes;

pub const TLD: &str = "local";

/// The shared name of every one of `hosts` (names under `tld`).
///
/// A host keeps the name `previous` gave it unless the network `refused`
/// it, so that a name another device has open does not move because a new
/// host joined the table. The rest take, in order, the first name nothing
/// holds.
pub fn assign(
    previous: &BTreeMap<String, String>,
    hosts: &BTreeSet<String>,
    tld: &str,
    refused: &BTreeSet<String>,
) -> BTreeMap<String, String> {
    let mut names = BTreeMap::new();
    let mut taken: BTreeSet<String> = refused.clone();
    for host in hosts {
        if let Some(name) = previous.get(host)
            && !taken.contains(name)
        {
            taken.insert(name.clone());
            names.insert(host.clone(), name.clone());
        }
    }
    for host in hosts {
        if names.contains_key(host) {
            continue;
        }
        let base = joined(host, tld);
        // One candidate more than there are names taken, so one is free.
        let candidates = u32::try_from(taken.len() + 1).unwrap_or(u32::MAX);
        let name = (1..=candidates)
            .map(|n| candidate(&base, n))
            .find(|name| !taken.contains(name))
            .expect("more candidates than names taken");
        taken.insert(name.clone());
        names.insert(host.clone(), name);
    }
    names
}

fn candidate(base: &str, n: u32) -> String {
    let mut name = if n == 1 {
        base.to_owned()
    } else {
        label::with_suffix(base, n)
    };
    name.push('.');
    name.push_str(TLD);
    name
}

fn joined(host: &str, tld: &str) -> String {
    let labels = host
        .strip_suffix(tld)
        .and_then(|rest| rest.strip_suffix('.'))
        .unwrap_or(host);
    label::normalize(&labels.replace('.', "-"))
}

/// The same routes under their shared names. A host without one is not
/// shared.
pub fn routes(routes: &Routes, names: &BTreeMap<String, String>) -> Routes {
    names
        .iter()
        .filter_map(|(host, name)| Some((name.clone(), routes.get(host)?)))
        .collect()
}

/// From each shared name to the name it shares, which is the `Host` its
/// dev server is sent: a dev server's host check already lets jiyu's own
/// names through, and has never heard of the shared ones (ADR 0034).
pub fn upstream_hosts(names: &BTreeMap<String, String>) -> std::collections::HashMap<String, String> {
    names
        .iter()
        .map(|(host, name)| (name.clone(), host.clone()))
        .collect()
}

#[cfg(kani)]
mod verification {
    use super::*;
    use crate::name::verification::{any_text, is_name_under};
    use crate::tld;

    fn is_one_label_under_local(name: &str) -> bool {
        is_name_under(name, TLD) && name.bytes().filter(|b| *b == b'.').count() == 1
    }

    fn any_n() -> u32 {
        let n: u32 = kani::any();
        kani::assume(n >= 1 && n < SUFFIX);
        n
    }

    const RAW: usize = 2;

    const SUFFIX: u32 = 1000;

    #[kani::proof]
    #[kani::unwind(64)]
    fn a_shared_name_is_one_label_under_local() {
        let tld = tld::verification::any_tld();
        let mut host = any_text::<RAW>();
        host.push('.');
        host.push_str(tld.as_str());

        let name = candidate(&joined(&host, tld.as_str()), any_n());

        assert!(is_one_label_under_local(&name));
    }

    #[kani::proof]
    #[kani::unwind(80)]
    fn a_shared_name_is_cut_to_one_label() {
        let tld = tld::Tld::LOCALHOST;
        let mut host = "a".repeat(label::MAX_LABEL_LEN - 1);
        host.push_str(".b.");
        host.push_str(tld.as_str());

        let name = candidate(&joined(&host, tld.as_str()), any_n());

        assert!(is_one_label_under_local(&name));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hosts(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    fn fresh(names: &[&str]) -> BTreeMap<String, String> {
        assign(&BTreeMap::new(), &hosts(names), "localhost", &BTreeSet::new())
    }

    #[test]
    fn the_labels_are_joined_into_one() {
        let names = fresh(&[
            "fix-cart.shop.localhost",
            "api.main.shop.localhost",
            "site.localhost",
        ]);
        assert_eq!(names["fix-cart.shop.localhost"], "fix-cart-shop.local");
        assert_eq!(names["api.main.shop.localhost"], "api-main-shop.local");
        assert_eq!(names["site.localhost"], "site.local");
    }

    #[test]
    fn a_joined_name_longer_than_a_label_is_cut_to_one() {
        let long = format!("{}.{}.localhost", "a".repeat(40), "b".repeat(40));
        let name = &fresh(&[&long])[&long];
        let label = name.strip_suffix(".local").unwrap();
        assert_eq!(label.len(), label::MAX_LABEL_LEN);
        assert!(!label.ends_with('-'));
    }

    #[test]
    fn two_hosts_that_join_into_one_name_get_two() {
        let names = fresh(&["a-b.c.localhost", "a.b-c.localhost"]);
        assert_eq!(names["a-b.c.localhost"], "a-b-c.local");
        assert_eq!(names["a.b-c.localhost"], "a-b-c-2.local");
    }

    #[test]
    fn a_name_another_machine_holds_moves_to_the_next_suffix() {
        let first = fresh(&["main.shop.localhost"]);
        let refused = hosts(&["main-shop.local"]);
        let names = assign(&first, &hosts(&["main.shop.localhost"]), "localhost", &refused);
        assert_eq!(names["main.shop.localhost"], "main-shop-2.local");
    }

    #[test]
    fn a_name_given_out_stays_when_a_host_that_sorts_first_arrives() {
        let before = fresh(&["a.b-c.localhost"]);
        assert_eq!(before["a.b-c.localhost"], "a-b-c.local");
        let after = assign(
            &before,
            &hosts(&["a-b.c.localhost", "a.b-c.localhost"]),
            "localhost",
            &BTreeSet::new(),
        );
        assert_eq!(after["a.b-c.localhost"], "a-b-c.local");
        assert_eq!(after["a-b.c.localhost"], "a-b-c-2.local");
    }

    #[test]
    fn no_two_hosts_share_a_name_and_none_takes_a_refused_one() {
        let all = hosts(&[
            "a-b.c.localhost",
            "a.b-c.localhost",
            "a.b.c.localhost",
            "a-b-c.localhost",
        ]);
        let refused = hosts(&["a-b-c.local", "a-b-c-3.local"]);
        let names = assign(&BTreeMap::new(), &all, "localhost", &refused);
        assert_eq!(names.len(), all.len());
        let distinct: BTreeSet<&String> = names.values().collect();
        assert_eq!(distinct.len(), all.len());
        assert!(names.values().all(|name| !refused.contains(name)));
    }

    #[test]
    fn the_shared_routes_are_the_same_routes_under_the_shared_names() {
        let local: Routes = [
            ("main.shop.localhost".to_owned(), crate::routes::Route::Stopped),
            ("old.shop.localhost".to_owned(), crate::routes::Route::Stopped),
        ]
        .into_iter()
        .collect();
        let shared = routes(&local, &fresh(&["main.shop.localhost"]));
        assert_eq!(shared.get("main-shop.local"), Some(crate::routes::Route::Stopped));
        assert_eq!(shared.len(), 1, "a host without a shared name is not shared");
    }
}
