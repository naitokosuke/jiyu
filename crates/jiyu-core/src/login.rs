//! Where an auth provider's answer to the unified origin goes: the worktree
//! that started the login (ADR 0020).
//!
//! The proxy sees a login start when a worktree's dev server sends the
//! browser to the provider with the unified origin as its `redirect_uri`,
//! and keeps the `state` it carries. The provider sends the browser back to
//! the unified origin with the same `state`, and that names the worktree.
//! Where no `state` was seen — a page's script that sends the browser to
//! the provider itself — the worktree the browser used last is the one,
//! when only one was used lately; otherwise the user picks.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// How long a login start is remembered, and how recent a page has to be
/// for its worktree to count as the one in use.
pub const WINDOW: Duration = Duration::from_mins(10);

/// Bounds what a page that sends many logins can make the proxy hold.
const LIMIT: usize = 256;

#[derive(Debug, Default)]
pub struct Logins {
    started: Vec<Started>,
    /// The origin each name was last opened as, and when.
    seen: HashMap<String, (String, Instant)>,
}

#[derive(Debug)]
struct Started {
    state: String,
    origin: String,
    at: Instant,
}

/// Where the reserved port sends a request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// A `302` to this URL: the worktree's own, with the path and query
    /// the provider sent.
    To(String),
    /// A page listing these URLs to choose from.
    Choose(Vec<String>),
    /// Not an auth answer: the page naming the worktrees.
    Guide,
}

impl Logins {
    /// `origin` is the page's own, such as `https://main.shop.localhost`,
    /// for `host` among the names.
    pub fn navigated(&mut self, host: &str, origin: &str, now: Instant) {
        self.forget_old(now);
        if self.seen.len() < LIMIT || self.seen.contains_key(host) {
            self.seen.insert(host.to_owned(), (origin.to_owned(), now));
        }
    }

    pub fn started(&mut self, state: String, origin: &str, now: Instant) {
        self.forget_old(now);
        self.started.retain(|s| s.state != state);
        if self.started.len() >= LIMIT {
            self.started.remove(0);
        }
        self.started.push(Started {
            state,
            origin: origin.to_owned(),
            at: now,
        });
    }

    /// A request to the reserved port for `path_and_query`.
    ///
    /// `callbacks` are the paths the projects declared the provider sends
    /// the browser back to, and `candidates` the names of the worktrees
    /// that use this unified origin. A `state` seen at a login start is
    /// used once.
    pub fn deliver(
        &mut self,
        path_and_query: &str,
        callbacks: &[String],
        candidates: &[String],
        now: Instant,
    ) -> Delivery {
        self.forget_old(now);
        let (path, query) = path_and_query
            .split_once('?')
            .map_or((path_and_query, None), |(path, query)| (path, Some(query)));
        if let Some(state) = query.and_then(|query| param(query, "state"))
            && let Some(at) = self.started.iter().position(|s| s.state == state)
        {
            let started = self.started.remove(at);
            return Delivery::To(format!("{}{path_and_query}", started.origin));
        }
        if !callbacks
            .iter()
            .any(|callback| crate::unified::under(path, callback))
        {
            return Delivery::Guide;
        }
        let origin_of = |host: &String| {
            self.seen
                .get(host)
                .map_or_else(|| format!("https://{host}"), |(origin, _)| origin.clone())
        };
        let recent: Vec<&String> = candidates.iter().filter(|h| self.seen.contains_key(*h)).collect();
        match recent.as_slice() {
            [only] => Delivery::To(format!("{}{path_and_query}", origin_of(only))),
            [] => Delivery::Choose(
                candidates
                    .iter()
                    .map(|host| format!("{}{path_and_query}", origin_of(host)))
                    .collect(),
            ),
            several => Delivery::Choose(
                several
                    .iter()
                    .map(|host| format!("{}{path_and_query}", origin_of(host)))
                    .collect(),
            ),
        }
    }

    fn forget_old(&mut self, now: Instant) {
        let fresh = |at: Instant| now.saturating_duration_since(at) < WINDOW;
        self.started.retain(|s| fresh(s.at));
        self.seen.retain(|_, (_, at)| fresh(*at));
    }
}

