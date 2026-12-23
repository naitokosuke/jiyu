//! What the proxy decides about a request and its answer, with nothing of
//! hyper in it (docs/design/README.md, プロキシ, 転送).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use crate::rewrite::Rewrite;

pub fn connect_address(port: u16, addrs: impl IntoIterator<Item = IpAddr>) -> Option<SocketAddr> {
    let mut v4 = false;
    let mut v6 = false;
    let mut first = None;
    for ip in addrs {
        first.get_or_insert(ip);
        match ip {
            IpAddr::V4(ip) if ip.is_loopback() || ip.is_unspecified() => v4 = true,
            IpAddr::V6(ip) if ip.is_loopback() || ip.is_unspecified() => v6 = true,
            _ => {}
        }
    }
    let ip = if v4 {
        Ipv4Addr::LOCALHOST.into()
    } else if v6 {
        Ipv6Addr::LOCALHOST.into()
    } else {
        first?
    };
    Some(SocketAddr::new(ip, port))
}

pub fn is_navigation(sec_fetch_mode: Option<&str>, accept: Option<&str>) -> bool {
    match sec_fetch_mode {
        Some(mode) => mode == "navigate",
        None => accept.is_some_and(|accept| accept.contains("text/html")),
    }
}

/// The host of an origin or a URL as a browser writes it in `Origin` or
/// `Referer`, lowercased and without its port, or `None` for anything
/// that is not one.
///
/// This is how the proxy asks whether a request came from a page jiyu
/// itself serves: `https://api.main.shop.localhost/cart?x=1` is
/// `api.main.shop.localhost`.
pub fn origin_host(url: &str) -> Option<String> {
    let (_, host, _) = split_origin(url)?;
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

pub fn page_host(url: &str, serves_http_on: impl Fn(u16) -> bool) -> Option<String> {
    let (https, _, port) = split_origin(url)?;
    let host = origin_host(url)?;
    if https {
        return Some(host);
    }
    let port = match port {
        Some(port) => port.parse().ok()?,
        None => 80,
    };
    serves_http_on(port).then_some(host)
}

fn split_origin(url: &str) -> Option<(bool, &str, Option<&str>)> {
    let (https, rest) = match url.strip_prefix("https://") {
        Some(rest) => (true, rest),
        None => (false, url.strip_prefix("http://")?),
    };
    let authority = rest.split('/').next().unwrap_or(rest);
    Some(match authority.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            (https, host, Some(port))
        }
        _ => (https, authority, None),
    })
}

/// The header a request came from, as far as a rewrite is concerned: the
/// `Origin` where the browser sent one, else the `Referer`. A stylesheet, a
/// font, an image, a plain script and an ordinary navigation carry only
/// the latter, and those are exactly the requests an API that allow-lists
/// by `Referer` sees. A request with neither — curl, server-to-server —
/// has no provenance, and no rewrite.
pub fn provenance<'a>(origin: Option<&'a str>, referer: Option<&'a str>) -> Option<&'a str> {
    origin.or(referer)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Header {
    Origin,
    Referer,
}

/// What a rewrite presents to the upstream in place of what the browser
/// sent.
///
/// The values are reached only through [`Presented::apply`], which hands
/// back the [`Record`] of what changed. A path that presents a rewrite and
/// does not record it cannot be written: the record is what `apply`
/// returns, and it must be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Presented {
    record: Record,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    NotSent,
    Kept(String),
    Changed {
        sent: String,
        presented: String,
    },
    /// Presented where the browser sent nothing, which only a unified
    /// origin does ([`crate::unified`]).
    Added {
        presented: String,
    },
}

impl Outcome {
    fn of(wanted: Option<&str>, sent: Option<&str>) -> Self {
        match (wanted, sent) {
            (_, None) => Outcome::NotSent,
            (Some(wanted), Some(sent)) if wanted != sent => Outcome::Changed {
                sent: sent.to_owned(),
                presented: wanted.to_owned(),
            },
            (_, Some(sent)) => Outcome::Kept(sent.to_owned()),
        }
    }

    pub fn presented(&self) -> Option<&str> {
        match self {
            Outcome::Changed { presented, .. } | Outcome::Added { presented } => Some(presented),
            Outcome::NotSent | Outcome::Kept(_) => None,
        }
    }
}

/// What a rewrite did to one request, for the log: both headers, so that
/// the line tells a header that was never sent from one that was sent and
/// kept.
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use = "a request that was changed is recorded; drop this only after writing it"]
pub struct Record {
    pub origin: Outcome,
    pub referer: Outcome,
}

