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

const OTHER_NAME: &str = "api.shop.localhost";

const TIMES: usize = 20;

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

struct Https {
    addr: SocketAddr,
    resuming: Arc<rustls::ClientConfig>,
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

    fn asked(&self) -> usize {
        self.resolver.asked.load(Ordering::Relaxed)
    }
}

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

fn leaf_of(tls: &TlsStream<TcpStream>) -> Vec<u8> {
    tls.get_ref()
        .1
        .peer_certificates()
        .expect("the proxy presented a certificate")
        .first()
        .expect("a leaf before the intermediate")
        .to_vec()
}

async fn visit(tls: TlsStream<TcpStream>) {
    Browser::open(tls).await.get("/echo").await;
}

fn client_config(roots: &RootCertStore) -> rustls::ClientConfig {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots.clone())
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    config
}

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

struct Browser(SendRequest<Empty<Bytes>>);

impl Browser {
    async fn open(io: impl AsyncRead + AsyncWrite + Send + Unpin + 'static) -> Self {
        let (sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(io))
            .await
            .unwrap();
        tokio::spawn(conn);
        Self(sender)
    }

    async fn get(&mut self, path: &str) -> String {
        let req = Request::get(path)
            .header(HOST, HOST_NAME)
            .body(Empty::new())
            .unwrap();
        body_text(self.0.send_request(req).await.unwrap()).await
    }
}