/// The `state` of a login start: a redirect whose `redirect_uri` is on the
/// unified origin.
pub fn login_started(location: &str, unified_origin: &str) -> Option<String> {
    let query = location.split('#').next()?.split_once('?')?.1;
    let redirect = param(query, "redirect_uri")?;
    let origin = unified_origin.trim_end_matches('/');
    let rest = redirect.get(..origin.len())?;
    let after = &redirect[origin.len()..];
    let on_origin = rest.eq_ignore_ascii_case(origin)
        && (after.is_empty() || after.starts_with('/') || after.starts_with('?'));
    on_origin.then(|| param(query, "state")).flatten()
}

fn param(query: &str, name: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        (decode(key) == name).then(|| decode(value))
    })
}

/// Percent-decoding as a form encodes a query, `+` for a space included.
fn decode(text: &str) -> String {
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        rest = tail;
        let escaped = (byte == b'%')
            .then(|| rest.get(..2))
            .flatten()
            .filter(|hex| hex.iter().all(u8::is_ascii_hexdigit))
            .and_then(|hex| u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok());
        match (byte, escaped) {
            (_, Some(decoded)) => {
                out.push(decoded);
                rest = &rest[2..];
            }
            (b'+', None) => out.push(b' '),
            (_, None) => out.push(byte),
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const UNIFIED: &str = "http://localhost:3000";
    const MAIN: &str = "https://main.shop.localhost";
    const FIX: &str = "https://fix.shop.localhost";

    fn callbacks() -> Vec<String> {
        vec!["/callback".to_owned()]
    }

    fn candidates() -> Vec<String> {
        vec!["main.shop.localhost".to_owned(), "fix.shop.localhost".to_owned()]
    }

    fn authorize(state: &str) -> String {
        format!(
            "https://auth.example.com/authorize?client_id=shop&redirect_uri=http%3A%2F%2Flocalhost%3A3000%2Fcallback&state={state}"
        )
    }

    #[test]
    fn a_login_start_is_a_redirect_back_to_the_unified_origin() {
        assert_eq!(
            login_started(&authorize("a%2Bb"), UNIFIED).as_deref(),
            Some("a+b")
        );
        assert_eq!(
            login_started(
                "https://auth.example.com/authorize?redirect_uri=http://LOCALHOST:3000&state=s#x",
                UNIFIED
            )
            .as_deref(),
            Some("s")
        );
        for location in [
            "https://auth.example.com/authorize?redirect_uri=http%3A%2F%2Flocalhost%3A30001%2Fcallback&state=s",
            "https://auth.example.com/authorize?redirect_uri=https%3A%2F%2Fmain.shop.localhost%2Fcallback&state=s",
            "https://auth.example.com/authorize?redirect_uri=http%3A%2F%2Flocalhost%3A3000%2Fcallback",
            "/dashboard",
        ] {
            assert_eq!(login_started(location, UNIFIED), None, "{location}");
        }
    }

    #[test]
    fn a_query_is_read_as_a_form_writes_it() {
        assert_eq!(decode("a+b%2Bc%2fd"), "a b+c/d");
        assert_eq!(
            decode("%zz%4%+1%"),
            "%zz%4% 1%",
            "what is not an escape stays as it is"
        );
    }

    #[test]
    fn two_worktrees_logging_in_close_together_each_get_their_own_answer() {
        let now = Instant::now();
        let mut logins = Logins::default();
        logins.navigated("main.shop.localhost", MAIN, now);
        logins.navigated("fix.shop.localhost", FIX, now);
        logins.started("a".into(), MAIN, now);
        logins.started("b".into(), FIX, now);

        assert_eq!(
            logins.deliver("/callback?code=2&state=b", &callbacks(), &candidates(), now),
            Delivery::To(format!("{FIX}/callback?code=2&state=b"))
        );
        assert_eq!(
            logins.deliver("/callback?code=1&state=a", &callbacks(), &candidates(), now),
            Delivery::To(format!("{MAIN}/callback?code=1&state=a"))
        );
        assert_eq!(
            logins.deliver("/callback?code=1&state=a", &callbacks(), &candidates(), now),
            Delivery::Choose(vec![
                format!("{MAIN}/callback?code=1&state=a"),
                format!("{FIX}/callback?code=1&state=a"),
            ]),
            "a state is used once, and two worktrees in use are not guessed between"
        );
    }

    #[test]
    fn without_a_state_the_one_worktree_in_use_gets_it() {
        let now = Instant::now();
        let mut logins = Logins::default();
        logins.navigated("fix.shop.localhost", FIX, now);
        assert_eq!(
            logins.deliver("/callback?code=1", &callbacks(), &candidates(), now),
            Delivery::To(format!("{FIX}/callback?code=1"))
        );
        assert_eq!(
            logins.deliver("/callback?code=1", &callbacks(), &candidates(), now + WINDOW),
            Delivery::Choose(vec![
                "https://main.shop.localhost/callback?code=1".into(),
                "https://fix.shop.localhost/callback?code=1".into(),
            ]),
            "ten minutes later nothing is in use, so every worktree is a candidate"
        );
    }

    #[test]
    fn a_state_is_forgotten_after_ten_minutes() {
        let now = Instant::now();
        let mut logins = Logins::default();
        logins.started("a".into(), MAIN, now);
        assert_eq!(
            logins.deliver("/other?state=a", &callbacks(), &candidates(), now + WINDOW),
            Delivery::Guide
        );
    }

    #[test]
    fn what_is_not_an_auth_answer_gets_the_guide_page() {
        let now = Instant::now();
        let mut logins = Logins::default();
        logins.navigated("main.shop.localhost", MAIN, now);
        for path in ["/", "/callbacks", "/api?state=unknown"] {
            assert_eq!(
                logins.deliver(path, &callbacks(), &candidates(), now),
                Delivery::Guide,
                "{path}"
            );
        }
        assert_eq!(
            logins.deliver("/callback/google?code=1", &callbacks(), &candidates(), now),
            Delivery::To(format!("{MAIN}/callback/google?code=1"))
        );
    }

    #[test]
    fn what_a_page_can_make_the_proxy_hold_is_bounded() {
        let now = Instant::now();
        let mut logins = Logins::default();
        for n in 0..LIMIT * 2 {
            logins.started(n.to_string(), MAIN, now);
            logins.navigated(&format!("{n}.shop.localhost"), MAIN, now);
        }
        assert_eq!(logins.started.len(), LIMIT);
        assert_eq!(logins.seen.len(), LIMIT);
        assert_eq!(
            logins.deliver(&format!("/x?state={}", LIMIT * 2 - 1), &[], &[], now),
            Delivery::To(format!("{MAIN}/x?state={}", LIMIT * 2 - 1)),
            "the newest is kept"
        );
    }

    fn redirecting_to(redirect_uri: &str) -> String {
        format!("https://auth.example.com/authorize?redirect_uri={redirect_uri}&state=s")
    }

    #[test]
    fn a_redirect_uri_that_only_begins_like_the_unified_origin_is_no_login_start() {
        for redirect_uri in [
            "http://localhost:3000.evil.example/callback",
            "http://localhost:3000@evil.example/callback",
            "http://localhost:3000%5Cevil.example/callback",
            "http://localhost:3000%23callback",
            "https://localhost:3000/callback",
            "http://localhost/callback",
        ] {
            assert_eq!(
                login_started(&redirecting_to(redirect_uri), UNIFIED),
                None,
                "{redirect_uri}"
            );
        }
        for redirect_uri in [
            "http://localhost:3000",
            "http://localhost:3000/",
            "http://localhost:3000?next=1",
        ] {
            assert_eq!(
                login_started(&redirecting_to(redirect_uri), UNIFIED).as_deref(),
                Some("s"),
                "{redirect_uri}"
            );
            assert_eq!(
                login_started(&redirecting_to(redirect_uri), "http://localhost:3000/").as_deref(),
                Some("s"),
                "an origin written with a trailing slash: {redirect_uri}"
            );
        }
    }

    #[test]
    fn a_location_is_read_up_to_its_fragment_and_the_first_state_counts() {
        assert_eq!(
            login_started(
                "https://auth.example.com/authorize#?redirect_uri=http://localhost:3000&state=s",
                UNIFIED
            ),
            None
        );
        assert_eq!(
            login_started(
                "https://auth.example.com/authorize?redirect_uri=http://localhost:3000&state=first&state=second",
                UNIFIED
            )
            .as_deref(),
            Some("first")
        );
    }

    #[test]
    fn a_state_in_utf_8_is_read_whole_encoded_or_not() {
        for state in ["%E5%B1%B1%E7%94%B0", "山田"] {
            assert_eq!(
                login_started(&authorize(state), UNIFIED).as_deref(),
                Some("山田"),
                "{state}"
            );
        }
    }

    #[test]
    fn a_state_is_kept_until_the_window_ends() {
        let now = Instant::now();
        let mut logins = Logins::default();
        logins.started("a".into(), MAIN, now);
        assert_eq!(
            logins.deliver(
                "/other?state=a",
                &callbacks(),
                &candidates(),
                now + WINDOW.saturating_sub(Duration::from_millis(1))
            ),
            Delivery::To(format!("{MAIN}/other?state=a"))
        );
    }

    #[test]
    fn opening_a_worktree_again_restarts_its_window_with_the_origin_it_was_opened_as() {
        let now = Instant::now();
        let mut logins = Logins::default();
        logins.navigated("main.shop.localhost", MAIN, now);
        let later = now + WINDOW / 2;
        logins.navigated("main.shop.localhost", "http://main.shop.localhost", later);
        assert_eq!(
            logins.deliver("/callback?code=1", &callbacks(), &candidates(), now + WINDOW),
            Delivery::To("http://main.shop.localhost/callback?code=1".into())
        );
    }

    #[test]
    fn a_worktree_in_a_full_table_is_still_refreshed_and_the_oldest_start_goes() {
        let now = Instant::now();
        let mut logins = Logins::default();
        logins.navigated("main.shop.localhost", MAIN, now);
        for n in 1..LIMIT {
            logins.navigated(&format!("{n}.shop.localhost"), FIX, now);
        }
        assert_eq!(logins.seen.len(), LIMIT);
        logins.navigated("main.shop.localhost", "http://main.shop.localhost", now);
        assert_eq!(logins.seen["main.shop.localhost"].0, "http://main.shop.localhost");

        for n in 0..=LIMIT {
            logins.started(n.to_string(), MAIN, now);
        }
        assert_eq!(
            logins.deliver("/x?state=0", &[], &[], now),
            Delivery::Guide,
            "the oldest start went to make room"
        );
        assert_eq!(
            logins.deliver("/x?state=1", &[], &[], now),
            Delivery::To(format!("{MAIN}/x?state=1"))
        );
    }

    proptest! {
        #[test]
        fn a_value_survives_encoding(value in "[ -~]{0,20}") {
            let encoded: String = value
                .bytes()
                .map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") })
                .collect();
            prop_assert_eq!(decode(&encoded), value);
        }

        #[test]
        fn a_state_seen_starting_a_login_comes_back_to_its_worktree(
            states in proptest::collection::vec("[a-z0-9]{1,8}", 1..6),
        ) {
            let now = Instant::now();
            let mut logins = Logins::default();
            let mut latest = HashMap::new();
            for (n, state) in states.iter().enumerate() {
                let location = authorize(state);
                prop_assert_eq!(login_started(&location, UNIFIED), Some(state.clone()));
                logins.started(state.clone(), &format!("https://w{n}.shop.localhost"), now);
                latest.insert(state, n);
            }
            for (state, n) in latest {
                prop_assert_eq!(
                    logins.deliver(&format!("/callback?state={state}"), &[], &[], now),
                    Delivery::To(format!("https://w{n}.shop.localhost/callback?state={state}"))
                );
            }
        }
    }
}
