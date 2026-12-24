//! jiyu's own DNS: it answers for the TLD jiyu assigns names under, and
//! for nothing else (ADR 0003).
//!
//! It exists because `/etc/resolver/<tld>` needs somewhere to point on a
//! machine whose resolver does not turn `*.localhost` into loopback by
//! itself. It is not a resolver for the machine: every name under the TLD
//! is loopback and that is the whole zone, so there is nothing to look up
//! and nothing is ever forwarded. A name outside the TLD is refused, which
//! is the only honest answer from a server that knows one zone.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use tokio::net::UdpSocket;

pub const PORT: u16 = 8453;

const TTL: u32 = 60;

const HEADER: usize = 12;

const MAX_QUERY: usize = 1232;

const MAX_NAME: usize = 255;

const TYPE_A: u16 = 1;
const TYPE_AAAA: u16 = 28;
const TYPE_ANY: u16 = 255;
const CLASS_IN: u16 = 1;
const CLASS_ANY: u16 = 255;

const NOERROR: u16 = 0;
const FORMERR: u16 = 1;
const NOTIMP: u16 = 4;
const REFUSED: u16 = 5;

/// The resolver file names `127.0.0.1`, so that is the only address a
/// query can arrive on, and binding anything wider would open a port to
/// the network for a server that answers with loopback addresses.
pub fn addr() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), PORT)
}

pub enum Started {
    Off,
    Serving(UdpSocket),
    Failed(String),
}

pub async fn start(tld: &'static str) -> Started {
    if !jiyu_platform::resolver::points_at(tld, PORT) {
        tracing::debug!(
            tld,
            file = %jiyu_platform::resolver::path(tld).display(),
            "nothing points at jiyu's DNS, so it is not listening"
        );
        return Started::Off;
    }
    match UdpSocket::bind(addr()).await {
        Ok(socket) => {
            tracing::info!(addr = %addr(), tld, "jiyu's DNS listening");
            Started::Serving(socket)
        }
        // The names keep resolving in Chrome, Firefox, and Edge, which do
        // not ask any resolver, so this is not the end of the daemon.
        Err(err) => {
            tracing::error!(
                addr = %addr(), %err,
                "jiyu's DNS could not listen, so *.{tld} resolves only in browsers that do it themselves; \
                 `lsof -nP -iUDP:{PORT}` names a program that holds the port, and `jiyu doctor` checks name resolution"
            );
            Started::Failed(err.to_string())
        }
    }
}

pub async fn serve(socket: UdpSocket, tld: &str) {
    let mut buf = [0u8; MAX_QUERY];
    loop {
        let (len, from) = match socket.recv_from(&mut buf).await {
            Ok(got) => got,
            Err(err) => {
                tracing::error!(
                    addr = %addr(),
                    %err,
                    "jiyu's DNS stopped reading, so the daemon stops; a daemon started at login starts again and answers for *.{tld}, and until then *.{tld} resolves only in browsers that do it themselves"
                );
                return;
            }
        };
        // The socket is bound to loopback, so this holds already; it is
        // here because the answer must never leave the machine, and that
        // is worth stating where the reply is sent rather than inferring
        // it from the bind above.
        if !from.ip().is_loopback() {
            continue;
        }
        let Some(reply) = answer(&buf[..len], tld) else {
            continue;
        };
        if let Err(err) = socket.send_to(&reply, from).await {
            tracing::debug!(%from, %err, "answering a DNS query failed");
        }
    }
}

