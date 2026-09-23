//! What the proxy does once instead of once for every request
//! (requirements: 応答性).
//!
//! `tests/latency.rs` measures what the proxy adds to a round trip, and its
//! verdict has to be a timing, which on a machine with builds running in
//! other windows means a median rather than the 99th percentile the
//! requirement names, and nothing at all for the paths whose cost is a TLS
//! handshake unless the build is optimized (#113).
//!
//! What would actually push those timings up, though, is not itself a
//! timing. It is work that stops being done once and starts being done
//! every time: a leaf certificate minted per handshake instead of per name,
//! a session that no longer resumes, a connection to the dev server opened
//! per request instead of kept. Each of those is a count. A count is the
//! same on a busy machine as on a quiet one and the same in either build,
//! so these are ordinary tests that run with the rest and are exact.
//!
//! What they do not cover is a change that makes every request slower while
//! leaving all three counts alone — the measurement is still what watches
//! for that, and still the only thing that can.

mod common;

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::{HOST_NAME, body_text, dev_server, dev_server_counting};
use http_body_util::Empty;
use hyper::Request;
use hyper::body::Bytes;
use hyper::client::conn::http1::SendRequest;
use hyper::header::HOST;
use hyper_util::rt::TokioIo;
use jiyu_core::server::{Scheme, Upstream};
use jiyu_pki::{Authority, Resolver, ca};
use jiyu_proxy::routes::shared;
use jiyu_proxy::{Proxy, Route, Routes};
use rustls::pki_types::ServerName;
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::{HandshakeKind, RootCertStore};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

/// Another name with a URL, to show that what is kept is kept per name.
const OTHER_NAME: &str = "api.shop.localhost";

/// Connections opened, or requests sent, in each test below. Enough that a
/// cache which stopped holding anything could not pass by luck, few enough
/// that these stay tests and not measurements: all three finish well inside
/// a second.
const TIMES: usize = 20;

/// The browser pays for one certificate per name, not one per handshake.
///
/// Every issuance makes a new key pair and a new serial, so two handshakes
/// served by byte-identical certificates were served from the cache. The
/// client here refuses to resume, which is what makes the count mean
/// something: each connection is a full handshake that really does ask the
/// proxy to choose a certificate, and the proxy answers all of them with
/// the one leaf.
///
/// #112 checked this by hand and found it healthy. What it costs when it
/// stops being true is in the measurement: minting is most of what a cold
/// handshake spends, and a cold handshake is the slowest path there is.
#[tokio::test]
async fn a_name_gets_one_leaf_certificate_however_many_handshakes_arrive() {
    let setup = https_proxy_to(dev_server("127.0.0.1:0").await).await;

    let mut leaves = BTreeSet::new();
    for _ in 0..TIMES {
        let tls = setup.connect(&setup.cold, HOST_NAME).await.expect("a handshake");
        assert_eq!(
            tls.get_ref().1.handshake_kind(),
            Some(HandshakeKind::Full),
            "this client keeps nothing, so every handshake of it must be a full one"
        );
        leaves.insert(leaf_of(&tls));
    }
    assert_eq!(
        setup.asked(),
        TIMES,
        "every full handshake asks the proxy for a certificate"
    );
    assert_eq!(
        leaves.len(),
        1,
        "{TIMES} handshakes for {HOST_NAME} were served {} different certificates; the leaf is \
         being minted per handshake rather than kept",
        leaves.len()
    );

    let other = setup.connect(&setup.cold, OTHER_NAME).await.expect("a handshake");
    assert!(
        !leaves.contains(&leaf_of(&other)),
        "{OTHER_NAME} was served {HOST_NAME}'s certificate"
    );
}

/// A browser that has been to a name before resumes the session jiyu gave
/// it, which spares it the certificate and the signature a full handshake
/// pays for.
///
/// This is the difference between the two connection costs the measurement
/// prints, and on this Mac in an optimized build it is 0.38 ms against
/// 0.23 ms — the larger half of what a browser pays on arrival. It would be
/// lost by anything that made each connection meet a different set of
/// ticket keys, such as building the TLS settings per connection instead of
/// once for the listener.
///
/// Each connection makes a request before it goes, as a browser does,
/// because the ticket a TLS 1.3 server sends arrives after the handshake:
/// the client only has one to offer the next connection once it has read
/// the answer to something.
#[tokio::test]
async fn a_browser_that_has_been_here_before_resumes_its_session() {
    let setup = https_proxy_to(dev_server("127.0.0.1:0").await).await;

    let first = setup
        .connect(&setup.resuming, HOST_NAME)
        .await
        .expect("a handshake");
    assert_eq!(
        first.get_ref().1.handshake_kind(),
        Some(HandshakeKind::Full),
        "the first visit to a name has nothing to resume"
    );
    visit(first).await;

    for connection in 1..=TIMES {
        let tls = setup
            .connect(&setup.resuming, HOST_NAME)
            .await
            .expect("a handshake");
        assert_eq!(
            tls.get_ref().1.handshake_kind(),
            Some(HandshakeKind::Resumed),
            "connection {connection} of {TIMES} paid for a full handshake again"
        );
        visit(tls).await;
    }
    // rustls asks for a certificate once per handshake, whether or not a
    // resumed one goes on to send it, so this says that each of these
    // connections shook hands once and not twice.
    assert_eq!(
        setup.asked(),
        TIMES + 1,
        "{} connections shook hands more than once each",
        TIMES + 1
    );
}

