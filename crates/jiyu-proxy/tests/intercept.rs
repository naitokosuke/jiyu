//! The proxy the browser `jiyu browser` starts sends its HTTPS through
//! (ADR 0013, ADR 0039), driven the way that browser drives it: a
//! `CONNECT`, then TLS, then requests.

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use http_body_util::{BodyExt, Empty, Full};
use hyper::body::{Bytes, Incoming};
use hyper::header::{ACCESS_CONTROL_ALLOW_ORIGIN, ORIGIN, REFERER, VARY};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use jiyu_core::rewrite::{Rewrite, Rewrites};
use jiyu_core::server::{Scheme, Upstream};
use jiyu_core::unified::{Route as UnifiedRoute, UnifiedOrigin};
use jiyu_pki::{Authority, ca};
use jiyu_proxy::owner::OwnerCheck;
use jiyu_proxy::routes::shared;
use jiyu_proxy::{Intercept, Proxy, Route, Routes};
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, ServerName};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_rustls::TlsConnector;

const PAGE: &str = "main.shop.localhost";
const PINNED: &str = "http://localhost:3000";
const API_ALLOWS: &str = "http://localhost:3000";

/// The API on the internet, played by a server for `localhost` under a
/// certificate of its own, the one the intercepting proxy is told to trust
/// as the OS's CAs.
async fn api() -> (u16, CertificateDer<'static>, String) {
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let der = cert.cert.der().clone();
    let pem = cert.cert.pem();
    let key = rustls::pki_types::PrivateKeyDer::Pkcs8(cert.signing_key.serialize_der().into());
    let config =
        rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![der.clone()], key)
            .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(stream).await else {
                    return;
                };
                let service = service_fn(|mut req: Request<Incoming>| async move {
                    if req.uri().path() == "/switch" {
                        let on_upgrade = hyper::upgrade::on(&mut req);
                        tokio::spawn(async move {
                            let mut io = TokioIo::new(on_upgrade.await.unwrap());
                            let mut buf = [0u8; 64];
                            let n = io.read(&mut buf).await.unwrap_or(0);
                            io.write_all(&buf[..n]).await.unwrap();
                        });
                        let mut res = Response::new(Full::new(Bytes::new()));
                        *res.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
                        let headers = res.headers_mut();
                        headers.insert("connection", "upgrade, x-api-hop".parse().unwrap());
                        headers.insert("upgrade", "websocket".parse().unwrap());
                        headers.insert("x-api-hop", "1".parse().unwrap());
                        headers.insert("keep-alive", "timeout=5".parse().unwrap());
                        headers.insert(
                            "sec-websocket-accept",
                            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=".parse().unwrap(),
                        );
                        return Ok::<_, Infallible>(res);
                    }
                    let shown = |name| {
                        req.headers()
                            .get(name)
                            .map_or("(none)", |v| v.to_str().unwrap())
                            .to_owned()
                    };
                    let body = format!("origin={}\nreferer={}\n", shown(ORIGIN), shown(REFERER));
                    let mut res = Response::new(Full::new(Bytes::from(body)));
                    res.headers_mut()
                        .insert(ACCESS_CONTROL_ALLOW_ORIGIN, API_ALLOWS.parse().unwrap());
                    if req.uri().path() == "/many" {
                        for i in 0..1500 {
                            res.headers_mut().append(
                                "link",
                                format!("</chunk-{i}.js>; rel=modulepreload").parse().unwrap(),
                            );
                        }
                    }
                    Ok::<_, Infallible>(res)
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(tls), service)
                    .with_upgrades()
                    .await;
            });
        }
    });
    (port, der, pem)
}

struct Setup {
    proxy: Arc<Proxy>,
    intercept: SocketAddr,
    browser_root: CertificateDer<'static>,
    api_port: u16,
    api_cert: CertificateDer<'static>,
    dir: tempfile::TempDir,
}