/// The reply to one query, or `None` for a datagram that is not a question
/// jiyu can say anything about — those are dropped rather than answered,
/// because a reply that names no question tells the asker nothing.
pub fn answer(query: &[u8], tld: &str) -> Option<Vec<u8>> {
    let header = query.get(..HEADER)?;
    let id = [header[0], header[1]];
    let flags = u16::from_be_bytes([header[2], header[3]]);
    // Someone else's answer, arriving here by mistake: replying would only
    // bounce it back and forth.
    if flags & 0x8000 != 0 {
        return None;
    }
    let opcode = (flags >> 11) & 0xF;
    // Recursion desired is echoed because a resolver reads it back; what
    // matters is that recursion available stays off in [`reply`].
    let recursion_desired = flags & 0x0100;
    let respond = |rcode, question: &[u8], records: &[Vec<u8>]| {
        Some(reply(id, opcode, recursion_desired, rcode, question, records))
    };

    // An update or a notify is not something a zone of loopback addresses
    // has any answer for.
    if opcode != 0 {
        return respond(NOTIMP, &[], &[]);
    }
    let questions = u16::from_be_bytes([header[4], header[5]]);
    if questions != 1 {
        return respond(FORMERR, &[], &[]);
    }
    let Some(question) = parse_question(query) else {
        return respond(FORMERR, &[], &[]);
    };
    let asked = &query[HEADER..question.end];

    // Everything jiyu does not answer for is refused here, and this is the
    // only place a query can leave by: there is no path in this file that
    // asks anything else, so a name outside the TLD cannot be forwarded
    // even by accident (ADR 0003).
    let mine = question.class == CLASS_IN || question.class == CLASS_ANY;
    if !mine || !under(&question.labels, tld) {
        return respond(REFUSED, asked, &[]);
    }

    // Every name under the TLD is loopback, whatever is in front of it.
    // A type jiyu has nothing for — MX, TXT, and the HTTPS record macOS
    // asks for beside every A — gets an answer with no records, which is
    // how DNS says "this name exists and has none of those".
    let mut records = Vec::new();
    if question.kind == TYPE_A || question.kind == TYPE_ANY {
        records.push(record(TYPE_A, &Ipv4Addr::LOCALHOST.octets()));
    }
    if question.kind == TYPE_AAAA || question.kind == TYPE_ANY {
        records.push(record(TYPE_AAAA, &Ipv6Addr::LOCALHOST.octets()));
    }
    respond(NOERROR, asked, &records)
}

struct Question<'a> {
    labels: Vec<&'a [u8]>,
    kind: u16,
    class: u16,
    end: usize,
}

/// The one question of a query. `None` for anything that does not parse,
/// including a name carrying a compression pointer: a question never does,
/// and following one from an untrusted datagram is where DNS parsers go
/// wrong.
fn parse_question(query: &[u8]) -> Option<Question<'_>> {
    let mut at = HEADER;
    let mut labels = Vec::new();
    loop {
        let len = usize::from(*query.get(at)?);
        at += 1;
        if len == 0 {
            break;
        }
        if len > 63 {
            return None;
        }
        labels.push(query.get(at..at + len)?);
        at += len;
    }
    if at - HEADER > MAX_NAME {
        return None;
    }
    let fixed = query.get(at..at + 4)?;
    Some(Question {
        labels,
        kind: u16::from_be_bytes([fixed[0], fixed[1]]),
        class: u16::from_be_bytes([fixed[2], fixed[3]]),
        end: at + 4,
    })
}

/// Whether the name is the TLD or lies under it. Names are compared
/// without regard to case, as DNS requires.
fn under(labels: &[&[u8]], tld: &str) -> bool {
    let suffix: Vec<&str> = tld.split('.').filter(|label| !label.is_empty()).collect();
    if suffix.is_empty() || labels.len() < suffix.len() {
        return false;
    }
    labels[labels.len() - suffix.len()..]
        .iter()
        .zip(&suffix)
        .all(|(label, want)| label.eq_ignore_ascii_case(want.as_bytes()))
}