impl Record {
    pub fn of(&self, header: Header) -> &Outcome {
        match header {
            Header::Origin => &self.origin,
            Header::Referer => &self.referer,
        }
    }

    pub fn changes(&self) -> impl Iterator<Item = (Header, &str)> {
        [Header::Origin, Header::Referer]
            .into_iter()
            .filter_map(|header| Some((header, self.of(header).presented()?)))
    }
}

/// What to present to the upstream, or `None` when the rewrite leaves the
/// request as it is.
///
/// Only a header the browser sent is replaced: adding a `Referer` the
/// browser withheld would tell the upstream something that is not so.
/// Each of the two is decided on its own, so a project that pins only the
/// `Referer` changes a request that carries an `Origin` too, and one that
/// carries no `Origin` at all.
pub fn present(
    rewrite: &Rewrite,
    sent_origin: Option<&str>,
    sent_referer: Option<&str>,
) -> Option<Presented> {
    let record = Record {
        origin: Outcome::of(rewrite.origin.as_deref(), sent_origin),
        referer: Outcome::of(rewrite.referer.as_deref(), sent_referer),
    };
    Presented::of(record)
}

impl Presented {
    pub(crate) fn of(record: Record) -> Option<Self> {
        let changes_something = record.changes().next().is_some();
        changes_something.then_some(Presented { record })
    }

    pub fn apply(self, mut set: impl FnMut(Header, &str)) -> Record {
        for (header, value) in self.record.changes() {
            set(header, value);
        }
        self.record
    }
}

/// How to put the browser's own origin back into an answer the upstream
/// gave to another origin, so that the browser accepts it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reflection {
    pub allow_origin: String,
    /// Whether `Vary: Origin` has to be added: the answer now depends on
    /// the origin that asked, and must not be cached for another one.
    pub add_vary: bool,
}

/// What to change in an answer, or `None` when nothing is: only an answer
/// that already allows an origin is touched, because an upstream that
/// allows none still allows none.
///
/// `vary` is every field the answer's `Vary` headers list.
pub fn reflect<'a>(
    browser_origin: &str,
    allows_an_origin: bool,
    vary: impl IntoIterator<Item = &'a str>,
) -> Option<Reflection> {
    if !allows_an_origin {
        return None;
    }
    let varies = vary
        .into_iter()
        .any(|field| field.trim().eq_ignore_ascii_case("origin"));
    Some(Reflection {
        allow_origin: browser_origin.to_owned(),
        add_vary: !varies,
    })
}

/// The `Cache-Control` a dev server's answer to a page is given, or `None`
/// when it is left as it is.
///
/// A dev server's pages are not meant to outlive it. One that says nothing
/// of caching — `python3 -m http.server` sends `Last-Modified` alone — is
/// kept by the browser's heuristic, and the page opened again after the
/// dev server stopped comes from that cache instead of the waiting page
/// (#271). `no-cache` has the browser ask jiyu each time, and an answer
/// that carries `ETag` or `Last-Modified` is still revalidated to a 304.
/// An answer that says how it may be cached, with `Cache-Control` or
/// `Expires`, says what its dev server meant, and is not touched
/// (ADR 0014).
///
/// `fields` is the name of every header the answer carries.
pub fn revalidation<'a>(navigation: bool, mut fields: impl Iterator<Item = &'a str>) -> Option<&'static str> {
    (navigation && !fields.any(says_how_to_keep)).then_some("no-cache")
}

fn says_how_to_keep(field: &str) -> bool {
    field.eq_ignore_ascii_case("cache-control") || field.eq_ignore_ascii_case("expires")
}

/// What a preflight asks to send.
#[derive(Clone, Copy, Debug)]
pub struct Preflight<'a> {
    pub method: &'a str,
    pub headers: Option<&'a str>,
}

/// The CORS headers jiyu answers a preflight with, or sets on an answer,
/// for a name whose approved project config allows CORS (ADR 0038): the
/// page's own origin, with credentials, and what the preflight asked for.
///
/// Like [`Presented`], the headers are reached only through
/// [`Allowance::apply`], which hands back what was granted for the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Allowance {
    headers: Vec<(&'static str, String)>,
    granted: Granted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use = "an answer that was changed is recorded; drop this only after writing it"]
pub struct Granted {
    pub origin: String,
    pub preflight: bool,
}

