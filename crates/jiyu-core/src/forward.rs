//! Where a request goes when the approved project config sends a path of
//! the worktree's names to another upstream, in place of the dev server
//! (ADR 0041).
//!
//! The upstream URL takes the place of the prefix: `"/api" =
//! "https://dev-api.example.com"` sends `/api/cart?x=1` to
//! `https://dev-api.example.com/cart?x=1`, and an upstream that should see
//! `/api` names it in its own path.

use std::collections::BTreeMap;

use crate::unified::under;

/// What the config says for a request whose path a prefix covers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Forward<'a> {
    /// The URL the request goes to.
    To(String),
    /// The upstream as the config writes it, which is not an `http` or
    /// `https` URL with a host and nothing after its path.
    NotAUrl(&'a str),
    Climbs,
}

/// The longest prefix covering the path wins, so `/api/auth` can go
/// elsewhere than the rest of `/api`. A prefix not starting with `/`
/// covers nothing.
pub fn target<'a>(forwards: &'a BTreeMap<String, String>, path_and_query: &str) -> Option<Forward<'a>> {
    let (path, query) = match path_and_query.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (path_and_query, None),
    };
    let pairs = forwards
        .iter()
        .map(|(prefix, upstream)| (prefix.as_str(), upstream.as_str()));
    let (prefix, upstream) = longest(pairs, path)?;
    let Some(base) = base(upstream) else {
        return Some(Forward::NotAUrl(upstream));
    };
    let rest = &path[prefix.len()..];
    if climbs(rest) {
        return Some(Forward::Climbs);
    }
    Some(Forward::To(sent(base, rest, query)))
}

fn climbs(rest: &str) -> bool {
    decoded(rest.as_bytes())
        .split(|&byte| byte == b'/' || byte == b'\\')
        .map(|segment| segment.split(|&byte| byte == b';').next().unwrap_or(segment))
        .any(|name| name == b"." || name == b"..")
}

fn decoded(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text;
    while let Some((&byte, tail)) = rest.split_first() {
        let escaped = match (byte, tail) {
            (b'%', [high, low, ..]) => hex(*high).zip(hex(*low)),
            _ => None,
        };
        if let Some((high, low)) = escaped {
            out.push(16 * high + low);
            rest = &tail[2..];
        } else {
            out.push(byte);
            rest = tail;
        }
    }
    out
}

fn hex(digit: u8) -> Option<u8> {
    char::from(digit)
        .to_digit(16)
        .and_then(|value| u8::try_from(value).ok())
}

fn sent(base: &str, rest: &str, query: Option<&str>) -> String {
    let has_path = base.split_once("://").is_some_and(|(_, rest)| rest.contains('/'));
    let rest = if rest.is_empty() && !has_path { "/" } else { rest };
    let mut url = base.to_owned();
    url.push_str(rest);
    if let Some(query) = query {
        url.push('?');
        url.push_str(query);
    }
    url
}

fn longest<'a>(
    forwards: impl IntoIterator<Item = (&'a str, &'a str)>,
    path: &str,
) -> Option<(&'a str, &'a str)> {
    forwards
        .into_iter()
        .filter(|(prefix, _)| prefix.starts_with('/'))
        .map(|(prefix, upstream)| (prefix.trim_end_matches('/'), upstream))
        .filter(|(prefix, _)| under(path, prefix))
        .max_by_key(|(prefix, _)| prefix.len())
}

