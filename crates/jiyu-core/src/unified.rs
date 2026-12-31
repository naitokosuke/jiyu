use serde::{Deserialize, Serialize};

use crate::proxy::{Outcome, Presented, Record};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UnifiedOrigin {
    pub origin: Option<String>,
    pub route: Route,
    pub paths: Vec<String>,
    pub callbacks: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Route {
    #[default]
    Path,
    Domain,
}

impl UnifiedOrigin {
    pub fn origin(&self) -> Option<&str> {
        self.origin.as_deref().map(|origin| origin.trim_end_matches('/'))
    }

    pub fn applies(&self, path: &str) -> bool {
        self.route == Route::Path
            && self.origin().is_some()
            && self.paths.iter().any(|prefix| covers(path, prefix))
    }
}

pub(crate) fn covers(path: &str, prefix: &str) -> bool {
    prefix.starts_with('/') && under(path, prefix)
}

pub(crate) fn under(path: &str, prefix: &str) -> bool {
    let prefix = prefix.trim_end_matches('/');
    path.strip_prefix(prefix)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

pub fn from_a_page_jiyu_serves(
    origin: Option<&str>,
    referer: Option<&str>,
    sec_fetch_site: Option<&str>,
    serves: impl Fn(&str) -> bool,
) -> bool {
    match crate::proxy::provenance(origin, referer) {
        Some(from) => serves(from),
        None => sec_fetch_site != Some("cross-site"),
    }
}

pub fn present(origin: &str, sent_origin: Option<&str>, sent_referer: Option<&str>) -> Option<Presented> {
    let origin = origin.trim_end_matches('/');
    let record = Record {
        origin: match sent_origin {
            None => Outcome::Added {
                presented: origin.to_owned(),
            },
            Some(sent) => outcome(sent, origin.to_owned()),
        },
        referer: match sent_referer {
            None => Outcome::NotSent,
            Some(sent) => outcome(sent, rebase(sent, origin)),
        },
    };
    Presented::of(record)
}

fn outcome(sent: &str, presented: String) -> Outcome {
    if sent == presented {
        Outcome::Kept(presented)
    } else {
        Outcome::Changed {
            sent: sent.to_owned(),
            presented,
        }
    }
}

fn rebase(url: &str, origin: &str) -> String {
    let rest = url.split_once("://").map_or("", |(_, rest)| rest);
    let path = rest.find('/').map_or("/", |at| &rest[at..]);
    format!("{origin}{path}")
}

pub fn cookie(set_cookie: &str) -> Option<String> {
    let mut parts = set_cookie.split(';');
    let pair = parts.next().unwrap_or_default();
    let mut kept = vec![pair.to_owned()];
    let mut changed = false;
    let mut none = false;
    let mut secure = false;
    for attribute in parts {
        let name = attribute.split('=').next().unwrap_or_default().trim();
        if name.eq_ignore_ascii_case("domain") {
            changed = true;
            continue;
        }
        secure |= name.eq_ignore_ascii_case("secure");
        none |= name.eq_ignore_ascii_case("samesite")
            && attribute
                .split_once('=')
                .is_some_and(|(_, value)| value.trim().eq_ignore_ascii_case("none"));
        kept.push(attribute.to_owned());
    }
    if none && !secure {
        kept.push(" Secure".to_owned());
        changed = true;
    }
    changed.then(|| kept.join(";"))
}

#[cfg(kani)]
pub(crate) mod verification {
    use super::*;

    const TEXTS: [&str; 31] = [
        "", "/", "a", "//", "/a", "a/", "aa", "///", "//a", "/a/", "/aa", "a//", "a/a", "aa/", "aaa", "////",
        "///a", "//a/", "//aa", "/a//", "/a/a", "/aa/", "/aaa", "a///", "a//a", "a/a/", "a/aa", "aa//",
        "aa/a", "aaa/", "aaaa",
    ];

    pub(crate) const PATH: usize = 3;
    pub(crate) const PREFIX: usize = 2;

    pub(crate) fn any_text(longest: usize) -> &'static str {
        let index: usize = kani::any();
        kani::assume(index < (2 << longest) - 1);
        TEXTS[index]
    }

    pub(crate) fn trimmed(prefix: &[u8]) -> &[u8] {
        let mut end = prefix.len();
        while end > 0 && prefix[end - 1] == b'/' {
            end -= 1;
        }
        &prefix[..end]
    }

    pub(crate) fn covers(path: &[u8], prefix: &[u8]) -> bool {
        path.len() >= prefix.len()
            && &path[..prefix.len()] == prefix
            && (path.len() == prefix.len() || path[prefix.len()] == b'/')
    }

    #[kani::proof]
    #[kani::unwind(5)]
    fn under_matches_whole_segments_only() {
        let path = any_text(PATH);
        let prefix = any_text(PREFIX);

        assert!(under(path, prefix) == covers(path.as_bytes(), trimmed(prefix.as_bytes())));
    }

    #[kani::proof]
    #[kani::unwind(5)]
    fn applies_is_any_prefix_covering_the_path() {
        let path = any_text(PATH);
        let first = any_text(PREFIX);
        let second = any_text(PREFIX);
        let by_path: bool = kani::any();
        let unified = UnifiedOrigin {
            origin: Some("http://o".to_owned()),
            route: if by_path { Route::Path } else { Route::Domain },
            paths: vec![first.to_owned(), second.to_owned()],
            callbacks: Vec::new(),
        };

        let covered = [first, second]
            .iter()
            .any(|prefix| prefix.starts_with('/') && covers(path.as_bytes(), trimmed(prefix.as_bytes())));
        assert!(unified.applies(path) == (by_path && covered));
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::proxy::Header;

    fn unified(paths: &[&str]) -> UnifiedOrigin {
        UnifiedOrigin {
            origin: Some("http://localhost:3000".to_owned()),
            route: Route::Path,
            paths: paths.iter().map(|p| (*p).to_owned()).collect(),
            callbacks: Vec::new(),
        }
    }

    fn presented(sent_origin: Option<&str>, sent_referer: Option<&str>) -> Option<Record> {
        present("http://localhost:3000", sent_origin, sent_referer).map(|p| p.apply(|_, _| {}))
    }

    #[test]
    fn only_the_paths_that_lead_to_the_api_are_converted() {
        let api = unified(&["/api", "/auth/"]);
        for path in ["/api", "/api/cart", "/auth/login", "/auth"] {
            assert!(api.applies(path), "{path}");
        }
        for path in ["/", "/apis", "/cart/api", "/_next/data"] {
            assert!(!api.applies(path), "{path}");
        }
        assert!(unified(&["/"]).applies("/anything"));
        for path in ["/", "/api", "/_next/data"] {
            assert!(
                !unified(&["", "api"]).applies(path),
                "a prefix without its leading slash covers nothing: {path}"
            );
        }
        assert!(
            !unified(&[]).applies("/api"),
            "a project that names no path converts nothing"
        );
    }

    #[test]
    fn the_domain_route_and_an_undeclared_origin_convert_no_path() {
        let domain = UnifiedOrigin {
            route: Route::Domain,
            ..unified(&["/api"])
        };
        assert!(!domain.applies("/api"));
        let undeclared = UnifiedOrigin {
            origin: None,
            ..unified(&["/api"])
        };
        assert!(!undeclared.applies("/api"));
    }

    #[test]
    fn the_origin_is_written_as_a_browser_writes_it() {
        let slash = UnifiedOrigin {
            origin: Some("http://localhost:3000/".to_owned()),
            ..UnifiedOrigin::default()
        };
        assert_eq!(slash.origin(), Some("http://localhost:3000"));
        let record = present(
            "http://localhost:3000/",
            Some("https://main.shop.localhost"),
            None,
        )
        .unwrap()
        .apply(|_, _| {});
        assert_eq!(
            record.of(Header::Origin).presented(),
            Some("http://localhost:3000")
        );
    }

    #[test]
    fn a_same_origin_get_is_given_the_origin_and_its_referer_moves_with_it() {
        assert_eq!(
            presented(None, Some("https://main.shop.localhost/cart?x=1")),
            Some(Record {
                origin: Outcome::Added {
                    presented: "http://localhost:3000".into()
                },
                referer: Outcome::Changed {
                    sent: "https://main.shop.localhost/cart?x=1".into(),
                    presented: "http://localhost:3000/cart?x=1".into(),
                },
            })
        );
        assert_eq!(
            presented(
                Some("https://fix.shop.localhost"),
                Some("https://fix.shop.localhost")
            ),
            Some(Record {
                origin: Outcome::Changed {
                    sent: "https://fix.shop.localhost".into(),
                    presented: "http://localhost:3000".into(),
                },
                referer: Outcome::Changed {
                    sent: "https://fix.shop.localhost".into(),
                    presented: "http://localhost:3000/".into(),
                },
            })
        );
    }

    #[test]
    fn a_request_already_from_the_unified_origin_is_left_alone() {
        assert_eq!(
            presented(Some("http://localhost:3000"), Some("http://localhost:3000/")),
            None
        );
    }

    #[test]
    fn a_request_from_another_site_is_not_converted() {
        let jiyu = |from: &str| from.contains(".shop.localhost");
        assert!(from_a_page_jiyu_serves(
            Some("https://main.shop.localhost"),
            None,
            Some("same-origin"),
            jiyu
        ));
        assert!(from_a_page_jiyu_serves(
            None,
            Some("https://main.shop.localhost/cart"),
            Some("same-origin"),
            jiyu
        ));
        assert!(from_a_page_jiyu_serves(None, None, Some("same-origin"), jiyu));
        assert!(
            from_a_page_jiyu_serves(None, None, Some("none"), jiyu),
            "typed into the address bar"
        );
        assert!(from_a_page_jiyu_serves(None, None, None, jiyu));

        assert!(!from_a_page_jiyu_serves(
            Some("https://evil.example.com"),
            Some("https://main.shop.localhost/"),
            Some("cross-site"),
            jiyu
        ));
        assert!(!from_a_page_jiyu_serves(
            None,
            Some("https://evil.example.com/"),
            Some("cross-site"),
            jiyu
        ));
        assert!(!from_a_page_jiyu_serves(None, None, Some("cross-site"), jiyu));
        assert!(!from_a_page_jiyu_serves(Some("null"), None, None, jiyu));
    }

    #[test]
    fn a_cookie_for_the_api_s_domain_becomes_the_worktree_s() {
        assert_eq!(
            cookie("sid=1; Domain=.example.com; Path=/; HttpOnly"),
            Some("sid=1; Path=/; HttpOnly".to_owned())
        );
        assert_eq!(
            cookie("sid=1; domain=localhost; SameSite=None"),
            Some("sid=1; SameSite=None; Secure".to_owned())
        );
        assert_eq!(cookie("sid=1; Path=/; SameSite=Lax"), None);
        assert_eq!(cookie("sid=1; SameSite=None; Secure"), None);
        assert_eq!(cookie("sid=a=b"), None, "the value is the API's, = and all");
    }

    fn header_value() -> impl Strategy<Value = String> {
        "[ -~]{0,40}"
    }

    fn attribute() -> impl Strategy<Value = String> {
        prop_oneof![
            Just(" Domain=.example.com".to_owned()),
            Just(" domain=localhost".to_owned()),
            Just(" Secure".to_owned()),
            Just(" SameSite=None".to_owned()),
            Just(" samesite = none".to_owned()),
            Just(" SameSite=Lax".to_owned()),
            Just(" Path=/".to_owned()),
            Just(" HttpOnly".to_owned()),
            "[ a-zA-Z0-9=]{0,12}",
        ]
    }

    fn set_cookie() -> impl Strategy<Value = String> {
        (
            "[a-z]{0,6}=[a-z0-9=]{0,6}",
            proptest::collection::vec(attribute(), 0..6),
        )
            .prop_map(|(pair, attributes)| {
                std::iter::once(pair)
                    .chain(attributes)
                    .collect::<Vec<_>>()
                    .join(";")
            })
    }

    fn attributes(cookie: &str) -> Vec<(String, String)> {
        cookie
            .split(';')
            .skip(1)
            .map(|attribute| {
                let (name, value) = attribute.split_once('=').unwrap_or((attribute, ""));
                (
                    name.trim().to_ascii_lowercase(),
                    value.trim().to_ascii_lowercase(),
                )
            })
            .collect()
    }

    proptest! {
        #[test]
        fn the_api_is_always_shown_the_unified_origin_and_never_a_referer_it_was_not(
            origin in proptest::option::of(header_value()),
            referer in proptest::option::of(header_value()),
        ) {
            let record = presented(origin.as_deref(), referer.as_deref()).unwrap_or(Record {
                origin: Outcome::Kept("http://localhost:3000".into()),
                referer: referer.clone().map_or(Outcome::NotSent, Outcome::Kept),
            });
            let shown_origin = match &record.origin {
                Outcome::Kept(kept) => Some(kept.as_str()),
                other => other.presented(),
            };
            prop_assert_eq!(shown_origin, Some("http://localhost:3000"));
            match (&referer, &record.referer) {
                (None, Outcome::NotSent) => {}
                (Some(sent), Outcome::Kept(kept)) => prop_assert_eq!(sent, kept),
                (Some(_), Outcome::Changed { presented, .. }) => {
                    prop_assert!(presented.starts_with("http://localhost:3000/"), "{}", presented);
                }
                (sent, outcome) => prop_assert!(false, "{:?} became {:?}", sent, outcome),
            }
        }

        #[test]
        fn a_converted_cookie_names_no_domain_and_keeps_the_rest(raw in set_cookie()) {
            let converted = cookie(&raw).unwrap_or_else(|| raw.clone());
            prop_assert_eq!(converted.split(';').next(), raw.split(';').next(), "the name and value");
            let before = attributes(&raw);
            let after = attributes(&converted);
            prop_assert!(after.iter().all(|(name, _)| name != "domain"), "{}", converted);
            let without_domain: Vec<_> = before.iter().filter(|(name, _)| name != "domain").collect();
            prop_assert_eq!(after.iter().take(without_domain.len()).collect::<Vec<_>>(), without_domain);
            if after.iter().any(|(name, value)| name == "samesite" && value == "none") {
                prop_assert!(after.iter().any(|(name, _)| name == "secure"), "{}", converted);
            }
            prop_assert_eq!(cookie(&converted), None, "converting twice changes nothing more");
        }
    }
}