fn reply(
    id: [u8; 2],
    opcode: u16,
    recursion_desired: u16,
    rcode: u16,
    question: &[u8],
    records: &[Vec<u8>],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER + question.len() + records.len() * 16);
    out.extend_from_slice(&id);
    // An answer, to the question that was asked, authoritative because
    // jiyu is the only authority this zone has — and with recursion
    // available off, which is jiyu saying it will not go and ask anyone.
    let authoritative = if rcode == NOERROR { 0x0400 } else { 0 };
    let flags = 0x8000 | (opcode << 11) | authoritative | recursion_desired | rcode;
    out.extend_from_slice(&flags.to_be_bytes());
    out.extend_from_slice(&count(usize::from(!question.is_empty())));
    out.extend_from_slice(&count(records.len()));
    // No authority and no additional records: the zone is one suffix and
    // two addresses, and there is nothing else to say about it.
    out.extend_from_slice(&count(0));
    out.extend_from_slice(&count(0));
    out.extend_from_slice(question);
    for record in records {
        out.extend_from_slice(record);
    }
    out
}

/// One answer record for the name the question asked about, which is
/// written as a pointer back to it rather than spelled out again.
fn record(kind: u16, address: &[u8]) -> Vec<u8> {
    let length = u16::try_from(address.len()).expect("an address is 4 or 16 bytes");
    let mut out = Vec::with_capacity(12 + address.len());
    out.extend_from_slice(&[0xC0, 0x0C]);
    out.extend_from_slice(&kind.to_be_bytes());
    out.extend_from_slice(&CLASS_IN.to_be_bytes());
    out.extend_from_slice(&TTL.to_be_bytes());
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(address);
    out
}

