//! The proxy over HTTPS, checked the way a browser that trusts jiyu's root would.

mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use common::{HOST_NAME, body_text, dev_server};
use http_body_util::Empty;
use hyper::body::{Bytes, Incoming};
use hyper::header::{CONNECTION, COOKIE, HOST, UPGRADE};
use hyper::{Request, Response, StatusCode, Version};
use hyper_util::rt::{TokioExecutor, TokioIo};
use jiyu_core::server::{Scheme, Upstream};
use jiyu_pki::{Authority, Resolver, ca};
use jiyu_proxy::routes::shared;
use jiyu_proxy::{Limits, Proxy, Route, Routes};
use rustls::RootCertStore;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

struct Setup {
    proxy: SocketAddr,
    root: rustls::pki_types::CertificateDer<'static>,
    _dir: tempfile::TempDir,
}

async fn https_proxy_to(dev: SocketAddr) -> Setup {
    https_proxy_limited(dev, Limits::default()).await
}

async fn https_proxy_limited(dev: SocketAddr, limits: Limits) -> Setup {
    let dir = tempfile::tempdir().unwrap();
    ca::generate(dir.path(), &["localhost"]).unwrap();
    let authority = Authority::load(dir.path()).unwrap();
    let root = authority.root().clone();
    let resolver = Resolver::new(authority, "localhost", |host| host == HOST_NAME);

    let upstream = Upstream {
        addr: dev,
        scheme: Scheme::Http,
    };
    let routes: Routes = [(HOST_NAME.to_owned(), Route::Running { upstream, pid: 1 })]
        .into_iter()
        .collect();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = listener.local_addr().unwrap();
    let config = jiyu_proxy::tls_config(Arc::new(resolver));
    tokio::spawn(jiyu_proxy::serve_tls(
        listener,
        Arc::new(Proxy::new(shared(routes)).limited(limits)),
        config,
    ));
    Setup {
        proxy,
        root,
        _dir: dir,
    }
}

async fn connect(setup: &Setup, sni: &str, alpn: &[u8]) -> std::io::Result<TlsStream<TcpStream>> {
    connect_with(setup, sni, alpn, rustls::crypto::aws_lc_rs::default_provider()).await
}

async fn connect_with(
    setup: &Setup,
    sni: &str,
    alpn: &[u8],
    provider: rustls::crypto::CryptoProvider,
) -> std::io::Result<TlsStream<TcpStream>> {
    let mut roots = RootCertStore::empty();
    roots.add(setup.root.clone()).unwrap();
    let provider = Arc::new(provider);
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![alpn.to_vec()];
    let stream = TcpStream::connect(setup.proxy).await?;
    TlsConnector::from(Arc::new(config))
        .connect(ServerName::try_from(sni.to_owned()).unwrap(), stream)
        .await
}

async fn send_h1(tls: TlsStream<TcpStream>, req: Request<Empty<Bytes>>) -> Response<Incoming> {
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
        .await
        .unwrap();
    tokio::spawn(conn.with_upgrades());
    sender.send_request(req).await.unwrap()
}

/// What a recording of the LAN traffic could be decrypted with later is the
/// key exchange, so a browser that offers the hybrid post-quantum one gets
/// it (ADR 0045).
#[tokio::test]
async fn a_client_that_offers_the_post_quantum_exchange_gets_it() {
    use rustls::NamedGroup;

    let setup = https_proxy_to(dev_server("127.0.0.1:0").await).await;
    let tls = connect(&setup, HOST_NAME, b"h2").await.unwrap();
    let group = tls.get_ref().1.negotiated_key_exchange_group().unwrap().name();
    assert_eq!(group, NamedGroup::X25519MLKEM768);

    let classical = rustls::crypto::CryptoProvider {
        kx_groups: vec![rustls::crypto::aws_lc_rs::kx_group::X25519],
        ..rustls::crypto::aws_lc_rs::default_provider()
    };
    let tls = connect_with(&setup, HOST_NAME, b"h2", classical).await.unwrap();
    let group = tls.get_ref().1.negotiated_key_exchange_group().unwrap().name();
    assert_eq!(group, NamedGroup::X25519, "a client without it still connects");
}