async fn setup(intercepted: bool) -> Setup {
    setup_with(intercepted, |proxy| {
        proxy.set_rewrites(Rewrites::new(
            [(
                "shop".to_owned(),
                Rewrite {
                    origin: Some(PINNED.to_owned()),
                    ..Rewrite::default()
                },
            )]
            .into(),
        ));
    })
    .await
}

async fn setup_with(intercepted: bool, pin: impl FnOnce(&Proxy)) -> Setup {
    let (api_port, api_cert, pem) = api().await;
    let dir = tempfile::tempdir().unwrap();
    ca::generate_browser(dir.path()).unwrap();
    let browser_root = Authority::load(dir.path()).unwrap().root().clone();

    let upstream = Upstream {
        addr: ([127, 0, 0, 1], 1).into(),
        scheme: Scheme::Http,
    };
    let routes: Routes = [(PAGE.to_owned(), Route::Running { upstream, pid: 1 })]
        .into_iter()
        .collect();
    let proxy = Arc::new(Proxy::new(shared(routes)));
    pin(&proxy);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let intercept = listener.local_addr().unwrap();
    tokio::spawn(jiyu_proxy::serve_intercept(
        listener,
        proxy.clone(),
        Intercept {
            is_target: Box::new(move |host| intercepted && host == "localhost"),
            ca_dir: dir.path().to_owned(),
            upstream_roots: Arc::new(move || Ok(pem.clone())),
            is_own_client: Arc::new(|_, _| true),
        },
    ));
    Setup {
        proxy,
        intercept,
        browser_root,
        api_port,
        api_cert,
        dir,
    }
}

/// Asks for a tunnel the way a browser does and answers what came back.
async fn connect(setup: &Setup) -> (TcpStream, String) {
    let mut stream = TcpStream::connect(setup.intercept).await.unwrap();
    let target = format!("localhost:{}", setup.api_port);
    stream
        .write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        stream.read_exact(&mut byte).await.unwrap();
        head.push(byte[0]);
    }
    (stream, String::from_utf8(head).unwrap())
}

async fn tls_trusting(
    stream: TcpStream,
    root: &CertificateDer<'static>,
) -> std::io::Result<tokio_rustls::client::TlsStream<TcpStream>> {
    let mut roots = RootCertStore::empty();
    roots.add(root.clone()).unwrap();
    let config =
        rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
    TlsConnector::from(Arc::new(config))
        .connect(ServerName::try_from("localhost").unwrap(), stream)
        .await
}

async fn get(
    sender: &mut hyper::client::conn::http1::SendRequest<Empty<Bytes>>,
    origin: &str,
) -> Response<Incoming> {
    let req = Request::get("/echo")
        .header("host", "localhost")
        .header(ORIGIN, origin)
        .header(REFERER, format!("{origin}/cart"))
        .body(Empty::new())
        .unwrap();
    sender.send_request(req).await.unwrap()
}

