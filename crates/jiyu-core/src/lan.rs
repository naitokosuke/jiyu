use std::collections::{BTreeMap, BTreeSet};

use crate::label;
use crate::routes::Routes;

pub const TLD: &str = "local";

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
        let candidates = u32::try_from(taken.len() + 1).unwrap_or(u32::MAX);
        let name = (1..=candidates)
            .map(|n| {
                let label = if n == 1 {
                    base.clone()
                } else {
                    label::with_suffix(&base, n)
                };
                format!("{label}.{TLD}")
            })
            .find(|name| !taken.contains(name))
            .expect("more candidates than names taken");
        taken.insert(name.clone());
        names.insert(host.clone(), name);
    }
    names
}

fn joined(host: &str, tld: &str) -> String {
    let labels = host
        .strip_suffix(tld)
        .and_then(|rest| rest.strip_suffix('.'))
        .unwrap_or(host);
    label::normalize(&labels.replace('.', "-"))
}

pub fn routes(routes: &Routes, names: &BTreeMap<String, String>) -> Routes {
    names
        .iter()
        .filter_map(|(host, name)| Some((name.clone(), routes.get(host)?)))
        .collect()
}

pub fn upstream_hosts(names: &BTreeMap<String, String>) -> std::collections::HashMap<String, String> {
    names
        .iter()
        .map(|(host, name)| (name.clone(), host.clone()))
        .collect()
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
    fn a_long_name_ending_in_its_own_suffix_still_gets_a_second_name() {
        let base = format!("{}-2", "a".repeat(61));
        let first = format!("{base}.localhost");
        let second = format!("{}.2.localhost", "a".repeat(61));
        let names = fresh(&[&first, &second]);
        let given: BTreeSet<&String> = names.values().collect();
        assert_eq!(given.len(), 2, "{names:?}");
        assert!(given.contains(&format!("{base}.local")));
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
