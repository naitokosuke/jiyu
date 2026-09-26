//! Pinning the `Origin` a project's dev servers present to their upstream.
//!
//! A dev API that only accepts one origin rejects requests from
//! `https://<branch>.<project>.localhost`, because that is not the origin it
//! was told to expect. Where the API cannot be changed, jiyu presents the
//! origin it wants and puts the browser's own origin back in the answer, so
//! that CORS still works in the browser.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// What a project's requests present to their upstream.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rewrite {
    /// The `Origin` to send instead of the browser's own.
    pub origin: Option<String>,
    /// The `Referer` to send instead of the browser's own, for an API that
    /// checks that too.
    pub referer: Option<String>,
    /// Anything else the user wrote in this table, so that a misspelled
    /// `origin` is named rather than taking the rest of the config file
    /// down with it ([`crate::unknown`]).
    #[serde(flatten)]
    pub unknown: crate::unknown::Unknown,
}

impl Rewrite {
    pub fn is_empty(&self) -> bool {
        self.origin.is_none() && self.referer.is_none()
    }
}

/// Every project's rewrite, by project name — the last label of the host
/// before the TLD, which is the repository name (ADR 0017).
///
/// One entry covers every worktree of the project: `shop` matches
/// `shop.localhost`, `fix-cart.shop.localhost`, and
/// `api.fix-cart.shop.localhost` alike.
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

    /// The rewrite for `host`, which may carry a port.
    pub fn for_host(&self, host: &str) -> Option<&Rewrite> {
        if self.by_project.is_empty() {
            return None;
        }
        self.by_project.get(project_of(host)?)
    }
}

/// The project a host belongs to: the label before the TLD.
fn project_of(host: &str) -> Option<&str> {
    let host = host.split(':').next()?;
    let mut labels = host.rsplit('.');
    let _tld = labels.next()?;
    labels.next().filter(|label| !label.is_empty())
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
        // An entry that says nothing is not an entry.
        assert_eq!(rewrites.for_host("blog.localhost"), None);
    }

    /// Whether any project pins an origin at all is what the proxy reads
    /// before it looks at a request's headers, and what `jiyu doctor` says
    /// on its `Origin` line. A table whose only entries say nothing is as
    /// good as no table: `Rewrites::new` drops them.
    #[test]
    fn a_table_is_empty_when_no_project_pins_anything() {
        assert!(Rewrites::default().is_empty());
        assert!(
            Rewrites::new(BTreeMap::from([("blog".to_owned(), Rewrite::default())])).is_empty(),
            "an entry that says nothing is not an entry"
        );
        assert!(!rewrites().is_empty());
    }
}