async fn text(res: Response<Incoming>) -> String {
    String::from_utf8(res.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap()
}

#[tokio::test]
async fn a_websocket_the_domain_does_not_switch_to_gets_its_ordinary_answer() {
    let setup = setup(true).await;
    let (stream, _) = connect(&setup).await;
    let tls = tls_trusting(stream, &setup.browser_root).await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
        .await
        .unwrap();
    tokio::spawn(conn.with_upgrades());

    let handshake = Request::get("/socket")
        .header("host", "localhost")
        .header("connection", "upgrade")
        .header("upgrade", "websocket")
        .body(Empty::<Bytes>::new())
        .unwrap();
    let res = sender.send_request(handshake).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(text(res).await, "origin=(none)\nreferer=(none)\n");
}

#[tokio::test]
async fn a_switching_protocols_answer_reaches_the_browser_without_hop_by_hop_headers() {
    let setup = setup(true).await;
    let (stream, _) = connect(&setup).await;
    let tls = tls_trusting(stream, &setup.browser_root).await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
        .await
        .unwrap();
    tokio::spawn(conn.with_upgrades());

    let handshake = Request::get("/switch")
        .header("host", "localhost")
        .header("connection", "upgrade")
        .header("upgrade", "websocket")
        .body(Empty::<Bytes>::new())
        .unwrap();
    let res = sender.send_request(handshake).await.unwrap();
    assert_eq!(res.status(), StatusCode::SWITCHING_PROTOCOLS);
    assert_eq!(res.headers()["connection"], "upgrade");
    assert_eq!(res.headers()["upgrade"], "websocket");
    assert_eq!(
        res.headers()["sec-websocket-accept"],
        "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
    );
    assert!(res.headers().get("x-api-hop").is_none());
    assert!(res.headers().get("keep-alive").is_none());

    let mut io = TokioIo::new(hyper::upgrade::on(res).await.unwrap());
    io.write_all(b"frame").await.unwrap();
    let mut buf = [0u8; 5];
    io.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"frame");
}

#[tokio::test]
async fn a_declared_domain_is_answered_under_the_browsers_ca_and_shown_the_pinned_origin() {
    let setup = setup(true).await;
    let (stream, head) = connect(&setup).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    let tls = tls_trusting(stream, &setup.browser_root)
        .await
        .expect("the browser's CA vouches for the declared domain");
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
        .await
        .unwrap();
    tokio::spawn(conn);

    let res = get(&mut sender, &format!("https://{PAGE}")).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        res.headers()[ACCESS_CONTROL_ALLOW_ORIGIN],
        format!("https://{PAGE}").as_str(),
        "the answer goes back to the page that asked"
    );
    assert!(
        res.headers().get_all(VARY).iter().any(|v| v == "Origin"),
        "{:?}",
        res.headers()
    );
    assert_eq!(
        text(res).await,
        format!("origin={PINNED}\nreferer=https://{PAGE}/cart\n")
    );

    // Another site's page, on the same connection, is carried as it is.
    let res = get(&mut sender, "https://elsewhere.example").await;
    assert_eq!(res.headers()[ACCESS_CONTROL_ALLOW_ORIGIN], API_ALLOWS);
    assert_eq!(
        text(res).await,
        "origin=https://elsewhere.example\nreferer=https://elsewhere.example/cart\n"
    );
}

/// The domain route of a unified origin (ADR 0035): the page's project
/// declares it, and the API is shown the unified origin in `Origin` and in
/// front of the `Referer`'s path.
#[tokio::test]
async fn a_unified_origin_on_the_domain_route_is_what_the_api_sees() {
    let unified = |route| UnifiedOrigin {
        origin: Some(PINNED.to_owned()),
        route,
        ..UnifiedOrigin::default()
    };
    for (route, shown) in [
        (
            UnifiedRoute::Domain,
            format!("origin={PINNED}\nreferer={PINNED}/cart\n"),
        ),
        (
            UnifiedRoute::Path,
            format!("origin=https://{PAGE}\nreferer=https://{PAGE}/cart\n"),
        ),
    ] {
        let setup = setup_with(true, |proxy| {
            proxy.set_unified(HashMap::from([(PAGE.to_owned(), unified(route))]));
        })
        .await;
        let (stream, _) = connect(&setup).await;
        let tls = tls_trusting(stream, &setup.browser_root).await.unwrap();
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
            .await
            .unwrap();
        tokio::spawn(conn);
        let res = get(&mut sender, &format!("https://{PAGE}")).await;
        if route == UnifiedRoute::Domain {
            assert_eq!(
                res.headers()[ACCESS_CONTROL_ALLOW_ORIGIN],
                format!("https://{PAGE}").as_str()
            );
        }
        assert_eq!(text(res).await, shown, "{route:?}");
    }
}

