use std::net::SocketAddr;

use hyper::Uri;
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};

pub(super) const HOPS_HEADER: &str = "x-jiyu-hops";

const HOP_BY_HOP: &[&str] = &[
    "connection",
    "proxy-connection",
    "keep-alive",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "http2-settings",
];

pub(super) fn hops(headers: &HeaderMap) -> u32 {
    header_text(headers, HOPS_HEADER)
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

pub(crate) fn wants_upgrade(headers: &HeaderMap) -> bool {
    upgrade_protocols(headers).is_some()
        && connection_tokens(headers).any(|t| t.eq_ignore_ascii_case("upgrade"))
}

fn upgrade_protocols(headers: &HeaderMap) -> Option<HeaderValue> {
    let kept: Vec<&str> = headers
        .get_all(header::UPGRADE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .filter(|t| {
            !t.is_empty()
                && !t
                    .split('/')
                    .next()
                    .is_some_and(|name| name.trim().eq_ignore_ascii_case("h2c"))
        })
        .collect();
    if kept.is_empty() {
        return None;
    }
    HeaderValue::from_str(&kept.join(", ")).ok()
}

fn connection_tokens(headers: &HeaderMap) -> impl Iterator<Item = &str> {
    headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
}

pub(crate) fn strip_hop_by_hop(headers: &mut HeaderMap, keep_upgrade: bool) {
    let named: Vec<HeaderName> = connection_tokens(headers)
        .filter_map(|t| HeaderName::try_from(t).ok())
        .collect();
    let upgrade = keep_upgrade.then(|| upgrade_protocols(headers)).flatten();
    for name in named {
        headers.remove(name);
    }
    for name in HOP_BY_HOP {
        headers.remove(*name);
    }
    if let Some(upgrade) = upgrade {
        headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
        headers.insert(header::UPGRADE, upgrade);
    }
}

pub(super) fn join_cookie_crumbs(headers: &mut HeaderMap) {
    let mut crumbs = headers.get_all(header::COOKIE).iter();
    let (Some(first), Some(_)) = (crumbs.next(), crumbs.next()) else {
        return;
    };
    let mut joined = first.as_bytes().to_vec();
    for crumb in headers.get_all(header::COOKIE).iter().skip(1) {
        joined.extend_from_slice(b"; ");
        joined.extend_from_slice(crumb.as_bytes());
    }
    if let Ok(value) = HeaderValue::from_bytes(&joined) {
        headers.insert(header::COOKIE, value);
    }
}

const CLIENT_FORWARDING: &[&str] = &[
    "x-forwarded-for",
    "forwarded",
    "x-real-ip",
    "client-ip",
    "x-client-ip",
    "true-client-ip",
    "cf-connecting-ip",
    "fastly-client-ip",
    "x-cluster-client-ip",
    "x-forwarded",
    "forwarded-for",
    "x-forwarded-port",
    "x-forwarded-prefix",
    "x-forwarded-server",
    "x-forwarded-scheme",
    "x-forwarded-ssl",
    "x-forwarded-host",
    "x-forwarded-proto",
    "x-original-forwarded-for",
    "x-remote-addr",
    "x-originating-ip",
    "x-proxyuser-ip",
    "x-forwarded-user",
    "x-forwarded-client-cert",
];

fn claims_client_identity(name: &HeaderName) -> bool {
    let name = name.as_str().replace(['_', '.'], "-");
    CLIENT_FORWARDING.contains(&name.as_str())
}

pub(super) fn append_forwarded_for(headers: &mut HeaderMap, peer: SocketAddr) {
    if !peer.ip().to_canonical().is_loopback() {
        let claimed: Vec<HeaderName> = headers
            .keys()
            .filter(|name| claims_client_identity(name))
            .cloned()
            .collect();
        for name in claimed {
            headers.remove(name);
        }
    }
    let mut chain: Vec<&str> = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect();
    let ip = peer.ip().to_canonical().to_string();
    chain.push(&ip);
    let value = chain.join(", ");
    if let Ok(value) = HeaderValue::try_from(value) {
        headers.insert("x-forwarded-for", value);
    }
}

pub(crate) fn header_text(headers: &HeaderMap, name: impl header::AsHeaderName) -> Option<&str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

pub(crate) fn path_and_query(uri: &Uri) -> &str {
    uri.path_and_query()
        .map_or("/", hyper::http::uri::PathAndQuery::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hop_by_hop_headers_are_removed_including_those_named_in_connection() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONNECTION,
            HeaderValue::from_static("keep-alive, x-secret"),
        );
        headers.insert("x-secret", HeaderValue::from_static("1"));
        headers.insert("keep-alive", HeaderValue::from_static("timeout=5"));
        headers.insert(header::ACCEPT, HeaderValue::from_static("*/*"));
        strip_hop_by_hop(&mut headers, false);
        assert_eq!(headers.len(), 1);
        assert!(headers.contains_key(header::ACCEPT));
    }

    #[test]
    fn cookie_crumbs_are_joined_into_one_header_in_their_order() {
        let mut headers = HeaderMap::new();
        for crumb in ["a=1", "sessionid=2", "theme=dark"] {
            headers.append(header::COOKIE, HeaderValue::from_static(crumb));
        }
        headers.insert(header::ACCEPT, HeaderValue::from_static("*/*"));
        join_cookie_crumbs(&mut headers);
        let cookies: Vec<_> = headers.get_all(header::COOKIE).iter().collect();
        assert_eq!(cookies, ["a=1; sessionid=2; theme=dark"]);
        assert_eq!(headers[header::ACCEPT], "*/*");

        let mut one = HeaderMap::new();
        one.insert(header::COOKIE, HeaderValue::from_static("a=1; b=2"));
        join_cookie_crumbs(&mut one);
        assert_eq!(
            one.get_all(header::COOKIE).iter().collect::<Vec<_>>(),
            ["a=1; b=2"]
        );

        let mut none = HeaderMap::new();
        join_cookie_crumbs(&mut none);
        assert!(none.is_empty());
    }

    #[test]
    fn upgrade_headers_survive_for_an_upgrade() {
        let mut headers = HeaderMap::new();
        headers.insert(header::CONNECTION, HeaderValue::from_static("Upgrade"));
        headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
        assert!(wants_upgrade(&headers));
        strip_hop_by_hop(&mut headers, true);
        assert_eq!(headers[header::UPGRADE], "websocket");
        assert_eq!(headers[header::CONNECTION], "upgrade");
    }

    #[test]
    fn an_upgrade_needs_both_headers_to_agree() {
        let headers = |pairs: &[(HeaderName, &str)]| {
            let mut headers = HeaderMap::new();
            for (name, value) in pairs {
                headers.append(name.clone(), HeaderValue::from_str(value).unwrap());
            }
            headers
        };

        assert!(wants_upgrade(&headers(&[
            (header::UPGRADE, "websocket"),
            (header::CONNECTION, "Upgrade"),
        ])));
        assert!(wants_upgrade(&headers(&[
            (header::UPGRADE, "websocket"),
            (header::CONNECTION, "keep-alive, Upgrade"),
        ])));
        assert!(!wants_upgrade(&headers(&[(header::UPGRADE, "websocket")])));
        assert!(!wants_upgrade(&headers(&[(header::CONNECTION, "Upgrade")])));
        assert!(!wants_upgrade(&headers(&[
            (header::UPGRADE, "websocket"),
            (header::CONNECTION, "keep-alive"),
        ])));
        assert!(!wants_upgrade(&HeaderMap::new()));
    }

    fn sent_by_client() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.append("x-forwarded-for", HeaderValue::from_static("127.0.0.1"));
        headers.append("x-forwarded-for", HeaderValue::from_static("10.0.0.9"));
        headers.insert("forwarded", HeaderValue::from_static("for=127.0.0.1;proto=https"));
        headers.insert("x-real-ip", HeaderValue::from_static("127.0.0.1"));
        headers.insert("client-ip", HeaderValue::from_static("127.0.0.1"));
        headers.insert("x-client-ip", HeaderValue::from_static("127.0.0.1"));
        headers.insert("true-client-ip", HeaderValue::from_static("127.0.0.1"));
        headers.insert("cf-connecting-ip", HeaderValue::from_static("127.0.0.1"));
        headers.insert("fastly-client-ip", HeaderValue::from_static("127.0.0.1"));
        headers.insert("x-cluster-client-ip", HeaderValue::from_static("127.0.0.1"));
        headers.insert("x-forwarded", HeaderValue::from_static("for=127.0.0.1"));
        headers.insert("forwarded-for", HeaderValue::from_static("127.0.0.1"));
        headers.insert("x-forwarded-port", HeaderValue::from_static("443"));
        headers.insert("x-forwarded-prefix", HeaderValue::from_static("//evil.example"));
        headers.insert("x-forwarded-server", HeaderValue::from_static("evil.example"));
        headers.insert("x-forwarded-scheme", HeaderValue::from_static("https"));
        headers.insert("x-forwarded-ssl", HeaderValue::from_static("on"));
        headers.insert("x-forwarded-host", HeaderValue::from_static("evil.example"));
        headers.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        headers
    }

    #[test]
    fn a_lan_peer_reaches_the_dev_server_as_itself_and_nothing_it_claims_about_proxies() {
        let mut headers = sent_by_client();
        append_forwarded_for(&mut headers, SocketAddr::from(([192, 168, 1, 23], 50000)));
        let names: Vec<&str> = headers.keys().map(HeaderName::as_str).collect();
        assert_eq!(names, ["x-forwarded-for"]);
        assert_eq!(header_text(&headers, "x-forwarded-for"), Some("192.168.1.23"));
    }

    #[test]
    fn a_lan_peer_cannot_slip_identity_headers_past_under_other_spellings() {
        let mut headers = HeaderMap::new();
        for name in [
            "X_Forwarded_For",
            "X.Forwarded.For",
            "X-Forwarded_For",
            "X_Real_IP",
            "True.Client.IP",
            "X-Original-Forwarded-For",
            "X-Remote-Addr",
            "X-Originating-IP",
            "X-ProxyUser-IP",
            "X-Forwarded-User",
            "X-Forwarded-Client-Cert",
            "X_Forwarded_Client_Cert",
        ] {
            headers.insert(
                HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_static("127.0.0.1"),
            );
        }
        headers.insert("accept", HeaderValue::from_static("text/html"));
        append_forwarded_for(&mut headers, SocketAddr::from(([192, 168, 1, 23], 50000)));
        let mut names: Vec<&str> = headers.keys().map(HeaderName::as_str).collect();
        names.sort_unstable();
        assert_eq!(names, ["accept", "x-forwarded-for"]);
        assert_eq!(header_text(&headers, "x-forwarded-for"), Some("192.168.1.23"));
    }

    #[test]
    fn a_loopback_peer_keeps_identity_headers_under_other_spellings() {
        let mut headers = HeaderMap::new();
        headers.insert("x_real_ip", HeaderValue::from_static("10.0.0.9"));
        headers.insert("x-originating-ip", HeaderValue::from_static("10.0.0.9"));
        append_forwarded_for(&mut headers, SocketAddr::from(([127, 0, 0, 1], 50000)));
        assert_eq!(header_text(&headers, "x_real_ip"), Some("10.0.0.9"));
        assert_eq!(header_text(&headers, "x-originating-ip"), Some("10.0.0.9"));
    }

    #[test]
    fn a_lan_peer_seen_as_a_mapped_ipv6_address_is_still_not_loopback() {
        let mut headers = sent_by_client();
        let peer: SocketAddr = "[::ffff:192.168.1.23]:50000".parse().unwrap();
        append_forwarded_for(&mut headers, peer);
        assert_eq!(headers.len(), 1);
        assert_eq!(header_text(&headers, "x-forwarded-for"), Some("192.168.1.23"));
    }

    #[test]
    fn a_loopback_peer_keeps_its_forwarding_headers_and_the_chain_grows() {
        for peer in ["127.0.0.1:50000", "[::1]:50000", "[::ffff:127.0.0.1]:50000"] {
            let mut headers = sent_by_client();
            let peer: SocketAddr = peer.parse().unwrap();
            append_forwarded_for(&mut headers, peer);
            let chain = format!("127.0.0.1, 10.0.0.9, {}", peer.ip().to_canonical());
            assert_eq!(header_text(&headers, "x-forwarded-for"), Some(chain.as_str()));
            assert_eq!(header_text(&headers, "x-real-ip"), Some("127.0.0.1"));
            assert_eq!(
                header_text(&headers, "x-forwarded-prefix"),
                Some("//evil.example")
            );
            assert_eq!(headers.keys_len(), sent_by_client().keys_len());
        }
    }
}