#[test]
fn the_server_and_client_settings_put_the_post_quantum_exchange_first() {
    use rustls::NamedGroup;

    let server = jiyu_proxy::tls_config(Arc::new(rustls::server::ResolvesServerCertUsingSni::new()));
    assert_eq!(
        server.crypto_provider().kx_groups[0].name(),
        NamedGroup::X25519MLKEM768
    );
    assert_eq!(server.alpn_protocols, [b"h2".to_vec(), b"http/1.1".to_vec()]);
    assert_eq!(server.max_early_data_size, 0, "0-RTT data can be replayed");
    assert!(
        !server.ticketer.enabled(),
        "no TLS 1.2 ticket key outlives a session"
    );

    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let pem = cert.cert.pem();
    let client = tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(jiyu_proxy::intercept::client_config(Arc::new(move || {
            Ok(pem.clone())
        })))
        .unwrap();
    assert_eq!(
        client.crypto_provider().kx_groups[0].name(),
        NamedGroup::X25519MLKEM768
    );
    assert_eq!(client.alpn_protocols, [b"http/1.1".to_vec()]);
    assert!(!client.enable_early_data);
}

#[tokio::test]
async fn tls_1_3_is_preferred_and_tls_1_2_is_the_oldest_accepted() {
    use rustls::ProtocolVersion;

    let setup = https_proxy_to(dev_server("127.0.0.1:0").await).await;
    let tls = connect(&setup, HOST_NAME, b"h2").await.unwrap();
    assert_eq!(tls.get_ref().1.protocol_version(), Some(ProtocolVersion::TLSv1_3));

    let mut roots = RootCertStore::empty();
    roots.add(setup.root.clone()).unwrap();
    let config =
        rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_protocol_versions(&[&rustls::version::TLS12])
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
    let stream = TcpStream::connect(setup.proxy).await.unwrap();
    let tls = TlsConnector::from(Arc::new(config))
        .connect(ServerName::try_from(HOST_NAME).unwrap(), stream)
        .await
        .unwrap();
    assert_eq!(tls.get_ref().1.protocol_version(), Some(ProtocolVersion::TLSv1_2));
    assert_eq!(
        answer_to_hello(&setup, 0x03).await[0],
        0x16,
        "a TLS 1.2 hello gets a ServerHello"
    );
    let alert = answer_to_hello(&setup, 0x02).await;
    assert_eq!(
        alert[0], 0x15,
        "a TLS 1.1 hello is answered with an alert: {alert:02x?}"
    );
    assert_eq!(
        alert[5..],
        [0x02, 0x46],
        "the alert is protocol_version: {alert:02x?}"
    );
}

async fn answer_to_hello(setup: &Setup, minor: u8) -> [u8; 7] {
    let be = |len: usize| u16::try_from(len).unwrap().to_be_bytes();
    let name = HOST_NAME.as_bytes();
    let mut sni = vec![0x00];
    sni.extend(be(name.len()));
    sni.extend(name);
    let mut extension = be(sni.len()).to_vec();
    extension.extend(sni);
    let mut extensions = vec![0x00, 0x00];
    extensions.extend(be(extension.len()));
    extensions.extend(extension);
    extensions.extend([0x00, 0x0d, 0x00, 0x04, 0x00, 0x02, 0x04, 0x03]);
    extensions.extend([0x00, 0x0a, 0x00, 0x04, 0x00, 0x02, 0x00, 0x1d]);
    let mut body = vec![0x03, minor];
    body.extend([0x42; 32]);
    body.extend([0x00, 0x00, 0x02, 0xc0, 0x2b, 0x01, 0x00]);
    body.extend(be(extensions.len()));
    body.extend(extensions);
    let mut handshake = vec![0x01, 0x00];
    handshake.extend(be(body.len()));
    handshake.extend(body);
    let mut hello = vec![0x16, 0x03, 0x01];
    hello.extend(be(handshake.len()));
    hello.extend(handshake);
    let mut stream = TcpStream::connect(setup.proxy).await.unwrap();
    stream.write_all(&hello).await.unwrap();
    let mut answer = [0u8; 7];
    stream.read_exact(&mut answer).await.unwrap();
    answer
}