/// The rules and the bookkeeping of ADR 0037, for a request jiyu carried to
/// the API's own domain: nothing pins the origin, so the API's answer
/// allows another one than the page's.
#[tokio::test]
async fn a_refusal_on_an_intercepted_domain_is_diagnosed_and_begins_once() {
    let setup = setup_with(true, |_| {}).await;
    let (began, mut beginnings) = tokio::sync::mpsc::channel(4);
    setup.proxy.cors().tell(began);
    let (stream, _) = connect(&setup).await;
    let tls = tls_trusting(stream, &setup.browser_root).await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
        .await
        .unwrap();
    tokio::spawn(conn);

    for _ in 0..2 {
        let res = get(&mut sender, &format!("https://{PAGE}")).await;
        assert_eq!(res.headers()[ACCESS_CONTROL_ALLOW_ORIGIN], API_ALLOWS);
        text(res).await;
    }
    let refusals = setup.proxy.cors().now();
    assert_eq!(refusals.len(), 1, "{refusals:?}");
    let refusal = &refusals[0];
    assert_eq!(refusal.key(), ("shop", "localhost"));
    assert_eq!(refusal.reason, jiyu_proxy::cors::Reason::OtherOrigin);
    assert_eq!(refusal.allowed, [API_ALLOWS]);
    assert!(refusal.intercepted);
    assert_eq!(beginnings.try_recv().ok().as_ref(), Some(refusal));
    assert!(beginnings.try_recv().is_err(), "the pair began once");

    // Another site's page is none of jiyu's business.
    let res = get(&mut sender, "https://elsewhere.example").await;
    text(res).await;
    assert_eq!(setup.proxy.cors().now().len(), 1);
}

#[tokio::test]
async fn a_domain_no_approved_config_declares_is_a_tunnel_jiyu_does_not_open() {
    let setup = setup(false).await;
    let (stream, head) = connect(&setup).await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    let tls = tls_trusting(stream, &setup.api_cert)
        .await
        .expect("the API's own certificate reaches the browser");
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
        .await
        .unwrap();
    tokio::spawn(conn);
    let res = get(&mut sender, &format!("https://{PAGE}")).await;
    assert_eq!(res.headers()[ACCESS_CONTROL_ALLOW_ORIGIN], API_ALLOWS);
    assert_eq!(
        text(res).await,
        format!("origin=https://{PAGE}\nreferer=https://{PAGE}/cart\n")
    );
}

#[tokio::test]
async fn the_browsers_ca_is_what_the_declared_domain_is_answered_under() {
    let setup = setup(true).await;
    let (stream, _) = connect(&setup).await;
    assert!(
        tls_trusting(stream, &setup.api_cert).await.is_err(),
        "an intercepted domain is answered under the browser's CA, not the API's own"
    );
}

#[tokio::test]
async fn anything_but_a_connect_is_turned_away() {
    let setup = setup(true).await;
    let mut stream = TcpStream::connect(setup.intercept).await.unwrap();
    stream
        .write_all(b"GET http://localhost/ HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).await.unwrap();
    assert!(answer.starts_with("HTTP/1.1 405"), "{answer}");
}

#[tokio::test]
async fn a_domain_that_cannot_be_reached_is_answered_with_a_bad_gateway_naming_it() {
    let setup = setup(false).await;
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = format!("127.0.0.1:{}", closed.local_addr().unwrap().port());
    drop(closed);
    let mut stream = TcpStream::connect(setup.intercept).await.unwrap();
    stream
        .write_all(
            format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\nConnection: close\r\n\r\n").as_bytes(),
        )
        .await
        .unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).await.unwrap();
    assert!(answer.starts_with("HTTP/1.1 502"), "{answer}");
    assert!(
        answer.contains(&format!("{target} could not be reached")),
        "{answer}"
    );
}

