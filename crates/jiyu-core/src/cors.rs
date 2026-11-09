//! Whether the browser probably turned an answer away by CORS, judged from
//! the request and the answer as they passed through the proxy (ADR 0037).
//!
//! It is an estimate. The proxy sees the headers the browser checks, but
//! not the check itself, and nothing the browser sent anywhere but jiyu's
//! names.

use serde::{Deserialize, Serialize};

use crate::proxy::origin_host;

/// One exchange as the browser will judge it: the answer's headers are the
/// ones the browser receives, after anything jiyu changed in them.
#[derive(Clone, Copy, Debug)]
pub struct Exchange<'a> {
    /// The name the request was sent to.
    pub host: &'a str,
    /// The `Origin` the browser sent, from a page jiyu serves.
    pub origin: &'a str,
    /// `Sec-Fetch-Mode`, which a browser sends with every request.
    pub mode: Option<&'a str>,
    /// An `OPTIONS` carrying `Access-Control-Request-Method`.
    pub preflight: bool,
    /// The request carried a `Cookie`, which a cross-origin request does
    /// only when the page asked for credentials.
    pub credentials: bool,
    pub status: u16,
    pub allow_origin: Option<&'a str>,
    pub allow_credentials: Option<&'a str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// A preflight answered with a status other than `2xx`.
    PreflightStatus,
    /// A cross-origin answer allowed no origin.
    NoAllowedOrigin,
    /// The answer allowed another origin than the page's.
    OtherOrigin,
    /// `*`, which does not cover a request with credentials.
    Wildcard,
    /// The page's origin is allowed, but not with credentials.
    NoCredentials,
}

