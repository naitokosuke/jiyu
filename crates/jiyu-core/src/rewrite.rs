use std::borrow::Borrow;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rewrite {
    pub origin: Option<String>,
    pub referer: Option<String>,
    #[serde(flatten)]
    pub unknown: crate::unknown::Unknown,
}

impl Rewrite {
    pub fn is_empty(&self) -> bool {
        self.origin.is_none() && self.referer.is_none()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rewrites {
    by_project: BTreeMap<String, Rewrite>,
}

impl Rewrites {
    pub fn new(by_project: BTreeMap<String, Rewrite>) -> Self {
        Self {
            by_project: by_project.into_iter().filter(|(_, r)| !r.is_empty()).collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.by_project.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &Rewrite)> {
        self.by_project
            .iter()
            .map(|(name, rewrite)| (name.as_str(), rewrite))
    }

    pub fn for_host(&self, host: &str) -> Option<&Rewrite> {
        if self.by_project.is_empty() {
            return None;
        }
        self.by_project.get(project_of(host)?)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Approved {
    pub rewrites: BTreeMap<String, Rewrite>,
    pub allow_cors: Vec<String>,
    pub forwards: BTreeMap<String, String>,
}

impl Approved {
    pub fn is_empty(&self) -> bool {
        self.rewrites.values().all(Rewrite::is_empty)
            && self.allow_cors.is_empty()
            && self.forwards.is_empty()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ApprovedByHost {
    by_host: BTreeMap<String, Approved>,
}

impl ApprovedByHost {
    pub fn new(by_host: BTreeMap<String, Approved>) -> Self {
        Self {
            by_host: by_host.into_iter().filter(|(_, a)| !a.is_empty()).collect(),
        }
    }

    pub fn rewrite_for(&self, host: &str, api: &str) -> Option<&Rewrite> {
        self.by_host
            .get(host)?
            .rewrites
            .get(api)
            .filter(|rewrite| !rewrite.is_empty())
    }

    pub fn forward(&self, host: &str, path_and_query: &str) -> Option<crate::forward::Forward<'_>> {
        with_own_config(&self.by_host, host, |approved| {
            crate::forward::target(&approved.forwards, path_and_query)
        })
    }

    pub fn allows_cors(&self, host: &str, api: &str) -> bool {
        self.by_host
            .get(host)
            .is_some_and(|approved| approved.allow_cors.iter().any(|allowed| allowed == api))
    }
}

fn with_own_config<'a, K, Q, V, T>(
    by_host: &'a BTreeMap<K, V>,
    host: &Q,
    then: impl FnOnce(&'a V) -> Option<T>,
) -> Option<T>
where
    K: Borrow<Q> + Ord,
    Q: Ord + ?Sized,
{
    then(by_host.get(host)?)
}

pub fn project_of(host: &str) -> Option<&str> {
    let host = host.split(':').next()?;
    let mut labels = host.rsplit('.');
    let _tld = labels.next()?;
    labels.next().filter(|label| !label.is_empty())
}

#[cfg(kani)]
mod verification {
    use super::*;

    const HOSTS: [u8; 3] = [1, 2, 3];

    #[kani::proof]
    fn a_name_is_handed_only_its_own_config() {
        let configs: [u8; 2] = kani::any();
        let mut by_host = BTreeMap::new();
        for (host, config) in HOSTS.iter().zip(configs) {
            by_host.insert(*host, config);
        }
        let asked: usize = kani::any();
        kani::assume(asked < HOSTS.len());
        let mut handed = None;

        let sent = with_own_config(&by_host, &HOSTS[asked], |config| {
            handed = Some(*config);
            Some(*config)
        });

        assert!(handed == configs.get(asked).copied());
        assert!(sent == handed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rewrites() -> Rewrites {
        Rewrites::new(BTreeMap::from([
            (
                "shop".to_owned(),
                Rewrite {
                    origin: Some("http://localhost:1111".to_owned()),
                    referer: None,
                    ..Default::default()
                },
            ),
            ("blog".to_owned(), Rewrite::default()),
        ]))
    }

    #[test]
    fn one_entry_covers_every_worktree_of_the_project() {
        let rewrites = rewrites();
        for host in [
            "shop.localhost",
            "fix-cart.shop.localhost",
            "api.fix-cart.shop.localhost",
            "shop.localhost:8443",
        ] {
            assert_eq!(
                rewrites.for_host(host).and_then(|r| r.origin.as_deref()),
                Some("http://localhost:1111"),
                "{host}"
            );
        }
    }

    #[test]
    fn another_project_and_a_bare_name_get_nothing() {
        let rewrites = rewrites();
        assert_eq!(rewrites.for_host("other.localhost"), None);
        assert_eq!(rewrites.for_host("localhost"), None);
        assert_eq!(rewrites.for_host(""), None);
        assert_eq!(rewrites.for_host("blog.localhost"), None);
    }

    #[test]
    fn a_table_is_empty_when_no_project_pins_anything() {
        assert!(Rewrites::default().is_empty());
        assert!(
            Rewrites::new(BTreeMap::from([("blog".to_owned(), Rewrite::default())])).is_empty(),
            "an entry that says nothing is not an entry"
        );
        assert!(!rewrites().is_empty());
    }

    #[test]
    fn an_approved_setting_is_for_its_name_and_its_api_only() {
        let approved = ApprovedByHost::new(BTreeMap::from([
            (
                "api.main.shop.localhost".to_owned(),
                Approved {
                    rewrites: BTreeMap::from([(
                        "api".to_owned(),
                        Rewrite {
                            origin: Some("http://localhost:3000".to_owned()),
                            ..Rewrite::default()
                        },
                    )]),
                    allow_cors: vec!["api".to_owned()],
                    forwards: BTreeMap::new(),
                },
            ),
            (
                "main.shop.localhost".to_owned(),
                Approved {
                    rewrites: BTreeMap::from([("/api".to_owned(), Rewrite::default())]),
                    allow_cors: Vec::new(),
                    forwards: BTreeMap::new(),
                },
            ),
            (
                "auth.main.shop.localhost".to_owned(),
                Approved {
                    rewrites: BTreeMap::from([(
                        "auth".to_owned(),
                        Rewrite {
                            referer: Some("http://localhost:3000/".to_owned()),
                            ..Rewrite::default()
                        },
                    )]),
                    allow_cors: Vec::new(),
                    forwards: BTreeMap::new(),
                },
            ),
        ]));
        assert!(
            approved.rewrite_for("auth.main.shop.localhost", "auth").is_some(),
            "a rewrite alone is kept"
        );
        let host = "api.main.shop.localhost";
        assert_eq!(
            approved
                .rewrite_for(host, "api")
                .and_then(|r| r.origin.as_deref()),
            Some("http://localhost:3000")
        );
        assert_eq!(approved.rewrite_for(host, "/api"), None);
        assert_eq!(approved.rewrite_for("api.fix-cart.shop.localhost", "api"), None);
        assert!(approved.allows_cors(host, "api"));
        assert!(!approved.allows_cors(host, "/api"));
        assert!(!approved.allows_cors("main.shop.localhost", "api"));
        assert_eq!(
            approved.by_host.keys().collect::<Vec<_>>(),
            ["api.main.shop.localhost", "auth.main.shop.localhost"],
            "a name whose settings say nothing is not kept"
        );
    }

    #[test]
    fn a_forward_alone_is_kept_and_is_for_its_name_only() {
        let approved = ApprovedByHost::new(BTreeMap::from([(
            "main.shop.localhost".to_owned(),
            Approved {
                forwards: BTreeMap::from([("/api".to_owned(), "https://dev-api.example.com".to_owned())]),
                ..Approved::default()
            },
        )]));
        assert_eq!(
            approved.forward("main.shop.localhost", "/api/cart"),
            Some(crate::forward::Forward::To(
                "https://dev-api.example.com/cart".to_owned()
            ))
        );
        assert_eq!(approved.forward("fix-cart.shop.localhost", "/api/cart"), None);
    }
}