pub fn allow(browser_origin: &str, preflight: Option<Preflight>) -> Allowance {
    let mut headers = vec![
        ("access-control-allow-origin", browser_origin.to_owned()),
        ("access-control-allow-credentials", "true".to_owned()),
    ];
    if let Some(asked) = preflight {
        headers.push(("access-control-allow-methods", asked.method.to_owned()));
        if let Some(asked) = asked.headers.filter(|h| !h.trim().is_empty()) {
            headers.push(("access-control-allow-headers", asked.to_owned()));
        }
    }
    Allowance {
        headers,
        granted: Granted {
            origin: browser_origin.to_owned(),
            preflight: preflight.is_some(),
        },
    }
}

impl Allowance {
    pub fn apply(self, mut set: impl FnMut(&'static str, &str)) -> Granted {
        for (name, value) in &self.headers {
            set(name, value);
        }
        self.granted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_allowance_is_the_page_itself_with_what_its_preflight_asked() {
        let mut set = Vec::new();
        let granted = allow(
            "https://main.shop.localhost",
            Some(Preflight {
                method: "PUT",
                headers: Some("authorization, content-type"),
            }),
        )
        .apply(|name, value| set.push((name, value.to_owned())));
        assert_eq!(
            set,
            [
                (
                    "access-control-allow-origin",
                    "https://main.shop.localhost".to_owned()
                ),
                ("access-control-allow-credentials", "true".to_owned()),
                ("access-control-allow-methods", "PUT".to_owned()),
                (
                    "access-control-allow-headers",
                    "authorization, content-type".to_owned()
                ),
            ]
        );
        assert!(granted.preflight);

        let mut names = Vec::new();
        let granted = allow("https://main.shop.localhost", None).apply(|name, _| names.push(name));
        assert_eq!(
            names,
            ["access-control-allow-origin", "access-control-allow-credentials"]
        );
        assert_eq!(granted.origin, "https://main.shop.localhost");
    }

    fn rewrite(origin: Option<&str>, referer: Option<&str>) -> Rewrite {
        Rewrite {
            origin: origin.map(str::to_owned),
            referer: referer.map(str::to_owned),
            ..Rewrite::default()
        }
    }

    #[test]
    fn a_wildcard_listener_is_reached_on_loopback_and_ipv4_first() {
        let v4: IpAddr = Ipv4Addr::UNSPECIFIED.into();
        let v6: IpAddr = Ipv6Addr::UNSPECIFIED.into();
        assert_eq!(
            connect_address(5173, [v6, v4]),
            Some("127.0.0.1:5173".parse().unwrap())
        );
        assert_eq!(connect_address(3000, [v6]), Some("[::1]:3000".parse().unwrap()));
        assert_eq!(
            connect_address(8080, ["192.168.1.5".parse().unwrap()]),
            Some("192.168.1.5:8080".parse().unwrap())
        );
        assert_eq!(connect_address(80, []), None);
    }

    #[test]
    fn the_host_of_an_origin_or_a_referer() {
        assert_eq!(
            origin_host("https://api.main.shop.localhost/cart?x=1").as_deref(),
            Some("api.main.shop.localhost")
        );
        assert_eq!(
            origin_host("http://Shop.localhost:8443").as_deref(),
            Some("shop.localhost")
        );
        assert_eq!(origin_host("http://[::1]:3000/").as_deref(), Some("[::1]"));
        assert_eq!(origin_host("http://[::1]/").as_deref(), Some("[::1]"));
        assert_eq!(origin_host("null"), None);
        assert_eq!(origin_host("https://"), None);
    }

    #[test]
    fn a_page_on_https_is_jiyus_on_any_port() {
        let none = |_: u16| false;
        assert_eq!(
            page_host("https://Main.Shop.localhost", none).as_deref(),
            Some("main.shop.localhost")
        );
        assert_eq!(
            page_host("https://main.shop.localhost:8443/cart", none).as_deref(),
            Some("main.shop.localhost")
        );
        assert_eq!(page_host("https://", none), None);
        assert_eq!(page_host("null", |_| true), None);
        assert_eq!(page_host("ftp://main.shop.localhost", |_| true), None);
    }

    #[test]
    fn a_page_on_plain_http_is_jiyus_only_on_a_port_jiyu_serves_pages_on() {
        let on_8480 = |port: u16| port == 8480;
        assert_eq!(
            page_host("http://Main.Shop.localhost:8480", on_8480).as_deref(),
            Some("main.shop.localhost")
        );
        assert_eq!(
            page_host("http://main.shop.localhost:8480/cart?x=1", on_8480).as_deref(),
            Some("main.shop.localhost")
        );
        assert_eq!(page_host("http://main.shop.localhost:9999", on_8480), None);
        assert_eq!(page_host("http://main.shop.localhost", on_8480), None);
        assert_eq!(page_host("http://main.shop.localhost:99999", |_| true), None);
        assert_eq!(page_host("http://:8480", on_8480), None);

        let on_80 = |port: u16| port == 80;
        assert_eq!(
            page_host("http://main.shop.localhost/", on_80).as_deref(),
            Some("main.shop.localhost")
        );
        assert_eq!(
            page_host("http://main.shop.localhost:80", on_80).as_deref(),
            Some("main.shop.localhost")
        );
        assert_eq!(page_host("http://[::1]", on_80).as_deref(), Some("[::1]"));
        assert_eq!(page_host("http://[::1]:8480", on_80), None);
    }

    #[test]
    fn a_request_comes_from_its_origin_and_otherwise_from_its_referer() {
        let origin = "https://shop.localhost";
        let referer = "https://shop.localhost/cart";
        assert_eq!(provenance(Some(origin), Some(referer)), Some(origin));
        assert_eq!(provenance(Some(origin), None), Some(origin));
        assert_eq!(provenance(None, Some(referer)), Some(referer));
        assert_eq!(provenance(None, None), None);
    }

    #[test]
    fn only_a_header_the_browser_sent_is_presented() {
        let presented = present(
            &rewrite(Some("http://localhost:1111"), Some("http://localhost:1111/")),
            None,
            Some("https://shop.localhost/cart"),
        )
        .unwrap();
        assert_eq!(
            presented.record,
            Record {
                origin: Outcome::NotSent,
                referer: Outcome::Changed {
                    sent: "https://shop.localhost/cart".into(),
                    presented: "http://localhost:1111/".into(),
                },
            }
        );
    }

    #[test]
    fn a_header_sent_as_the_upstream_wants_it_is_kept() {
        let presented = present(
            &rewrite(Some("http://localhost:1111"), None),
            Some("http://localhost:1111"),
            Some("https://shop.localhost/"),
        );
        assert_eq!(presented, None);
        let outcome = Outcome::of(Some("http://localhost:1111"), Some("http://localhost:1111"));
        assert_eq!(outcome, Outcome::Kept("http://localhost:1111".into()));
        assert_eq!(outcome.presented(), None);
    }

    #[test]
    fn a_rewrite_that_changes_nothing_presents_nothing() {
        assert_eq!(
            present(
                &rewrite(Some("http://localhost:1111"), None),
                Some("http://localhost:1111"),
                Some("https://shop.localhost/")
            ),
            None
        );
        assert_eq!(
            present(&rewrite(None, None), Some("https://shop.localhost"), None),
            None
        );
    }

    #[test]
    fn applying_sets_each_value_and_records_the_same_changes() {
        let presented = present(
            &rewrite(Some("http://localhost:1111"), None),
            Some("https://shop.localhost"),
            None,
        )
        .unwrap();
        let mut set = Vec::new();
        let record = presented
            .clone()
            .apply(|header, value| set.push((header, value.to_owned())));
        assert_eq!(set, [(Header::Origin, "http://localhost:1111".to_owned())]);
        assert_eq!(record, presented.record);
        assert_eq!(record.of(Header::Referer), &Outcome::NotSent);
    }

    #[test]
    fn the_answer_is_reflected_only_where_it_allows_an_origin() {
        assert_eq!(reflect("https://shop.localhost", false, ["Origin"]), None);
        assert_eq!(
            reflect("https://shop.localhost", true, ["Accept-Encoding", " origin "]),
            Some(Reflection {
                allow_origin: "https://shop.localhost".into(),
                add_vary: false,
            })
        );
        assert_eq!(
            reflect("https://shop.localhost", true, []),
            Some(Reflection {
                allow_origin: "https://shop.localhost".into(),
                add_vary: true,
            })
        );
    }

    #[test]
    fn a_navigation_is_told_by_fetch_metadata_and_then_by_accept() {
        assert!(is_navigation(Some("navigate"), None));
        assert!(!is_navigation(Some("cors"), Some("text/html")));
        assert!(is_navigation(None, Some("text/html,application/xhtml+xml")));
        assert!(!is_navigation(None, Some("application/json")));
        assert!(!is_navigation(None, None));
    }
}