/// One connection to the dev server carries every request, whatever the
/// browser does with its own.
///
/// The pool belongs to the proxy rather than to the connection a request
/// arrived on, so closing the browser's connection must not throw away the
/// one to the dev server: a browser opens and drops connections all day,
/// and a dev server that had to accept and shake hands with a new one each
/// time would be paying that on the path the user waits on.
#[tokio::test]
async fn one_upstream_connection_carries_every_request() {
    let (dev, accepted) = dev_server_counting("127.0.0.1:0").await;
    let proxy = http_proxy_to(dev).await;

    let mut browser = Browser::open(TcpStream::connect(proxy).await.unwrap()).await;
    for _ in 0..TIMES {
        browser.get("/echo").await;
    }
    assert_eq!(
        accepted.load(Ordering::Relaxed),
        1,
        "{TIMES} requests on one browser connection opened more than one connection to the dev \
         server"
    );
    drop(browser);

    for connection in 1..=TIMES {
        let mut fresh = Browser::open(TcpStream::connect(proxy).await.unwrap()).await;
        fresh.get("/echo").await;
        assert_eq!(
            accepted.load(Ordering::Relaxed),
            1,
            "browser connection {connection} of {TIMES} made the proxy open another connection to \
             the dev server; the pool is not outliving the connection the request came on"
        );
    }
}

/// The proxy's HTTPS listener with jiyu's own authority behind it, and
/// clients that trust that authority and nothing else.
struct Https {
    addr: SocketAddr,
    /// Keeps what it needs to resume a session, as a browser does.
    resuming: Arc<rustls::ClientConfig>,
    /// Never resumes, so every handshake it makes is a full one.
    cold: Arc<rustls::ClientConfig>,
    resolver: Arc<Counting>,
    _dir: tempfile::TempDir,
}

async fn https_proxy_to(dev: SocketAddr) -> Https {
    let dir = tempfile::tempdir().unwrap();
    ca::generate(dir.path(), &["localhost"]).unwrap();
    let authority = Authority::load(dir.path()).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(authority.root().clone()).unwrap();
    let resolver = Arc::new(Counting {
        inner: Resolver::new(authority, "localhost", |host| {
            host == HOST_NAME || host == OTHER_NAME
        }),
        asked: AtomicUsize::new(0),
    });

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let config = jiyu_proxy::tls_config(resolver.clone());
    tokio::spawn(jiyu_proxy::serve_tls(
        listener,
        Arc::new(Proxy::new(shared(routes_to(dev)))),
        config,
    ));

    let resuming = client_config(&roots);
    let mut cold = client_config(&roots);
    cold.resumption = rustls::client::Resumption::disabled();
    Https {
        addr,
        resuming: Arc::new(resuming),
        cold: Arc::new(cold),
        resolver,
        _dir: dir,
    }
}

impl Https {
    /// Opens TLS to the proxy for `sni`, the way a browser would.
    async fn connect(
        &self,
        client: &Arc<rustls::ClientConfig>,
        sni: &str,
    ) -> std::io::Result<TlsStream<TcpStream>> {
        let stream = TcpStream::connect(self.addr).await?;
        TlsConnector::from(client.clone())
            .connect(ServerName::try_from(sni.to_owned()).unwrap(), stream)
            .await
    }

    /// How many handshakes have got as far as choosing a certificate.
    fn asked(&self) -> usize {
        self.resolver.asked.load(Ordering::Relaxed)
    }
}

/// The proxy's own resolver, counting how often rustls asked it.
///
/// What it hands back is jiyu's, so the cache under test is the real one;
/// the count only says how many handshakes reached the question.
#[derive(Debug)]
struct Counting {
    inner: Resolver,
    asked: AtomicUsize,
}

impl ResolvesServerCert for Counting {
    fn resolve(&self, client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        self.asked.fetch_add(1, Ordering::Relaxed);
        self.inner.resolve(client_hello)
    }
}

/// The certificate the proxy presented, as the bytes a browser sees.
fn leaf_of(tls: &TlsStream<TcpStream>) -> Vec<u8> {
    tls.get_ref()
        .1
        .peer_certificates()
        .expect("the proxy presented a certificate")
        .first()
        .expect("a leaf before the intermediate")
        .to_vec()
}

/// One request on a connection, and then away, as a browser fetching a page
/// and closing the tab would.
async fn visit(tls: TlsStream<TcpStream>) {
    Browser::open(tls).await.get("/echo").await;
}

fn client_config(roots: &RootCertStore) -> rustls::ClientConfig {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots.clone())
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    config
}

/// The proxy, serving plain HTTP for `HOST_NAME` in front of `dev`.
async fn http_proxy_to(dev: SocketAddr) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(jiyu_proxy::serve(
        listener,
        Arc::new(Proxy::new(shared(routes_to(dev)))),
    ));
    addr
}

fn routes_to(dev: SocketAddr) -> Routes {
    let upstream = Upstream {
        addr: dev,
        scheme: Scheme::Http,
    };
    [(HOST_NAME.to_owned(), Route::Running { upstream, pid: 1 })]
        .into_iter()
        .collect()
}

/// A browser connection, held open across requests.
struct Browser(SendRequest<Empty<Bytes>>);

impl Browser {
    async fn open(io: impl AsyncRead + AsyncWrite + Send + Unpin + 'static) -> Self {
        let (sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(io))
            .await
            .unwrap();
        tokio::spawn(conn);
        Self(sender)
    }

    /// One request, with the whole answer read back: a body left undrained
    /// would leave the connection to the dev server checked out of the pool
    /// and the next request would open another.
    async fn get(&mut self, path: &str) -> String {
        let req = Request::get(path)
            .header(HOST, HOST_NAME)
            .body(Empty::new())
            .unwrap();
        body_text(self.0.send_request(req).await.unwrap()).await
    }
}
