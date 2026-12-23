//! The answer check and the proxy's decisions, as properties
//! (docs/design/README.md, 開発サーバーの判定 and 転送), tried over
//! whatever a generator makes.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use jiyu_core::health::{self, Check, Health, Item};
use jiyu_core::probe::{self, Answer, MAX_INTERVAL, Next, NotHttp, Pending, Verdict};
use jiyu_core::proxy::{self, Header, Outcome};
use jiyu_core::rewrite::Rewrite;
use jiyu_core::server::Scheme;
use proptest::prelude::*;

// ---------------------------------------------------------------------------
// The answer check

fn any_answer() -> impl Strategy<Value = Answer> {
    prop_oneof![
        Just(Answer::Http(Scheme::Http)),
        Just(Answer::Http(Scheme::Https)),
        Just(Answer::NotHttp(NotHttp::SpeaksFirst)),
        Just(Answer::NotHttp(NotHttp::Answered)),
        Just(Answer::Unknown),
    ]
}

fn pending_after(n: u32) -> Pending {
    let mut pending = Pending::new();
    for _ in 0..n {
        match probe::step(pending, Answer::Unknown) {
            Next::Again { pending: next, .. } => pending = next,
            Next::Decided(_) => unreachable!("nothing was learned"),
        }
    }
    pending
}

proptest! {
    #[test]
    fn only_an_answer_decides(unanswered in 0u32..200, answer in any_answer()) {
        let pending = pending_after(unanswered);
        let next = probe::step(pending, answer);
        match answer {
            Answer::Http(scheme) => prop_assert_eq!(next, Next::Decided(Verdict::Web(scheme))),
            Answer::NotHttp(why) => prop_assert_eq!(next, Next::Decided(Verdict::NotHttp(why))),
            Answer::Unknown => {
                let Next::Again { pending: next, .. } = next else {
                    prop_assert!(false, "nothing was learned, and a verdict was given");
                    unreachable!()
                };
                prop_assert_eq!(next.unanswered(), unanswered + 1);
            }
        }
    }

    #[test]
    fn the_interval_grows_and_stays_within_its_cap(unanswered in 0u32..200) {
        let now = pending_after(unanswered).interval();
        let later = pending_after(unanswered + 1).interval();
        prop_assert!(now <= later, "{now:?} then {later:?}");
        prop_assert!(later <= MAX_INTERVAL);
        prop_assert!(now >= probe::FAST_INTERVAL);
        if unanswered <= probe::FAST_CHECKS {
            prop_assert_eq!(now, probe::FAST_INTERVAL);
        }
    }
}

// ---------------------------------------------------------------------------
// The address a listener is reached on