#[tokio::test]
async fn a_declared_domain_is_left_to_a_tunnel_while_the_browsers_ca_cannot_be_read() {
    let setup = setup(true).await;
    ca::remove(setup.dir.path()).unwrap();
    for _ in 0..2 {
        let (stream, head) = connect(&setup).await;
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        let tls = tls_trusting(stream, &setup.api_cert)
            .await
            .expect("the API's own certificate reaches the browser");
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
            .await
            .unwrap();
        tokio::spawn(conn);
        let res = get(&mut sender, &format!("https://{PAGE}")).await;
        assert_eq!(
            text(res).await,
            format!("origin=https://{PAGE}\nreferer=https://{PAGE}/cart\n")
        );
    }
}

#[tokio::test]
async fn an_answer_with_as_many_headers_as_node_sends_is_carried_from_a_declared_domain() {
    let setup = setup(true).await;
    let (stream, _) = connect(&setup).await;
    let tls = tls_trusting(stream, &setup.browser_root).await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::Builder::new()
        .max_headers(2000)
        .handshake(TokioIo::new(tls))
        .await
        .unwrap();
    tokio::spawn(conn);
    let req = Request::get("/many")
        .header("host", "localhost")
        .body(Empty::<Bytes>::new())
        .unwrap();
    let res = tokio::time::timeout(Duration::from_secs(10), sender.send_request(req))
        .await
        .expect("the declared domain answered")
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers().get_all("link").iter().count(), 1500);
}

async fn intercept_checking(is_own_client: OwnerCheck) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(jiyu_proxy::serve_intercept(
        listener,
        Arc::new(Proxy::new(shared(Routes::default()))),
        Intercept {
            is_target: Box::new(|_| false),
            ca_dir: std::env::temp_dir(),
            upstream_roots: Arc::new(|| Ok(String::new())),
            is_own_client,
        },
    ));
    addr
}

async fn upstream_telling_dials() -> (SocketAddr, mpsc::UnboundedReceiver<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (dialled, dials) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let _ = dialled.send(());
            drop(stream);
        }
    });
    (addr, dials)
}

async fn ask_for_tunnel(stream: &mut TcpStream, target: SocketAddr) {
    let _ = stream
        .write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n").as_bytes())
        .await;
}

#[tokio::test]
async fn a_client_of_another_user_is_closed_unread_and_nothing_is_dialled() {
    let (upstream, mut dials) = upstream_telling_dials().await;
    let intercept = intercept_checking(Arc::new(|_, _| false)).await;

    let mut stream = TcpStream::connect(intercept).await.unwrap();
    ask_for_tunnel(&mut stream, upstream).await;
    let mut answer = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut answer))
        .await
        .expect("the connection is closed");

    assert!(
        read.is_err() || answer.is_empty(),
        "{:?}",
        String::from_utf8_lossy(&answer)
    );
    assert!(dials.try_recv().is_err(), "an upstream was dialled");
}

#[tokio::test]
async fn each_client_is_checked_by_its_own_address_and_a_client_of_this_user_gets_its_tunnel() {
    let (upstream, mut dials) = upstream_telling_dials().await;
    let seen: Arc<Mutex<Vec<(SocketAddr, SocketAddr)>>> = Arc::default();
    let recorder = seen.clone();
    let intercept = intercept_checking(Arc::new(move |local, peer| {
        recorder.lock().unwrap().push((local, peer));
        true
    }))
    .await;

    let mut stream = TcpStream::connect(intercept).await.unwrap();
    let client = stream.local_addr().unwrap();
    ask_for_tunnel(&mut stream, upstream).await;
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        stream.read_exact(&mut byte).await.unwrap();
        head.push(byte[0]);
    }

    assert!(
        head.starts_with(b"HTTP/1.1 200"),
        "{}",
        String::from_utf8_lossy(&head)
    );
    assert_eq!(*seen.lock().unwrap(), [(intercept, client)]);
    tokio::time::timeout(Duration::from_secs(5), dials.recv())
        .await
        .expect("the upstream is dialled")
        .unwrap();
}