fn count(n: usize) -> [u8; 2] {
    u16::try_from(n).unwrap_or(u16::MAX).to_be_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query(name: &str, kind: u16) -> Vec<u8> {
        let mut out = vec![0x12, 0x34, 0x01, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0];
        for label in name.split('.') {
            out.push(u8::try_from(label.len()).unwrap());
            out.extend_from_slice(label.as_bytes());
        }
        out.push(0);
        out.extend_from_slice(&kind.to_be_bytes());
        out.extend_from_slice(&CLASS_IN.to_be_bytes());
        out
    }

    fn rcode(reply: &[u8]) -> u16 {
        u16::from_be_bytes([reply[2], reply[3]]) & 0xF
    }

    fn answers(reply: &[u8]) -> u16 {
        u16::from_be_bytes([reply[6], reply[7]])
    }

    fn addresses(reply: &[u8]) -> Vec<IpAddr> {
        let question = parse_question(reply).expect("the question is echoed back");
        let mut at = question.end;
        let mut found = Vec::new();
        for _ in 0..answers(reply) {
            // name pointer (2), type (2), class (2), ttl (4), length (2)
            let kind = u16::from_be_bytes([reply[at + 2], reply[at + 3]]);
            let length = usize::from(u16::from_be_bytes([reply[at + 10], reply[at + 11]]));
            let data = &reply[at + 12..at + 12 + length];
            found.push(match kind {
                TYPE_A => IpAddr::from(<[u8; 4]>::try_from(data).unwrap()),
                TYPE_AAAA => IpAddr::from(<[u8; 16]>::try_from(data).unwrap()),
                other => panic!("an answer of type {other}"),
            });
            at += 12 + length;
        }
        found
    }

    fn flags(reply: &[u8]) -> u16 {
        u16::from_be_bytes([reply[2], reply[3]])
    }

    #[test]
    fn a_name_longer_than_255_octets_is_malformed_and_one_of_255_is_answered() {
        let long = format!("{0}.{0}.{0}.{0}.localhost", "a".repeat(63));
        let reply = answer(&query(&long, TYPE_A), "localhost").expect("a reply");
        assert_eq!(rcode(&reply), FORMERR);
        assert_eq!(answers(&reply), 0);

        let longest = format!("{0}.{0}.{0}.{1}.localhost", "a".repeat(63), "a".repeat(51));
        let asked = query(&longest, TYPE_A);
        assert_eq!(asked.len() - HEADER - 4, MAX_NAME);
        let reply = answer(&asked, "localhost").expect("a reply");
        assert_eq!(rcode(&reply), NOERROR);
        assert_eq!(addresses(&reply), [IpAddr::from(Ipv4Addr::LOCALHOST)]);
    }

    #[test]
    fn only_an_answer_for_the_zone_claims_authority() {
        let inside = answer(&query("shop.localhost", TYPE_A), "localhost").expect("a reply");
        assert_eq!(flags(&inside) & 0x0400, 0x0400);

        let outside = answer(&query("example.com", TYPE_A), "localhost").expect("a reply");
        assert_eq!(rcode(&outside), REFUSED);
        assert_eq!(
            flags(&outside) & 0x0400,
            0,
            "jiyu is no authority for example.com"
        );
    }

    #[test]
    fn every_name_under_the_tld_is_loopback() {
        for name in [
            "localhost",
            "shop.localhost",
            "main.shop.localhost",
            "src.main.shop.localhost",
            // DNS names are case-insensitive, and resolvers randomize case.
            "MaIn.ShOp.LocalHost",
        ] {
            let reply = answer(&query(name, TYPE_A), "localhost").expect("an answer");
            assert_eq!(rcode(&reply), NOERROR, "{name}");
            assert_eq!(addresses(&reply), [IpAddr::from(Ipv4Addr::LOCALHOST)], "{name}");

            let reply = answer(&query(name, TYPE_AAAA), "localhost").expect("an answer");
            assert_eq!(addresses(&reply), [IpAddr::from(Ipv6Addr::LOCALHOST)], "{name}");
        }
    }

    #[test]
    fn a_name_outside_the_tld_is_refused_and_never_looked_up() {
        for name in ["example.com", "localhost.example.com", "notlocalhost", "local"] {
            let reply = answer(&query(name, TYPE_A), "localhost").expect("an answer");
            assert_eq!(rcode(&reply), REFUSED, "{name}");
            assert_eq!(answers(&reply), 0, "{name}");
        }
        // Another TLD is answered for when jiyu assigns names under it,
        // which the config may one day do (ADR 0002).
        let reply = answer(&query("a.b.test", TYPE_A), "test").expect("an answer");
        assert_eq!(rcode(&reply), NOERROR);
    }

    #[test]
    fn a_type_the_zone_has_nothing_for_is_answered_with_no_records() {
        const TYPE_HTTPS: u16 = 65;
        for kind in [TYPE_HTTPS, 15, 16, 6] {
            let reply = answer(&query("shop.localhost", kind), "localhost").expect("an answer");
            assert_eq!(rcode(&reply), NOERROR, "type {kind}");
            assert_eq!(answers(&reply), 0, "type {kind}");
        }
        let reply = answer(&query("shop.localhost", TYPE_ANY), "localhost").expect("an answer");
        assert_eq!(answers(&reply), 2);
    }

    #[test]
    fn the_reply_carries_the_query_back_with_recursion_unavailable() {
        let asked = query("main.shop.localhost", TYPE_A);
        let reply = answer(&asked, "localhost").expect("an answer");
        assert_eq!(reply[..2], asked[..2], "the id is the asker's");
        let flags = u16::from_be_bytes([reply[2], reply[3]]);
        assert_eq!(flags & 0x8000, 0x8000, "a response");
        assert_eq!(flags & 0x0400, 0x0400, "authoritative");
        assert_eq!(flags & 0x0080, 0, "recursion is not available");
        assert_eq!(flags & 0x0100, 0x0100, "recursion desired is echoed");
        assert_eq!(u16::from_be_bytes([reply[4], reply[5]]), 1);
        let question = &reply[HEADER..parse_question(&reply).unwrap().end];
        assert_eq!(question, &asked[HEADER..]);
    }

    #[test]
    fn what_is_not_a_question_is_dropped_or_called_malformed() {
        assert!(answer(&[], "localhost").is_none());
        assert!(answer(&[0x12, 0x34], "localhost").is_none());
        let mut response = query("shop.localhost", TYPE_A);
        response[2] |= 0x80;
        assert!(
            answer(&response, "localhost").is_none(),
            "an answer, not a question"
        );

        let cut = query("shop.localhost", TYPE_A);
        let reply = answer(&cut[..16], "localhost").expect("a reply");
        assert_eq!(rcode(&reply), FORMERR);

        let mut two = query("shop.localhost", TYPE_A);
        two[5] = 2;
        assert_eq!(rcode(&answer(&two, "localhost").expect("a reply")), FORMERR);

        let mut update = query("shop.localhost", TYPE_A);
        update[2] |= 5 << 3;
        assert_eq!(rcode(&answer(&update, "localhost").expect("a reply")), NOTIMP);
    }

    #[test]
    fn a_question_in_another_class_is_refused() {
        let mut chaos = query("shop.localhost", TYPE_A);
        let class = chaos.len() - 2;
        chaos[class..].copy_from_slice(&3u16.to_be_bytes());
        assert_eq!(rcode(&answer(&chaos, "localhost").expect("a reply")), REFUSED);
    }

    #[test]
    fn it_answers_on_loopback_at_the_port_the_resolver_file_names() {
        assert!(addr().ip().is_loopback());
        assert_eq!(addr().port(), PORT);
        assert!(jiyu_platform::resolver::contents("localhost", PORT).contains(&PORT.to_string()));
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::*;

    const ASKED_HEADER: [u8; HEADER] = [0xab, 0xcd, 0x01, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0];

    fn label() -> impl Strategy<Value = Vec<u8>> {
        prop::collection::vec(any::<u8>(), 1..=63)
    }

    fn question(labels: &[Vec<u8>], kind: u16, class: u16) -> Vec<u8> {
        let mut out = ASKED_HEADER.to_vec();
        for label in labels {
            out.push(u8::try_from(label.len()).unwrap());
            out.extend_from_slice(label);
        }
        out.push(0);
        out.extend_from_slice(&kind.to_be_bytes());
        out.extend_from_slice(&class.to_be_bytes());
        out
    }

    fn rcode(reply: &[u8]) -> u16 {
        u16::from_be_bytes([reply[2], reply[3]]) & 0xF
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 512, ..ProptestConfig::default() })]

        #[test]
        fn any_datagram_is_dropped_or_answered_as_a_reply_to_it(
            datagram in prop_oneof![
                prop::collection::vec(any::<u8>(), 0..64),
                prop::collection::vec(any::<u8>(), 0..64).prop_map(|tail| [&ASKED_HEADER[..], &tail].concat()),
            ],
        ) {
            if let Some(reply) = answer(&datagram, "localhost") {
                prop_assert!(reply.len() >= HEADER);
                prop_assert_eq!(&reply[..2], &datagram[..2]);
                prop_assert!(reply[2] & 0x80 != 0);
                prop_assert_eq!(reply[3] & 0x80, 0);
            }
        }

        #[test]
        fn a_question_is_answered_for_the_tld_alone_whatever_its_case(
            labels in prop::collection::vec(label(), 0..4),
            tld in prop_oneof![Just("localhost"), Just("test"), Just("internal")],
            upper in any::<bool>(),
            asked in prop_oneof![Just("localhost"), Just("test"), Just("internal"), Just("com")],
            kind in any::<u16>(),
        ) {
            let mut name = labels;
            let written = if upper { asked.to_ascii_uppercase() } else { asked.to_owned() };
            name.push(written.into_bytes());
            let query = question(&name, kind, CLASS_IN);
            let reply = answer(&query, tld).unwrap();
            prop_assert_eq!(&reply[HEADER..query.len()], &query[HEADER..]);
            let expected = if asked == tld { NOERROR } else { REFUSED };
            prop_assert_eq!(rcode(&reply), expected);
        }

        #[test]
        fn a_question_cut_short_is_called_malformed(
            labels in prop::collection::vec(label(), 1..4),
            cut in any::<prop::sample::Index>(),
        ) {
            let query = question(&labels, TYPE_A, CLASS_IN);
            let short = &query[..HEADER + cut.index(query.len() - HEADER)];
            let reply = answer(short, "localhost").unwrap();
            prop_assert_eq!(rcode(&reply), FORMERR);
        }
    }
}