/// The upstream without the slash at its end, when it is a URL a request
/// can be sent to.
fn base(upstream: &str) -> Option<&str> {
    let (scheme, rest) = upstream.split_once("://")?;
    let authority = rest.split('/').next().unwrap_or(rest);
    let fits = (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        && !authority.is_empty()
        && !upstream.contains(['?', '#', ' ']);
    fits.then(|| upstream.trim_end_matches('/'))
}

/// The upstream as the log names it: its scheme and authority, without the
/// path, which may be as private as the query.
pub fn origin(url: &str) -> &str {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    &url[..scheme.len() + 3 + authority.len()]
}

#[cfg(kani)]
mod verification {
    use super::*;
    use crate::unified::verification::{PATH, PREFIX, any_text, covers, trimmed};

    fn candidate(path: &[u8], prefix: &str) -> bool {
        prefix.starts_with('/') && covers(path, trimmed(prefix.as_bytes()))
    }

    fn longest_candidate(forwards: &[(&str, &str)], path: &[u8]) -> Option<usize> {
        forwards
            .iter()
            .filter(|(prefix, _)| candidate(path, prefix))
            .map(|(prefix, _)| trimmed(prefix.as_bytes()).len())
            .max()
    }

    #[kani::proof]
    #[kani::unwind(5)]
    #[kani::solver(minisat)]
    fn the_longest_whole_segment_prefix_wins() {
        let forwards = [(any_text(PREFIX), "0"), (any_text(1), "1")];
        let path = any_text(PATH);

        let chosen = longest(forwards, path);
        kani::cover!(chosen.is_some());
        kani::cover!(chosen.is_none());

        let Some(length) = longest_candidate(&forwards, path.as_bytes()) else {
            assert!(chosen.is_none());
            return;
        };
        let (prefix, upstream) = chosen.unwrap();
        let (written, _) = forwards.iter().find(|(_, to)| *to == upstream).unwrap();
        assert!(candidate(path.as_bytes(), written));
        assert!(prefix.as_bytes() == trimmed(written.as_bytes()));
        assert!(prefix.len() == length);
    }

    fn follows(base: &str, with_path: bool) {
        let path = any_text(PATH);
        let cut: usize = kani::any();
        kani::assume(cut <= path.len());
        let rest = &path[cut..];
        let query = if kani::any() { Some(any_text(PREFIX)) } else { None };

        let url = sent(base, rest, query);

        let shown = if rest.is_empty() && !with_path { "/" } else { rest };
        let url = url.as_bytes();
        let (head, after) = url.split_at(base.len());
        assert!(head == base.as_bytes());
        let (middle, end) = after.split_at(shown.len());
        assert!(middle == shown.as_bytes());
        match query {
            Some(query) => {
                assert!(end.len() == query.len() + 1);
                assert!(end[0] == b'?');
                assert!(&end[1..] == query.as_bytes());
            }
            None => assert!(end.is_empty()),
        }
        kani::cover!(rest.is_empty());
        kani::cover!(query.is_some());
    }

    #[kani::proof]
    #[kani::unwind(12)]
    #[kani::solver(minisat)]
    fn the_rest_and_the_query_follow_a_base_with_a_path() {
        follows("http://h/0", true);
    }

    #[kani::proof]
    #[kani::unwind(12)]
    #[kani::solver(minisat)]
    fn the_rest_and_the_query_follow_a_base_without_a_path() {
        follows("http://h", false);
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn forwards(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(prefix, upstream)| ((*prefix).to_owned(), (*upstream).to_owned()))
            .collect()
    }

    fn sent(forwards: &BTreeMap<String, String>, asked: &str) -> Option<String> {
        match target(forwards, asked)? {
            Forward::To(url) => Some(url),
            Forward::NotAUrl(upstream) => panic!("{upstream} is not a URL"),
            Forward::Climbs => panic!("{asked} climbs"),
        }
    }

    #[test]
    fn the_upstream_takes_the_place_of_the_prefix() {
        let api = forwards(&[("/api", "https://dev-api.example.com")]);
        assert_eq!(
            sent(&api, "/api/cart?x=1").as_deref(),
            Some("https://dev-api.example.com/cart?x=1")
        );
        assert_eq!(
            sent(&api, "/api").as_deref(),
            Some("https://dev-api.example.com/")
        );
        assert_eq!(
            sent(&api, "/api?x=1").as_deref(),
            Some("https://dev-api.example.com/?x=1")
        );
        assert_eq!(
            sent(&api, "/api/").as_deref(),
            Some("https://dev-api.example.com/")
        );
        assert_eq!(sent(&api, "/apis").as_deref(), None);
        assert_eq!(sent(&api, "/").as_deref(), None);

        let kept = forwards(&[("/api/", "https://dev-api.example.com/api/")]);
        assert_eq!(
            sent(&kept, "/api/cart").as_deref(),
            Some("https://dev-api.example.com/api/cart"),
            "an upstream that wants the prefix names it"
        );
        assert_eq!(
            sent(&kept, "/api").as_deref(),
            Some("https://dev-api.example.com/api")
        );
    }

    #[test]
    fn an_empty_prefix_covers_nothing_and_a_slash_covers_everything() {
        let empty = forwards(&[("", "https://dev-api.example.com")]);
        for asked in ["/", "/cart", "/api/cart?x=1"] {
            assert_eq!(sent(&empty, asked), None, "{asked}");
        }
        let slash = forwards(&[("/", "https://dev-api.example.com")]);
        assert_eq!(
            sent(&slash, "/cart?x=1").as_deref(),
            Some("https://dev-api.example.com/cart?x=1")
        );
        assert_eq!(sent(&slash, "/").as_deref(), Some("https://dev-api.example.com/"));
    }

    #[test]
    fn the_longest_prefix_wins() {
        let both = forwards(&[
            ("/api", "https://dev-api.example.com"),
            ("/api/auth", "https://auth.example.com/v1"),
        ]);
        assert_eq!(
            sent(&both, "/api/auth/login").as_deref(),
            Some("https://auth.example.com/v1/login")
        );
        assert_eq!(
            sent(&both, "/api/authors").as_deref(),
            Some("https://dev-api.example.com/authors")
        );
        let all = forwards(&[
            ("/", "http://localhost:8080"),
            ("/api", "https://dev-api.example.com"),
        ]);
        assert_eq!(sent(&all, "/").as_deref(), Some("http://localhost:8080/"));
        assert_eq!(sent(&all, "/cart").as_deref(), Some("http://localhost:8080/cart"));
        assert_eq!(
            sent(&all, "/api/cart").as_deref(),
            Some("https://dev-api.example.com/cart")
        );
    }

    #[test]
    fn what_is_not_a_url_says_so_and_a_prefix_without_a_slash_covers_nothing() {
        for upstream in [
            "dev-api.example.com",
            "ftp://dev-api.example.com",
            "https://",
            "https:///api",
            "https://dev-api.example.com/?v=1",
            "https://dev-api.example.com/#top",
        ] {
            let table = forwards(&[("/api", upstream)]);
            assert_eq!(
                target(&table, "/api/cart"),
                Some(Forward::NotAUrl(upstream)),
                "{upstream}"
            );
        }
        let bare = forwards(&[("api", "https://dev-api.example.com")]);
        assert_eq!(sent(&bare, "/api/cart").as_deref(), None);
        assert_eq!(sent(&bare, "api/cart").as_deref(), None);
    }

    #[test]
    fn a_path_that_would_climb_above_the_upstream_s_path_is_not_sent() {
        let api = forwards(&[("/api", "https://dev-api.example.com/v1")]);
        for asked in [
            "/api/..",
            "/api/../admin",
            "/api/cart/../../admin?x=1",
            "/api/./cart",
            "/api/%2e%2e/admin",
            "/api/%2E%2e/admin",
            "/api/.%2e/admin",
            "/api/%2e./admin",
            "/api/%2e",
            "/api/..%2fadmin",
            "/api/..%2Fadmin",
            "/api/..%5cadmin",
            "/api/..\\admin",
            "/api/cart\\..\\..\\admin",
            "/api/..;/admin",
            "/api/%2e%2e%3bx/admin",
        ] {
            assert_eq!(target(&api, asked), Some(Forward::Climbs), "{asked}");
        }
        let slash = forwards(&[("/", "https://dev-api.example.com/v1")]);
        assert_eq!(target(&slash, "/../admin"), Some(Forward::Climbs));
    }

    #[test]
    fn names_with_dots_in_them_are_sent() {
        let api = forwards(&[("/api", "https://dev-api.example.com")]);
        for rest in [
            "/a..b",
            "/...",
            "/.well-known/openid-configuration",
            "/v1.2/cart.json",
            "/..a",
            "/a..",
            "/%2e%2e%2e",
            "/a%2fb",
            "/files/a%2F..b",
            "/cart?next=/../admin",
        ] {
            assert_eq!(
                sent(&api, &format!("/api{rest}")),
                Some(format!("https://dev-api.example.com{rest}")),
                "{rest}"
            );
        }
        assert_eq!(sent(&api, "/x/../api/cart"), None);
    }

    #[test]
    fn the_log_names_the_upstream_without_its_path() {
        assert_eq!(
            origin("https://dev-api.example.com/v1/cart?key=1"),
            "https://dev-api.example.com"
        );
        assert_eq!(origin("http://localhost:8080"), "http://localhost:8080");
        assert_eq!(origin("http://localhost:8080?x"), "http://localhost:8080");
    }

    #[test]
    fn an_origin_is_the_url_up_to_its_path() {
        assert_eq!(
            origin("https://main.shop.localhost/cart?x=1"),
            "https://main.shop.localhost"
        );
        assert_eq!(origin("http://localhost:1111"), "http://localhost:1111");
        assert_eq!(origin("http://localhost:1111/"), "http://localhost:1111");
        // `Origin: null`, and anything else a browser may send that is not
        // a URL, is carried as it is rather than turned into an empty one.
        assert_eq!(origin("null"), "null");
        assert_eq!(origin(""), "");
    }

    fn segment() -> impl Strategy<Value = String> {
        "[a-z0-9_.-]{1,8}".prop_filter("a name", |name| name != "." && name != "..")
    }

    fn path() -> impl Strategy<Value = String> {
        proptest::collection::vec(segment(), 0..4)
            .prop_map(|segments| segments.iter().flat_map(|segment| ["/", segment]).collect())
    }

    fn upstream() -> impl Strategy<Value = String> {
        (
            prop_oneof![Just("http"), Just("https")],
            "[a-z0-9-]{1,10}(\\.[a-z]{2,5})?(:[0-9]{1,5})?",
            path(),
            any::<bool>(),
        )
            .prop_map(|(scheme, host, path, slash)| {
                format!("{scheme}://{host}{path}{}", if slash { "/" } else { "" })
            })
    }

    proptest! {
        #[test]
        fn what_is_below_the_prefix_and_the_query_reach_the_upstream_unchanged(
            prefix in path().prop_filter("a prefix", |p| !p.is_empty()),
            rest in path(),
            slash in any::<bool>(),
            query in proptest::option::of("[a-z0-9=&%]{0,12}"),
            upstream in upstream(),
        ) {
            let rest = if slash { format!("{rest}/") } else { rest };
            let mut asked = format!("{prefix}{rest}");
            if let Some(query) = &query {
                asked = format!("{asked}?{query}");
            }
            let Some(Forward::To(url)) = target(&forwards(&[(&prefix, &upstream)]), &asked) else {
                return Err(TestCaseError::fail(format!("{asked} was not sent to {upstream}")));
            };
            let base = upstream.trim_end_matches('/');
            let (sent, sent_query) = match url.split_once('?') {
                Some((sent, sent_query)) => (sent, Some(sent_query)),
                None => (url.as_str(), None),
            };
            prop_assert_eq!(sent_query, query.as_deref());
            let below = sent.strip_prefix(base);
            prop_assert!(below.is_some(), "{} is not under {}", sent, base);
            let below = below.unwrap_or_default();
            if rest.is_empty() {
                prop_assert!(below.is_empty() || below == "/", "{}", below);
            } else {
                prop_assert_eq!(below, rest.as_str());
            }
            prop_assert_eq!(origin(&url), origin(&upstream));
        }

        #[test]
        fn a_path_that_only_starts_with_the_prefix_s_letters_stays_with_the_dev_server(
            prefix in path().prop_filter("a prefix", |p| !p.is_empty()),
            more in segment(),
            rest in path(),
        ) {
            let asked = format!("{prefix}{more}{rest}");
            let table = forwards(&[(&prefix, "https://dev-api.example.com")]);
            prop_assert_eq!(target(&table, &asked), None);
        }
    }
}
