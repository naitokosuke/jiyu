//! What the proxy decides about a request and its answer, with nothing of
//! hyper in it (docs/design/README.md, プロキシ, 転送).
//!
//! The proxy applies these: it reads the headers, asks here, and writes
//! what comes back. What is here is everything that can be asked of a
//! request and the settings alone — which address a wildcard listener is
//! reached on, whether a request is a page a person will look at, what
//! `Origin` and `Referer` to present to an upstream that expects another
//! origin, and how to put the browser's own origin back into the answer.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use crate::rewrite::Rewrite;

/// The address to connect to a server on, given every address it listens
/// on for one port.
///
/// A wildcard listener (`0.0.0.0`, `::`) is reached through the loopback
/// address of its family, and IPv4 is preferred, because a dual-stack
/// `::` accepts IPv4 too where a `0.0.0.0` never accepts IPv6. A server
/// that listens on one specific address is reached there. Nothing listens
/// on no address.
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

/// Whether a request is a page navigation, the only kind that gets the
/// guide page. Scripts, `fetch`, and HMR pings get a short status instead:
/// HTML where they expect JSON or JavaScript fails in confusing ways.
///
/// `sec_fetch_mode` decides where the browser sent it; older clients do
/// not, and then `accept` does.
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
    let host = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let host = host.split('/').next().unwrap_or(host);
    let host = match host.rsplit_once(':') {
        // A port, not the tail of an IPv6 address.
        Some((before, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => before,
        _ => host,
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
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

/// One of the two headers a rewrite presents.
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

/// What became of one header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The browser did not send it, and none was invented.
    NotSent,
    /// The browser sent this, and the upstream is given it as it is.
    Kept(String),
    /// The browser sent one thing and the upstream is given another.
    Changed { sent: String, presented: String },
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

    /// The value the upstream is given, where it differs from what was sent.
    pub fn presented(&self) -> Option<&str> {
        match self {
            Outcome::Changed { presented, .. } => Some(presented),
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

    /// The headers the upstream is given other than as sent, with the
    /// value each is given.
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
    let changes_something = record.changes().next().is_some();
    changes_something.then_some(Presented { record })
}

impl Presented {
    /// Writes each changed header's value through `set`, and returns the
    /// record of what was done.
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
    /// The value `Access-Control-Allow-Origin` takes.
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

#[cfg(test)]
mod tests {
    use super::*;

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
        // The colons of an IPv6 address are not a port.
        assert_eq!(origin_host("http://[::1]/").as_deref(), Some("[::1]"));
        assert_eq!(origin_host("null"), None);
        assert_eq!(origin_host("https://"), None);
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