fn any_ip() -> impl Strategy<Value = IpAddr> {
    prop_oneof![
        Just(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
        Just(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        Just(IpAddr::V6(Ipv6Addr::UNSPECIFIED)),
        Just(IpAddr::V6(Ipv6Addr::LOCALHOST)),
        any::<[u8; 3]>().prop_map(|[b, c, d]| IpAddr::V4(Ipv4Addr::new(127, b, c, d))),
        any::<[u8; 4]>().prop_map(|o| IpAddr::V4(o.into())),
        any::<[u16; 8]>().prop_map(|s| IpAddr::V6(s.into())),
    ]
}

proptest! {
    #[test]
    fn a_listener_is_reached_where_it_can_be_connected_to(
        port in any::<u16>(),
        addrs in proptest::collection::btree_set(any_ip(), 0..4),
    ) {
        let reached = proxy::connect_address(port, addrs.iter().copied());
        if addrs.is_empty() {
            prop_assert_eq!(reached, None);
            return Ok(());
        }
        let reached = reached.expect("a listener is reachable");
        prop_assert_eq!(reached.port(), port);
        let v4 = addrs
            .iter()
            .any(|ip| *ip == IpAddr::V4(Ipv4Addr::LOCALHOST) || *ip == IpAddr::V4(Ipv4Addr::UNSPECIFIED));
        let v6 = addrs.iter().any(|ip| ip.is_ipv6() && (ip.is_loopback() || ip.is_unspecified()));
        if v4 {
            prop_assert_eq!(reached.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
        } else if v6 {
            prop_assert_eq!(reached.ip(), IpAddr::V6(Ipv6Addr::LOCALHOST));
        } else {
            prop_assert!(addrs.contains(&reached.ip()), "{reached} is not one the server listens on");
            if addrs.iter().any(IpAddr::is_loopback) {
                prop_assert!(reached.ip().is_loopback(), "{reached} is not on loopback");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// What the upstream is shown

fn any_url() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("https://shop.localhost".to_owned()),
        Just("https://shop.localhost/cart".to_owned()),
        Just("http://localhost:1111".to_owned()),
        Just("http://localhost:1111/".to_owned()),
        Just("https://api.main.shop.localhost/x?y=1".to_owned()),
    ]
}

fn any_rewrite() -> impl Strategy<Value = Rewrite> {
    (proptest::option::of(any_url()), proptest::option::of(any_url())).prop_map(|(origin, referer)| Rewrite {
        origin,
        referer,
        ..Rewrite::default()
    })
}

proptest! {
    #[test]
    fn the_referer_is_presented_whatever_the_origin(
        pinned in any_url(),
        origin in proptest::option::of(any_url()),
        referer in any_url(),
    ) {
        let rewrite = Rewrite { referer: Some(pinned.clone()), ..Rewrite::default() };
        let presented = proxy::present(&rewrite, origin.as_deref(), Some(&referer));
        let shown = presented
            .map(|p| p.apply(|_, _| {}))
            .and_then(|record| record.of(Header::Referer).presented().map(str::to_owned))
            .unwrap_or(referer);
        prop_assert_eq!(shown, pinned);
    }

    #[test]
    fn what_is_presented_is_what_is_recorded(
        rewrite in any_rewrite(),
        origin in proptest::option::of(any_url()),
        referer in proptest::option::of(any_url()),
    ) {
        let expected: Vec<(Header, String)> = [
            (Header::Origin, rewrite.origin.as_deref(), origin.as_deref()),
            (Header::Referer, rewrite.referer.as_deref(), referer.as_deref()),
        ]
        .into_iter()
        .filter_map(|(header, wanted, sent)| {
            let (wanted, sent) = (wanted?, sent?);
            (wanted != sent).then(|| (header, wanted.to_owned()))
        })
        .collect();
        match proxy::present(&rewrite, origin.as_deref(), referer.as_deref()) {
            None => prop_assert!(expected.is_empty(), "a change was due and nothing was presented"),
            Some(presented) => {
                let mut set = Vec::new();
                let record = presented.apply(|header, value| set.push((header, value.to_owned())));
                let recorded: Vec<(Header, String)> = record
                    .changes()
                    .map(|(header, value)| (header, value.to_owned()))
                    .collect();
                prop_assert_eq!(&recorded, &expected);
                prop_assert_eq!(&set, &expected);
                // The record says of each header what was sent, so a reader
                // can tell a header that was kept from one that never came.
                for (header, sent) in [(Header::Origin, &origin), (Header::Referer, &referer)] {
                    let outcome = record.of(header);
                    match sent {
                        None => prop_assert_eq!(outcome, &Outcome::NotSent),
                        Some(sent) => match outcome {
                            Outcome::Kept(kept) => prop_assert_eq!(kept, sent),
                            Outcome::Changed { sent: was, .. } => prop_assert_eq!(was, sent),
                            Outcome::NotSent | Outcome::Added { .. } => {
                                prop_assert!(false, "a header that was sent is recorded as not sent");
                            }
                        },
                    }
                }
            }
        }
    }

    #[test]
    fn the_answer_varies_on_the_origin_once(
        browser in any_url(),
        allows in any::<bool>(),
        vary in proptest::collection::vec(
            prop_oneof![Just("Origin"), Just("origin"), Just(" ORIGIN "), Just("Accept-Encoding"), Just("Cookie")],
            0..3,
        ),
    ) {
        let reflection = proxy::reflect(&browser, allows, vary.iter().copied());
        if !allows {
            prop_assert_eq!(reflection, None);
            return Ok(());
        }
        let reflection = reflection.expect("an answer that allows an origin is reflected");
        prop_assert_eq!(reflection.allow_origin, browser);
        let varied = vary.iter().any(|f| f.trim().eq_ignore_ascii_case("origin"));
        prop_assert_eq!(reflection.add_vary, !varied);
    }

    #[test]
    fn an_allowance_names_only_the_page_that_asked(
        browser in any_url(),
        preflight in proptest::option::of((
            prop_oneof![Just("GET"), Just("PUT"), Just("DELETE")],
            proptest::option::of(prop_oneof![Just(""), Just("content-type"), Just("authorization, x-csrf")]),
        )),
    ) {
        let asked = preflight.map(|(method, headers)| proxy::Preflight { method, headers });
        let mut set = Vec::new();
        let granted = proxy::allow(&browser, asked).apply(|name, value| set.push((name, value.to_owned())));
        prop_assert_eq!(&granted.origin, &browser);
        prop_assert_eq!(granted.preflight, asked.is_some());
        let value = |name: &str| set.iter().find(|(n, _)| *n == name).map(|(_, v)| v.clone());
        prop_assert_eq!(value("access-control-allow-origin"), Some(browser));
        prop_assert_eq!(value("access-control-allow-credentials"), Some("true".to_owned()));
        prop_assert_eq!(value("access-control-allow-methods"), asked.map(|a| a.method.to_owned()));
        let headers = asked.and_then(|a| a.headers).filter(|h| !h.is_empty()).map(str::to_owned);
        prop_assert_eq!(value("access-control-allow-headers"), headers);
        prop_assert!(set.iter().all(|(_, v)| v != "*"), "never a wildcard");
    }
}

// ---------------------------------------------------------------------------
// The browser's copy of a page (#271)

fn any_field() -> impl Strategy<Value = String> {
    prop_oneof![
        Just("Cache-Control".to_owned()),
        Just("cache-control".to_owned()),
        Just("EXPIRES".to_owned()),
        Just("expires".to_owned()),
        Just("last-modified".to_owned()),
        Just("etag".to_owned()),
        Just("pragma".to_owned()),
        Just("x-cache-control".to_owned()),
        "[a-z-]{0,16}",
    ]
}

proptest! {
    #[test]
    fn a_page_is_asked_for_again_unless_its_dev_server_said_how_to_keep_it(
        navigation in any::<bool>(),
        fields in proptest::collection::vec(any_field(), 0..6),
    ) {
        let said = fields
            .iter()
            .any(|f| ["cache-control", "expires"].contains(&f.to_ascii_lowercase().as_str()));
        let added = proxy::revalidation(navigation, fields.iter().map(String::as_str));
        prop_assert_eq!(added, (navigation && !said).then_some("no-cache"));
    }
}

// ---------------------------------------------------------------------------
// The interception port held by another program (ADR 0042)

proptest! {
    #[test]
    fn a_held_interception_port_costs_something_only_while_a_domain_is_declared(
        steps in proptest::collection::vec((any::<bool>(), any::<bool>()), 0..20),
    ) {
        let mut health = Health::default();
        for (held, declared) in steps {
            let check = if held {
                health::interception_held("port 8481 is held by node (pid 4121)".to_owned(), declared)
            } else {
                Check::Ok
            };
            let notice = health.report(Item::Interception, check);
            let shown = health.problems().iter().any(|row| row.item == Item::Interception);
            prop_assert_eq!(shown, held && declared, "jiyu ls shows it only while it costs something");
            prop_assert!(notice.is_none() || (held && declared), "{:?}", notice);
            let row = health.statuses().into_iter().find(|row| row.item == Item::Interception);
            prop_assert_eq!(row.map(|row| row.ok), Some(!held), "jiyu doctor reads it, declared or not");
        }
    }
}
