//! jiyu's DNS over a real socket (ADR 0003).
//!
//! The machine jiyu is developed on resolves `*.localhost` natively, so
//! `/etc/resolver` is never written here and the path this test covers is
//! never walked by hand. What can be proved without touching the machine
//! is the part that matters: bind the server, ask it over UDP exactly as
//! macOS's resolver would, and read the datagram that comes back.
//!
//! The queries are built and the answers parsed here by hand rather than
//! through the server's own encoder, so that this says what is on the
//! wire and not merely that jiyu agrees with itself.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use tokio::net::UdpSocket;

const TYPE_A: u16 = 1;
const TYPE_AAAA: u16 = 28;
/// The record macOS asks for beside every address since Ventura.
const TYPE_HTTPS: u16 = 65;
const CLASS_IN: u16 = 1;

const NOERROR: u16 = 0;
const REFUSED: u16 = 5;

/// A DNS query as a resolver sends one: one question, recursion desired.
fn query(id: u16, name: &str, kind: u16) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&0x0100u16.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    for label in name.split('.') {
        out.push(u8::try_from(label.len()).unwrap());
        out.extend_from_slice(label.as_bytes());
    }
    out.push(0);
    out.extend_from_slice(&kind.to_be_bytes());
    out.extend_from_slice(&CLASS_IN.to_be_bytes());
    out
}

struct Reply {
    id: u16,
    rcode: u16,
    addresses: Vec<IpAddr>,
}

fn parse(reply: &[u8]) -> Reply {
    let id = u16::from_be_bytes([reply[0], reply[1]]);
    let flags = u16::from_be_bytes([reply[2], reply[3]]);
    assert_eq!(flags & 0x8000, 0x8000, "a response");
    assert_eq!(flags & 0x0080, 0, "recursion is not available: jiyu asks nobody");
    let answers = u16::from_be_bytes([reply[6], reply[7]]);
    // Past the question, whose name is spelled out in full.
    let mut at = 12;
    while reply[at] != 0 {
        at += 1 + usize::from(reply[at]);
    }
    at += 1 + 4;
    let mut addresses = Vec::new();
    for _ in 0..answers {
        assert_eq!(
            &reply[at..at + 2],
            &[0xC0, 0x0C],
            "the name points at the question"
        );
        let kind = u16::from_be_bytes([reply[at + 2], reply[at + 3]]);
        let length = usize::from(u16::from_be_bytes([reply[at + 10], reply[at + 11]]));
        let data = &reply[at + 12..at + 12 + length];
        addresses.push(match kind {
            TYPE_A => IpAddr::from(<[u8; 4]>::try_from(data).unwrap()),
            TYPE_AAAA => IpAddr::from(<[u8; 16]>::try_from(data).unwrap()),
            other => panic!("an answer of type {other}"),
        });
        at += 12 + length;
    }
    Reply {
        id,
        rcode: flags & 0xF,
        addresses,
    }
}

/// jiyu's DNS on a port of its own, and a client to ask it with.
async fn running() -> (SocketAddr, UdpSocket) {
    let server = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let at = server.local_addr().unwrap();
    assert!(
        at.ip().is_loopback(),
        "the DNS answers on loopback and nowhere else"
    );
    tokio::spawn(jiyu::daemon::dns::serve(server, "localhost"));
    let client = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    client.connect(at).await.unwrap();
    (at, client)
}

async fn ask(client: &UdpSocket, question: &[u8]) -> Reply {
    client.send(question).await.unwrap();
    let mut buf = [0u8; 512];
    let len = tokio::time::timeout(Duration::from_secs(5), client.recv(&mut buf))
        .await
        .expect("jiyu's DNS answered")
        .unwrap();
    parse(&buf[..len])
}

/// What a machine that cannot resolve these names by itself gets once
/// `/etc/resolver/localhost` sends them here: every name under the TLD,
/// at any depth, on both address families.
#[tokio::test]
async fn it_answers_every_name_under_the_tld_with_loopback() {
    let (_, client) = running().await;

    for (id, name) in ["localhost", "shop.localhost", "src.main.shop.localhost"]
        .into_iter()
        .enumerate()
    {
        let id = u16::try_from(id).unwrap() + 1;
        let reply = ask(&client, &query(id, name, TYPE_A)).await;
        assert_eq!(reply.id, id, "the answer is to the question that was asked");
        assert_eq!(reply.rcode, NOERROR, "{name}");
        assert_eq!(reply.addresses, [IpAddr::from(Ipv4Addr::LOCALHOST)], "{name}");

        let reply = ask(&client, &query(id, name, TYPE_AAAA)).await;
        assert_eq!(reply.addresses, [IpAddr::from(Ipv6Addr::LOCALHOST)], "{name}");
    }
}

/// The half of this that is a promise rather than a feature: jiyu's DNS is
/// not a resolver for the machine. It refuses a name it does not own
/// instead of asking anyone, and a type it has nothing for comes back as a
/// name that exists with no such record — so nothing is ever sent
/// elsewhere on the strength of a query arriving here.
#[tokio::test]
async fn it_refuses_what_it_does_not_answer_for_and_forwards_nothing() {
    let (_, client) = running().await;

    for name in ["example.com", "localhost.example.com", "apple.com"] {
        let reply = ask(&client, &query(7, name, TYPE_A)).await;
        assert_eq!(reply.rcode, REFUSED, "{name}");
        assert!(reply.addresses.is_empty(), "{name}");
    }

    let reply = ask(&client, &query(8, "shop.localhost", TYPE_HTTPS)).await;
    assert_eq!(reply.rcode, NOERROR);
    assert!(
        reply.addresses.is_empty(),
        "the name exists and has no HTTPS record"
    );
}