impl Reason {
    pub fn explain(self, origin: &str, status: u16) -> String {
        match self {
            Reason::PreflightStatus => format!(
                "the preflight was answered with {status}, and the browser sends the request only after a 2xx"
            ),
            Reason::NoAllowedOrigin => {
                format!("the answer allows no origin, so a page on {origin} cannot read it")
            }
            Reason::OtherOrigin => format!("the answer allows another origin than {origin}"),
            Reason::Wildcard => {
                "the answer allows `*`, which does not cover a request sent with cookies".to_owned()
            }
            Reason::NoCredentials => format!(
                "the answer allows {origin} but not with cookies (no `Access-Control-Allow-Credentials: true`)"
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Not a request the browser checks by CORS, or not one that says
    /// whether the API takes the page's origin.
    Unknown,
    Allowed,
    Refused {
        reason: Reason,
        /// The origins the answer named, other than the page's own.
        allowed: Vec<String>,
    },
}

pub fn diagnose(exchange: &Exchange) -> Verdict {
    let allowed = named_origins(exchange.allow_origin, exchange.origin);
    let refused = |reason| Verdict::Refused {
        reason,
        allowed: allowed.clone(),
    };
    let cross_origin = origin_host(exchange.origin).as_deref() != Some(exchange.host);
    if !cross_origin {
        // The browser checks nothing here. What can be seen is an API
        // behind the dev server refusing the `Origin` passed on to it,
        // when the refusal names the origin it wanted.
        return match exchange.status {
            200..=399 => Verdict::Allowed,
            _ if !allowed.is_empty() => refused(Reason::OtherOrigin),
            _ => Verdict::Unknown,
        };
    }
    if exchange.mode.is_some_and(|mode| mode != "cors") {
        return Verdict::Unknown;
    }
    if exchange.preflight && !(200..300).contains(&exchange.status) {
        return refused(Reason::PreflightStatus);
    }
    match exchange.allow_origin.map(str::trim) {
        None => refused(Reason::NoAllowedOrigin),
        Some("*") if exchange.credentials => refused(Reason::Wildcard),
        Some("*") => Verdict::Allowed,
        Some(origin) if origin == exchange.origin => {
            let credentials_allowed = exchange.allow_credentials.map(str::trim) == Some("true");
            if exchange.credentials && !credentials_allowed {
                refused(Reason::NoCredentials)
            } else {
                Verdict::Allowed
            }
        }
        Some(_) => refused(Reason::OtherOrigin),
    }
}

/// A list is not valid in the header, but it is what a misconfigured API
/// sends, and every origin in it is one the API meant to allow.
fn named_origins(allow_origin: Option<&str>, page: &str) -> Vec<String> {
    allow_origin
        .into_iter()
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .filter(|origin| origin_host(origin).is_some() && *origin != page)
        .map(str::to_owned)
        .collect()
}

/// What "the same API" is for one project: the labels of its name in front
/// of what it shares with the page's name, so that `api.main.shop.localhost`
/// called from `main.shop.localhost` is `api` in every worktree. A page
/// calling its own name reaches an API through the dev server, and that is
/// told by the first segment of the path, such as `/api`.
pub fn api_of(page_host: &str, host: &str, path: &str) -> String {
    if page_host == host {
        let first = path.trim_start_matches('/').split('/').next().unwrap_or("");
        return format!("/{first}");
    }
    let page: Vec<&str> = page_host.rsplit('.').collect();
    let labels: Vec<&str> = host.rsplit('.').collect();
    let shared = page.iter().zip(&labels).take_while(|(a, b)| a == b).count();
    if shared == labels.len() {
        return host.to_owned();
    }
    labels[shared..]
        .iter()
        .rev()
        .copied()
        .collect::<Vec<_>>()
        .join(".")
}

/// The last refusal the proxy saw for one project and API, as `jiyu cors`
/// shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    pub project: String,
    pub api: String,
    /// The name the request went to, and the path without its query.
    pub host: String,
    pub path: String,
    pub method: String,
    /// The page's origin.
    pub origin: String,
    pub status: u16,
    pub preflight: bool,
    pub reason: Reason,
    pub allowed: Vec<String>,
    /// Sent to an API's own domain in the browser `jiyu browser` starts
    /// (ADR 0039), not to one of jiyu's names.
    #[serde(default)]
    pub intercepted: bool,
}

impl Refusal {
    pub fn key(&self) -> (&str, &str) {
        (&self.project, &self.api)
    }

    /// The page's own name is the API when the dev server forwards to it,
    /// so the path that reached it is part of saying which.
    pub fn api_url(&self) -> String {
        if self.api.starts_with('/') {
            format!("https://{}{}", self.host, self.api)
        } else {
            format!("https://{}", self.host)
        }
    }
}

/// How many project and API pairs [`Notified`] remembers; past it, the one
/// told longest ago goes. The same bound as the URLs kept (requirements:
/// 規模).
pub const NOTIFIED_LIMIT: usize = 500;

/// The project and API pairs the user has been told about, so that each is
/// told once (requirements: CORS の診断と Origin の変換).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Notified {
    pub told: Vec<(String, String)>,
}

impl Notified {
    /// Whether this is the first time, which it then no longer is.
    pub fn first(&mut self, project: &str, api: &str) -> bool {
        if self.told.iter().any(|(p, a)| p == project && a == api) {
            return false;
        }
        if self.told.len() >= NOTIFIED_LIMIT {
            self.told.remove(0);
        }
        self.told.push((project.to_owned(), api.to_owned()));
        true
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const PAGE: &str = "https://main.shop.localhost";

    fn cross(allow_origin: Option<&'static str>) -> Exchange<'static> {
        Exchange {
            host: "api.main.shop.localhost",
            origin: PAGE,
            mode: Some("cors"),
            preflight: false,
            credentials: false,
            status: 200,
            allow_origin,
            allow_credentials: None,
        }
    }

    fn refused(reason: Reason, allowed: &[&str]) -> Verdict {
        Verdict::Refused {
            reason,
            allowed: allowed.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    #[test]
    fn a_cross_origin_answer_is_read_as_the_browser_reads_it() {
        assert_eq!(diagnose(&cross(None)), refused(Reason::NoAllowedOrigin, &[]));
        assert_eq!(
            diagnose(&cross(Some("http://localhost:3000"))),
            refused(Reason::OtherOrigin, &["http://localhost:3000"])
        );
        assert_eq!(diagnose(&cross(Some(PAGE))), Verdict::Allowed);
        assert_eq!(diagnose(&cross(Some("*"))), Verdict::Allowed);
        assert_eq!(
            diagnose(&Exchange {
                credentials: true,
                ..cross(Some("*"))
            }),
            refused(Reason::Wildcard, &[])
        );
        assert_eq!(
            diagnose(&Exchange {
                credentials: true,
                ..cross(Some(PAGE))
            }),
            refused(Reason::NoCredentials, &[])
        );
        assert_eq!(
            diagnose(&Exchange {
                credentials: true,
                allow_credentials: Some("true"),
                ..cross(Some(PAGE))
            }),
            Verdict::Allowed
        );
    }

    #[test]
    fn a_preflight_needs_a_2xx_before_anything_else() {
        let preflight = |status| Exchange {
            preflight: true,
            status,
            ..cross(Some("http://localhost:3000"))
        };
        assert_eq!(
            diagnose(&preflight(404)),
            refused(Reason::PreflightStatus, &["http://localhost:3000"])
        );
        assert_eq!(
            diagnose(&preflight(204)),
            refused(Reason::OtherOrigin, &["http://localhost:3000"])
        );
    }

    #[test]
    fn a_page_calling_its_own_name_is_refused_only_when_the_refusal_names_an_origin() {
        let own = |status, allow_origin| Exchange {
            host: "main.shop.localhost",
            status,
            ..cross(allow_origin)
        };
        assert_eq!(
            diagnose(&own(403, Some("http://localhost:3000"))),
            refused(Reason::OtherOrigin, &["http://localhost:3000"])
        );
        assert_eq!(
            diagnose(&own(403, None)),
            Verdict::Unknown,
            "a 403 alone is any 403"
        );
        assert_eq!(
            diagnose(&own(200, Some("http://localhost:3000"))),
            Verdict::Allowed
        );
    }

    #[test]
    fn a_list_in_the_header_is_every_origin_it_names() {
        assert_eq!(
            diagnose(&cross(Some("http://localhost:3000, http://localhost:5173"))),
            refused(
                Reason::OtherOrigin,
                &["http://localhost:3000", "http://localhost:5173"]
            )
        );
        assert_eq!(diagnose(&cross(Some("null"))), refused(Reason::OtherOrigin, &[]));
    }

    #[test]
    fn the_same_api_in_every_worktree() {
        assert_eq!(
            api_of("main.shop.localhost", "api.main.shop.localhost", "/v1"),
            "api"
        );
        assert_eq!(
            api_of("fix-cart.shop.localhost", "api.fix-cart.shop.localhost", "/v1"),
            "api"
        );
        assert_eq!(
            api_of("web.main.shop.localhost", "api.main.shop.localhost", "/"),
            "api"
        );
        assert_eq!(api_of("shop.localhost", "api.shop.localhost", "/"), "api");
        assert_eq!(
            api_of("main.shop.localhost", "main.shop.localhost", "/api/cart"),
            "/api"
        );
        assert_eq!(api_of("main.shop.localhost", "main.shop.localhost", "/"), "/");
        assert_eq!(
            api_of("web.main.shop.localhost", "main.shop.localhost", "/"),
            "main.shop.localhost"
        );
        // An intercepted domain (ADR 0039) is the API by its whole name,
        // the key `[rewrite."<domain>"]` is read under.
        for page in ["main.shop.localhost", "fix-cart.shop.localhost"] {
            assert_eq!(api_of(page, "api.dev.example.com", "/v1"), "api.dev.example.com");
        }
    }

    #[test]
    fn each_reason_says_what_the_browser_minds() {
        let said = |reason: Reason| reason.explain(PAGE, 404);
        assert_eq!(
            said(Reason::PreflightStatus),
            "the preflight was answered with 404, and the browser sends the request only after a 2xx"
        );
        assert_eq!(
            said(Reason::NoAllowedOrigin),
            format!("the answer allows no origin, so a page on {PAGE} cannot read it")
        );
        assert_eq!(
            said(Reason::OtherOrigin),
            format!("the answer allows another origin than {PAGE}")
        );
        assert!(said(Reason::Wildcard).contains("`*`"));
        assert!(said(Reason::NoCredentials).contains("Access-Control-Allow-Credentials: true"));
    }

    #[test]
    fn a_refusal_is_filed_under_its_pair_and_named_by_where_the_api_is() {
        let refusal = |api: &str, host: &str| Refusal {
            project: "shop".into(),
            api: api.into(),
            host: host.into(),
            path: "/api/cart".into(),
            method: "GET".into(),
            origin: PAGE.into(),
            status: 403,
            preflight: false,
            reason: Reason::OtherOrigin,
            allowed: Vec::new(),
            intercepted: false,
        };
        let other = refusal("api", "api.main.shop.localhost");
        assert_eq!(other.key(), ("shop", "api"));
        assert_eq!(other.api_url(), "https://api.main.shop.localhost");
        let behind = refusal("/api", "main.shop.localhost");
        assert_eq!(behind.key(), ("shop", "/api"));
        assert_eq!(behind.api_url(), "https://main.shop.localhost/api");
    }

    #[test]
    fn each_pair_is_told_once() {
        let mut notified = Notified::default();
        assert!(notified.first("shop", "api"));
        assert!(!notified.first("shop", "api"));
        assert!(notified.first("shop", "/api"));
        assert!(notified.first("blog", "api"));
    }

    fn origin() -> impl Strategy<Value = String> {
        prop_oneof![
            Just(PAGE.to_owned()),
            Just("*".to_owned()),
            Just("null".to_owned()),
            Just("http://localhost:3000".to_owned()),
            Just("https://evil.example.com".to_owned()),
            Just(format!("{PAGE}, http://localhost:3000")),
        ]
    }

    prop_compose! {
        fn exchange()(
            host in prop_oneof![Just("main.shop.localhost"), Just("api.main.shop.localhost")],
            mode in prop_oneof![Just(None), Just(Some("cors")), Just(Some("no-cors")), Just(Some("navigate"))],
            preflight: bool,
            credentials: bool,
            status in prop_oneof![Just(200u16), Just(204), Just(302), Just(403), Just(404), Just(500)],
            allow_origin in proptest::option::of(origin()),
            allow_credentials in proptest::option::of(prop_oneof![Just("true"), Just("false")]),
        ) -> (Exchange<'static>, Option<String>) {
            let exchange = Exchange {
                host,
                origin: PAGE,
                mode,
                preflight,
                credentials,
                status,
                allow_origin: None,
                allow_credentials,
            };
            (exchange, allow_origin)
        }
    }

    proptest! {
        #[test]
        fn what_the_browser_lets_through_is_never_called_a_refusal((exchange, allow) in exchange()) {
            let exchange = Exchange { allow_origin: allow.as_deref(), ..exchange };
            let through = exchange.host == "main.shop.localhost"
                && (200..400).contains(&exchange.status);
            let let_in = exchange.host != "main.shop.localhost"
                && exchange.mode.is_none_or(|m| m == "cors")
                && (!exchange.preflight || (200..300).contains(&exchange.status))
                && match exchange.allow_origin {
                    Some("*") => !exchange.credentials,
                    Some(origin) => origin == PAGE
                        && (!exchange.credentials || exchange.allow_credentials == Some("true")),
                    None => false,
                };
            if through || let_in {
                prop_assert_eq!(diagnose(&exchange), Verdict::Allowed);
            }
        }

        #[test]
        fn a_refusal_offers_only_origins_the_answer_named_other_than_the_page(
            (exchange, allow) in exchange()
        ) {
            let exchange = Exchange { allow_origin: allow.as_deref(), ..exchange };
            if let Verdict::Refused { allowed, .. } = diagnose(&exchange) {
                for origin in &allowed {
                    prop_assert_ne!(origin.as_str(), PAGE);
                    prop_assert!(exchange.allow_origin.is_some_and(|named| named.contains(origin.as_str())));
                    prop_assert!(origin.starts_with("http"), "{origin} is not an origin");
                }
            }
        }

        #[test]
        fn a_request_the_browser_does_not_check_is_never_a_refusal((exchange, allow) in exchange()) {
            let exchange = Exchange { allow_origin: allow.as_deref(), ..exchange };
            if exchange.host != "main.shop.localhost" && exchange.mode.is_some_and(|m| m != "cors") {
                prop_assert_eq!(diagnose(&exchange), Verdict::Unknown);
            }
        }

        #[test]
        fn a_pair_is_first_once_as_a_set_would_say(
            pairs in proptest::collection::vec((0u8..4, 0u8..4), 0..40)
        ) {
            let mut notified = Notified::default();
            let mut seen = std::collections::HashSet::new();
            for (project, api) in pairs {
                let (project, api) = (project.to_string(), api.to_string());
                prop_assert_eq!(
                    notified.first(&project, &api),
                    seen.insert((project, api))
                );
            }
        }
    }

    #[test]
    fn the_oldest_pair_goes_past_the_limit() {
        let mut notified = Notified::default();
        for n in 0..NOTIFIED_LIMIT {
            assert!(notified.first("shop", &n.to_string()));
        }
        assert!(notified.first("shop", "one more"));
        assert_eq!(notified.told.len(), NOTIFIED_LIMIT);
        assert!(notified.first("shop", "0"), "forgotten, so told again");
        assert!(!notified.first("shop", "one more"));
    }
}