#[tokio::test]
async fn http2_requests_reach_the_dev_server_with_the_right_host() {
    let setup = https_proxy_to(dev_server("127.0.0.1:0").await).await;
    let tls = connect(&setup, HOST_NAME, b"h2").await.unwrap();
    assert_eq!(tls.get_ref().1.alpn_protocol(), Some(&b"h2"[..]));

    let (mut sender, conn) = hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(tls))
        .await
        .unwrap();
    tokio::spawn(conn);
    let req = Request::get(format!("https://{HOST_NAME}/echo"))
        .version(Version::HTTP_2)
        .body(Empty::<Bytes>::new())
        .unwrap();
    let res = sender.send_request(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        body_text(res).await,
        format!("host={HOST_NAME} xfh={HOST_NAME} xfp=https xff=127.0.0.1 hops=1 path=/echo")
    );
}

async fn upstream_echoing_cookie_lines() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut buf = [0; 4096];
                while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = stream.read(&mut buf).await.unwrap();
                    if n == 0 {
                        return;
                    }
                    head.extend_from_slice(&buf[..n]);
                }
                let lines: Vec<String> = String::from_utf8_lossy(&head)
                    .lines()
                    .filter(|line| line.to_ascii_lowercase().starts_with("cookie:"))
                    .map(str::to_owned)
                    .collect();
                let body = lines.join("\n");
                let answer = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(answer.as_bytes()).await.unwrap();
            });
        }
    });
    addr
}

#[tokio::test]
async fn http2_cookie_crumbs_reach_the_dev_server_as_one_cookie_line() {
    let setup = https_proxy_to(upstream_echoing_cookie_lines().await).await;
    let tls = connect(&setup, HOST_NAME, b"h2").await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(tls))
        .await
        .unwrap();
    tokio::spawn(conn);
    let req = Request::get(format!("https://{HOST_NAME}/"))
        .version(Version::HTTP_2)
        .header(COOKIE, "a=1")
        .header(COOKIE, "sessionid=2")
        .body(Empty::<Bytes>::new())
        .unwrap();
    let res = sender.send_request(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(body_text(res).await, "cookie: a=1; sessionid=2");
}

#[tokio::test]
async fn upgrades_work_over_https_with_http1() {
    let setup = https_proxy_to(dev_server("127.0.0.1:0").await).await;
    let tls = connect(&setup, HOST_NAME, b"http/1.1").await.unwrap();
    let req = Request::get("/upgrade")
        .header(HOST, HOST_NAME)
        .header(CONNECTION, "upgrade")
        .header(UPGRADE, "echo")
        .body(Empty::new())
        .unwrap();
    let res = send_h1(tls, req).await;
    assert_eq!(res.status(), StatusCode::SWITCHING_PROTOCOLS);

    let mut io = TokioIo::new(hyper::upgrade::on(res).await.unwrap());
    io.write_all(b"hot update").await.unwrap();
    let mut buf = [0u8; 10];
    io.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"hot update");
}

#[tokio::test]
async fn a_request_for_another_name_on_the_connection_is_misdirected() {
    let setup = https_proxy_to(dev_server("127.0.0.1:0").await).await;
    let tls = connect(&setup, HOST_NAME, b"http/1.1").await.unwrap();
    let req = Request::get("/echo")
        .header(HOST, "other.shop.localhost")
        .body(Empty::new())
        .unwrap();
    assert_eq!(send_h1(tls, req).await.status(), StatusCode::MISDIRECTED_REQUEST);
}

