//! A URL shared on the local network (ADR 0012, ADR 0034): its `.local`
//! name reaches the same dev server, under a certificate that a device
//! trusting only the network CA accepts, while the root in this machine's
//! trust store vouches for none of it.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use common::{HOST_NAME, body_text, dev_server};
use http_body_util::Empty;
use hyper::body::Bytes;
use hyper::header::{CONNECTION, HOST, UPGRADE};
use hyper::{Request, StatusCode};
use hyper_util::rt::TokioIo;
use jiyu_core::lan;
use jiyu_core::server::{Scheme, Upstream};
use jiyu_pki::{Authority, Resolver, ca};
use jiyu_proxy::routes::shared;
use jiyu_proxy::{Proxy, Route, Routes};
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, ServerName};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

const SHARED_NAME: &str = "main-shop.local";

struct Shared {
    addr: SocketAddr,
    proxy: Arc<Proxy>,
    network_root: CertificateDer<'static>,
    machine_root: CertificateDer<'static>,
    _dirs: [tempfile::TempDir; 2],
}

async fn shared_on_the_network(dev: SocketAddr) -> Shared {
    let machine = tempfile::tempdir().unwrap();
    ca::generate(machine.path(), &["localhost"]).unwrap();
    let network = tempfile::tempdir().unwrap();
    ca::generate_network(network.path()).unwrap();
    let authority = Authority::load(network.path()).unwrap();
    let network_root = authority.root().clone();

    let upstream = Upstream {
        addr: dev,
        scheme: Scheme::Http,
    };
    let routes: Routes = [(HOST_NAME.to_owned(), Route::Running { upstream, pid: 1 })]
        .into_iter()
        .collect();
    let hosts: BTreeSet<String> = routes.hosts().map(str::to_owned).collect();
    let names = lan::assign(&BTreeMap::new(), &hosts, "localhost", &BTreeSet::new());
    let shared_routes = shared(lan::routes(&routes, &names));
    let lookup = shared_routes.clone();
    let resolver = Resolver::new(authority, lan::TLD, move |host| lookup.load().get(host).is_some());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let proxy = Arc::new(Proxy::new(shared_routes));
    proxy.set_upstream_hosts(lan::upstream_hosts(&names));
    tokio::spawn(jiyu_proxy::serve_tls(
        listener,
        proxy.clone(),
        jiyu_proxy::tls_config(Arc::new(resolver)),
    ));
    Shared {
        addr,
        proxy,
        network_root,
        machine_root: Authority::load(machine.path()).unwrap().root().clone(),
        _dirs: [machine, network],
    }
}

async fn connect(
    addr: SocketAddr,
    root: &CertificateDer<'static>,
    sni: &str,
) -> std::io::Result<TlsStream<TcpStream>> {
    let mut roots = RootCertStore::empty();
    roots.add(root.clone()).unwrap();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let stream = TcpStream::connect(addr).await?;
    TlsConnector::from(Arc::new(config))
        .connect(ServerName::try_from(sni.to_owned()).unwrap(), stream)
        .await
}

#[tokio::test]
async fn the_shared_name_reaches_the_dev_server_under_the_network_ca() {
    let shared = shared_on_the_network(dev_server("127.0.0.1:0").await).await;
    let tls = connect(shared.addr, &shared.network_root, SHARED_NAME)
        .await
        .expect("a device that trusts the network root accepts the shared name");

    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
        .await
        .unwrap();
    tokio::spawn(conn);
    let req = Request::get("/echo")
        .header(HOST, SHARED_NAME)
        .body(Empty::<Bytes>::new())
        .unwrap();
    let res = sender.send_request(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body = body_text(res).await;
    // The dev server's host check already lets the `.localhost` name
    // through; the name the device opened travels beside it.
    assert!(
        body.contains(&format!("host={HOST_NAME} xfh={SHARED_NAME}")),
        "{body}"
    );
}

#[tokio::test]
async fn the_machines_own_root_does_not_vouch_for_the_shared_name() {
    let shared = shared_on_the_network(dev_server("127.0.0.1:0").await).await;
    assert!(
        connect(shared.addr, &shared.network_root, SHARED_NAME)
            .await
            .is_ok(),
        "the network root does"
    );
    assert!(
        connect(shared.addr, &shared.machine_root, SHARED_NAME)
            .await
            .is_err(),
        "the root in this machine's trust store must not cover .local (ADR 0015)"
    );
}

#[tokio::test]
async fn the_network_listener_answers_for_no_localhost_name() {
    let shared = shared_on_the_network(dev_server("127.0.0.1:0").await).await;
    assert!(
        connect(shared.addr, &shared.network_root, HOST_NAME)
            .await
            .is_err(),
        "a device on the network gets only the shared names"
    );
}

#[tokio::test]
async fn turning_sharing_off_closes_the_connections_already_open() {
    let shared = shared_on_the_network(dev_server("127.0.0.1:0").await).await;

    let tls = connect(shared.addr, &shared.network_root, SHARED_NAME)
        .await
        .unwrap();
    let (mut kept, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
        .await
        .unwrap();
    let kept_alive = tokio::spawn(conn);
    let req = Request::get("/echo")
        .header(HOST, SHARED_NAME)
        .body(Empty::<Bytes>::new())
        .unwrap();
    let res = kept.send_request(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    body_text(res).await;

    let tls = connect(shared.addr, &shared.network_root, SHARED_NAME)
        .await
        .unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
        .await
        .unwrap();
    tokio::spawn(conn.with_upgrades());
    let req = Request::get("/upgrade")
        .header(HOST, SHARED_NAME)
        .header(CONNECTION, "upgrade")
        .header(UPGRADE, "echo")
        .body(Empty::<Bytes>::new())
        .unwrap();
    let res = sender.send_request(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::SWITCHING_PROTOCOLS);
    let mut socket = TokioIo::new(hyper::upgrade::on(res).await.unwrap());
    socket.write_all(b"hot update").await.unwrap();
    let mut buf = [0u8; 10];
    socket.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"hot update");

    shared.proxy.close_connections();

    let bound = Duration::from_secs(5);
    tokio::time::timeout(bound, kept_alive)
        .await
        .expect("the keep-alive connection is closed")
        .unwrap()
        .ok();
    let read = tokio::time::timeout(bound, socket.read(&mut buf))
        .await
        .expect("the upgraded connection is closed");
    assert!(matches!(read, Ok(0) | Err(_)), "{read:?}");
}