#[tokio::test]
async fn unassigned_names_still_get_a_valid_certificate() {
    let setup = https_proxy_to(dev_server("127.0.0.1:0").await).await;
    let tls = connect(&setup, "gone.shop.localhost", b"http/1.1").await.unwrap();
    let req = Request::get("/")
        .header(HOST, "gone.shop.localhost")
        .body(Empty::new())
        .unwrap();
    assert_eq!(send_h1(tls, req).await.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn names_outside_jiyu_get_no_certificate() {
    let setup = https_proxy_to(dev_server("127.0.0.1:0").await).await;
    assert!(connect(&setup, "example.com", b"http/1.1").await.is_err());
}

#[tokio::test]
async fn an_http2_request_head_over_64_kib_is_answered_431() {
    let setup = https_proxy_to(dev_server("127.0.0.1:0").await).await;
    let tls = connect(&setup, HOST_NAME, b"h2").await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(tls))
        .await
        .unwrap();
    tokio::spawn(conn);
    for (size, expected) in [
        (60 * 1024, StatusCode::OK),
        (64 * 1024, StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE),
    ] {
        let req = Request::get(format!("https://{HOST_NAME}/echo"))
            .version(Version::HTTP_2)
            .header("cookie", format!("a={}", "x".repeat(size)))
            .body(Empty::<Bytes>::new())
            .unwrap();
        let res = sender.send_request(req).await.unwrap();
        assert_eq!(res.status(), expected, "a cookie of {size} bytes");
    }
}

#[tokio::test]
async fn a_tls_connection_that_sends_nothing_is_closed_and_lets_the_next_one_in() {
    let limits = Limits {
        connections: 1,
        header_read: Duration::from_millis(200),
    };
    let setup = https_proxy_limited(dev_server("127.0.0.1:0").await, limits).await;
    for (alpn, sent) in [
        ("h2", ""),
        ("h2", "PRI * HTTP"),
        ("http/1.1", ""),
        ("http/1.1", "PRI * HTTP"),
    ] {
        let mut idle = connect(&setup, HOST_NAME, alpn.as_bytes()).await.unwrap();
        idle.write_all(sent.as_bytes()).await.unwrap();
        idle.flush().await.unwrap();

        let next = async {
            let tls = connect(&setup, HOST_NAME, b"http/1.1").await.unwrap();
            let req = Request::get("/echo")
                .header(HOST, HOST_NAME)
                .body(Empty::new())
                .unwrap();
            send_h1(tls, req).await.status()
        };
        let mut rest = Vec::new();
        let (closed, answered) = tokio::join!(
            tokio::time::timeout(Duration::from_secs(5), idle.read_to_end(&mut rest)),
            tokio::time::timeout(Duration::from_secs(5), next),
        );
        let case = format!("{alpn} after {sent:?}");
        assert!(closed.is_ok(), "{case} was left open");
        assert_eq!(answered.ok(), Some(StatusCode::OK), "{case}");
    }
}

async fn h2_get(
    tls: TlsStream<TcpStream>,
    path: &str,
) -> (
    hyper::client::conn::http2::SendRequest<Empty<Bytes>>,
    tokio::task::JoinHandle<()>,
    Response<Incoming>,
) {
    let (mut sender, conn) = hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(tls))
        .await
        .unwrap();
    let conn = tokio::spawn(async move {
        let _ = conn.await;
    });
    let req = Request::get(format!("https://{HOST_NAME}{path}"))
        .version(Version::HTTP_2)
        .body(Empty::<Bytes>::new())
        .unwrap();
    let res = sender.send_request(req).await.unwrap();
    (sender, conn, res)
}

#[tokio::test]
async fn an_http2_connection_with_no_open_stream_gives_its_slot_back() {
    let limits = Limits {
        connections: 1,
        header_read: Duration::from_millis(300),
    };
    let setup = https_proxy_limited(dev_server("127.0.0.1:0").await, limits).await;
    let tls = connect(&setup, HOST_NAME, b"h2").await.unwrap();
    let (_sender, first, res) = h2_get(tls, "/echo").await;
    assert_eq!(res.status(), StatusCode::OK);
    body_text(res).await;

    let next = async {
        let tls = connect(&setup, HOST_NAME, b"h2").await.unwrap();
        let (_sender, _conn, res) = h2_get(tls, "/echo").await;
        res.status()
    };
    let (closed, answered) = tokio::join!(
        tokio::time::timeout(Duration::from_secs(5), first),
        tokio::time::timeout(Duration::from_secs(5), next),
    );
    assert!(
        closed.is_ok(),
        "an idle connection that answers PINGs was left open"
    );
    assert_eq!(answered.ok(), Some(StatusCode::OK));
}

#[tokio::test]
async fn an_http2_stream_in_progress_is_not_cut_for_idleness() {
    let limits = Limits {
        connections: 1,
        header_read: Duration::from_millis(200),
    };
    let setup = https_proxy_limited(dev_server("127.0.0.1:0").await, limits).await;
    let tls = connect(&setup, HOST_NAME, b"h2").await.unwrap();
    let (_sender, _conn, res) = h2_get(tls, "/stream").await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(body_text(res).await, "data: first\n\ndata: second\n\n");
}
