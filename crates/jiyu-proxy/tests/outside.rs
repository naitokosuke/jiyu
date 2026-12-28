mod common;

use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use http_body_util::{BodyExt, Empty, Full};
use hyper::body::{Bytes, Incoming};
use hyper::header::{HOST, ORIGIN, REFERER};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use jiyu_core::rewrite::{Approved, ApprovedByHost, Rewrite};
use jiyu_core::server::{Scheme, Upstream};
use jiyu_core::unified::{Route as Way, UnifiedOrigin};
use jiyu_proxy::intercept::Roots;
use jiyu_proxy::routes::shared;
use jiyu_proxy::{Proxy, Route, Routes};
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
    KeyUsagePurpose, SanType,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::net::{TcpListener, TcpStream};

const UNIFIED: &str = "http://localhost:3000";
const PAGE: &str = "main.shop.localhost";

struct Tls {
    ca: String,
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
}

fn tls() -> Tls {
    let ca_key = KeyPair::generate().unwrap();
    let mut ca = CertificateParams::default();
    ca.distinguished_name.push(DnType::CommonName, "jiyu test CA");
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let ca_cert = ca.self_signed(&ca_key).unwrap();

    let key = KeyPair::generate().unwrap();
    let mut leaf = CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
    leaf.subject_alt_names
        .push(SanType::IpAddress([127, 0, 0, 1].into()));
    leaf.distinguished_name.push(DnType::CommonName, "127.0.0.1");
    leaf.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    leaf.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let leaf = leaf.signed_by(&key, &Issuer::new(ca, ca_key)).unwrap();
    Tls {
        ca: ca_cert.pem(),
        chain: vec![leaf.der().clone()],
        key: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
    }
}

type TestBody = http_body_util::combinators::BoxBody<Bytes, Infallible>;

async fn api(tls: &Tls) -> (SocketAddr, Arc<AtomicUsize>) {
    let config =
        rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(tls.chain.clone(), tls.key.clone_key())
            .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let asked = Arc::new(AtomicUsize::new(0));
    let counter = asked.clone();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let acceptor = acceptor.clone();
            let counter = counter.clone();
            tokio::spawn(async move {
                let Ok(stream) = acceptor.accept(stream).await else {
                    return;
                };
                let service = service_fn(move |req| {
                    counter.fetch_add(1, Ordering::Relaxed);
                    std::future::ready(Ok::<_, Infallible>(answer(&req)))
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    (addr, asked)
}

fn answer(req: &Request<Incoming>) -> Response<TestBody> {
    let header = |name: &str| {
        req.headers()
            .get(name)
            .map_or_default(|v| v.to_str().unwrap().to_owned())
    };
    let body = format!(
        "host={} path={} origin={} referer={} xff={}",
        header("host"),
        req.uri().path_and_query().unwrap(),
        header("origin"),
        header("referer"),
        header("x-forwarded-for"),
    );
    let origin = header("origin");
    let mut res = Response::new(Full::new(Bytes::from(body)).boxed());
    if !origin.is_empty() && origin != UNIFIED {
        *res.status_mut() = StatusCode::FORBIDDEN;
        return res;
    }
    let headers = res.headers_mut();
    if req.uri().path().ends_with("/many") {
        for i in 0..1500 {
            headers.append(
                "link",
                format!("</chunk-{i}.js>; rel=modulepreload").parse().unwrap(),
            );
        }
    }
    headers.insert("access-control-allow-origin", UNIFIED.parse().unwrap());
    headers.insert("access-control-allow-credentials", "true".parse().unwrap());
    headers.append(
        "set-cookie",
        "sid=1; Domain=dev-api.example.com; Path=/; HttpOnly; SameSite=None"
            .parse()
            .unwrap(),
    );
    res
}

async fn proxy(
    hosts: &[&str],
    upstream: &str,
    rewrites: BTreeMap<String, Rewrite>,
    trusted: &Tls,
) -> (SocketAddr, Arc<Proxy>) {
    let ca = trusted.ca.clone();
    proxy_trusting(hosts, upstream, rewrites, Arc::new(move || Ok(ca.clone()))).await
}

async fn proxy_trusting(
    hosts: &[&str],
    upstream: &str,
    rewrites: BTreeMap<String, Rewrite>,
    roots: Roots,
) -> (SocketAddr, Arc<Proxy>) {
    let dev = Upstream {
        addr: common::dev_server("127.0.0.1:0").await,
        scheme: Scheme::Http,
    };
    let routes: Routes = hosts
        .iter()
        .map(|host| {
            (
                (*host).to_owned(),
                Route::Running {
                    upstream: dev,
                    pid: 1,
                },
            )
        })
        .collect();
    let proxy = Proxy::new(shared(routes)).trusting(roots);
    let approved = Approved {
        rewrites,
        forwards: BTreeMap::from([("/api".to_owned(), upstream.to_owned())]),
        ..Approved::default()
    };
    proxy.set_approved(ApprovedByHost::new(
        hosts
            .iter()
            .map(|host| ((*host).to_owned(), approved.clone()))
            .collect(),
    ));
    let proxy = Arc::new(proxy);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(jiyu_proxy::serve(listener, proxy.clone()));
    (addr, proxy)
}

async fn send(proxy: SocketAddr, req: Request<Empty<Bytes>>) -> (StatusCode, hyper::HeaderMap, String) {
    let stream = TcpStream::connect(proxy).await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .unwrap();
    tokio::spawn(conn);
    let res = sender.send_request(req).await.unwrap();
    let (status, headers) = (res.status(), res.headers().clone());
    let body = res.into_body().collect().await.unwrap().to_bytes();
    (status, headers, String::from_utf8(body.to_vec()).unwrap())
}

fn to(host: &str, method: Method, path: &str) -> hyper::http::request::Builder {
    Request::builder().method(method).uri(path).header(HOST, host)
}

#[tokio::test]
async fn a_forwarded_path_reaches_the_upstream_below_the_prefix_and_the_rest_reaches_the_dev_server() {
    let tls = tls();
    let (api, asked) = api(&tls).await;
    let upstream = format!("https://127.0.0.1:{}/v1", api.port());
    let (proxy, _) = proxy(&[PAGE], &upstream, BTreeMap::new(), &tls).await;

    let get = to(PAGE, Method::GET, "/api/cart?item=1&x=%20")
        .body(Empty::new())
        .unwrap();
    let (status, _, body) = send(proxy, get).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        format!(
            "host=127.0.0.1:{} path=/v1/cart?item=1&x=%20 origin= referer= xff=",
            api.port()
        ),
        "the upstream is named in Host, sees the path below the prefix with the query, \
         and is not told the request came from loopback"
    );
    assert_eq!(asked.load(Ordering::Relaxed), 1);

    let app = to(PAGE, Method::GET, "/echo").body(Empty::new()).unwrap();
    let (_, _, body) = send(proxy, app).await;
    assert!(body.starts_with(&format!("host={PAGE} ")), "{body}");
    let apis = to(PAGE, Method::GET, "/apis").body(Empty::new()).unwrap();
    send(proxy, apis).await;
    assert_eq!(
        asked.load(Ordering::Relaxed),
        1,
        "the app's own paths stay with the dev server"
    );
}

#[tokio::test]
async fn how_long_to_keep_a_page_is_asked_of_the_dev_server_and_left_to_the_upstream() {
    let tls = tls();
    let (api, _) = api(&tls).await;
    let upstream = format!("https://127.0.0.1:{}", api.port());
    let (proxy, _) = proxy(&[PAGE], &upstream, BTreeMap::new(), &tls).await;

    for (path, asked) in [("/", true), ("/api/page", false)] {
        let navigate = to(PAGE, Method::GET, path)
            .header("sec-fetch-mode", "navigate")
            .body(Empty::new())
            .unwrap();
        let (status, headers, body) = send(proxy, navigate).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(headers.contains_key("cache-control"), asked, "{path}");
    }
}

#[tokio::test]
async fn the_unified_origin_is_converted_for_what_jiyu_forwards_as_for_what_a_dev_server_does() {
    let tls = tls();
    let (api, _) = api(&tls).await;
    let upstream = format!("https://127.0.0.1:{}", api.port());
    let worktrees = [PAGE, "fix-cart.shop.localhost"];
    let (proxy, hub) = proxy(&worktrees, &upstream, BTreeMap::new(), &tls).await;
    let unified = UnifiedOrigin {
        origin: Some(UNIFIED.to_owned()),
        route: Way::Path,
        paths: vec!["/api".to_owned()],
        callbacks: Vec::new(),
    };
    hub.set_unified(
        worktrees
            .iter()
            .map(|host| ((*host).to_owned(), unified.clone()))
            .collect::<HashMap<_, _>>(),
    );

    for host in worktrees {
        let page = format!("https://{host}");
        let post = to(host, Method::POST, "/api/cart")
            .header(ORIGIN, &page)
            .header(REFERER, format!("{page}/cart?x=1"))
            .body(Empty::new())
            .unwrap();
        let (status, headers, body) = send(proxy, post).await;
        assert_eq!(status, StatusCode::OK, "{host}: {body}");
        assert!(
            body.contains(&format!(
                " path=/cart origin={UNIFIED} referer={UNIFIED}/cart?x=1 "
            )),
            "{body}"
        );
        assert_eq!(headers["access-control-allow-origin"], page.as_str());
        assert!(
            headers
                .get_all("vary")
                .iter()
                .any(|v| v.to_str().unwrap().contains("Origin"))
        );
        assert_eq!(
            headers["set-cookie"],
            "sid=1; Path=/; HttpOnly; SameSite=None; Secure"
        );
    }
}

#[tokio::test]
async fn an_approved_rewrite_applies_to_what_jiyu_forwards() {
    let tls = tls();
    let (api, _) = api(&tls).await;
    let upstream = format!("https://127.0.0.1:{}", api.port());
    let rewrite = Rewrite {
        origin: Some(UNIFIED.to_owned()),
        ..Rewrite::default()
    };
    let rewrites = BTreeMap::from([("/api".to_owned(), rewrite)]);
    let (proxy, _) = proxy(&[PAGE], &upstream, rewrites, &tls).await;

    let page = format!("https://{PAGE}");
    let post = to(PAGE, Method::POST, "/api/cart")
        .header(ORIGIN, &page)
        .body(Empty::new())
        .unwrap();
    let (status, headers, body) = send(proxy, post).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains(&format!(" origin={UNIFIED} ")), "{body}");
    assert_eq!(headers["access-control-allow-origin"], page.as_str());
}

#[tokio::test]
async fn an_upstream_no_trusted_ca_vouches_for_is_sent_nothing() {
    let another_ca = tls();
    let tls = tls();
    let (api, asked) = api(&tls).await;
    let upstream = format!("https://127.0.0.1:{}", api.port());
    let (proxy, _) = proxy(&[PAGE], &upstream, BTreeMap::new(), &another_ca).await;

    let get = to(PAGE, Method::GET, "/api/cart")
        .header("cookie", "sid=1")
        .body(Empty::new())
        .unwrap();
    let (status, _, body) = send(proxy, get).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert!(body.contains(&upstream), "the answer names the upstream: {body}");
    assert!(body.contains("certificate"), "and says why: {body}");
    assert_eq!(asked.load(Ordering::Relaxed), 0, "the cookie never left");
}

#[tokio::test]
async fn an_http_upstream_is_reached_when_the_os_cas_cannot_be_read() {
    let tls = tls();
    let (secure, asked) = api(&tls).await;
    let (plain, reached) = common::dev_server_counting("127.0.0.1:0").await;
    let dev = Upstream {
        addr: common::dev_server("127.0.0.1:0").await,
        scheme: Scheme::Http,
    };
    let routes: Routes = [PAGE, "other.shop.localhost"]
        .into_iter()
        .map(|host| {
            (
                host.to_owned(),
                Route::Running {
                    upstream: dev,
                    pid: 1,
                },
            )
        })
        .collect();
    let proxy = Proxy::new(shared(routes)).trusting(Arc::new(|| {
        Err(std::io::Error::other("no system CA bundle found"))
    }));
    let forwarding = |upstream: String| Approved {
        forwards: BTreeMap::from([("/api".to_owned(), upstream)]),
        ..Approved::default()
    };
    proxy.set_approved(ApprovedByHost::new(BTreeMap::from([
        (
            PAGE.to_owned(),
            forwarding(format!("http://127.0.0.1:{}", plain.port())),
        ),
        (
            "other.shop.localhost".to_owned(),
            forwarding(format!("https://127.0.0.1:{}", secure.port())),
        ),
    ])));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(jiyu_proxy::serve(listener, Arc::new(proxy)));

    let get = to(PAGE, Method::GET, "/api/cart").body(Empty::new()).unwrap();
    let (status, _, body) = send(addr, get).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        reached.load(Ordering::Relaxed),
        1,
        "the http upstream answered: {body}"
    );

    let get = to("other.shop.localhost", Method::GET, "/api/cart")
        .body(Empty::new())
        .unwrap();
    let (status, _, body) = send(addr, get).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert!(body.contains("certificate"), "{body}");
    assert_eq!(
        asked.load(Ordering::Relaxed),
        0,
        "nothing went to the https upstream"
    );
}

#[tokio::test]
async fn a_forwarded_path_that_would_climb_above_the_upstream_s_path_is_refused() {
    let tls = tls();
    let (api, asked) = api(&tls).await;
    let upstream = format!("https://127.0.0.1:{}/v1", api.port());
    let (proxy, _) = proxy(&[PAGE], &upstream, BTreeMap::new(), &tls).await;

    for path in ["/api/../admin", "/api/%2e%2e/admin", "/api/..%2fadmin"] {
        let get = to(PAGE, Method::GET, path).body(Empty::new()).unwrap();
        let (status, _, body) = send(proxy, get).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {body}");
    }
    assert_eq!(asked.load(Ordering::Relaxed), 0, "nothing reached the upstream");

    let get = to(PAGE, Method::GET, "/api/.well-known/a..b")
        .body(Empty::new())
        .unwrap();
    let (status, _, body) = send(proxy, get).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("path=/v1/.well-known/a..b"), "{body}");
}

#[tokio::test]
async fn a_forward_to_what_is_not_a_url_says_so() {
    let (proxy, _) = proxy(&[PAGE], "dev-api.example.com", BTreeMap::new(), &tls()).await;
    let get = to(PAGE, Method::GET, "/api/cart").body(Empty::new()).unwrap();
    let (status, _, body) = send(proxy, get).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(body.contains("`dev-api.example.com`"), "{body}");
}

#[tokio::test]
async fn a_forward_with_credentials_in_its_url_sends_nothing_and_names_no_secret() {
    let tls = tls();
    let (api, asked) = api(&tls).await;
    let upstream = format!("https://user:secret@127.0.0.1:{}", api.port());
    let (proxy, _) = proxy(&[PAGE], &upstream, BTreeMap::new(), &tls).await;

    let get = to(PAGE, Method::GET, "/api/cart")
        .header("cookie", "sid=1")
        .body(Empty::new())
        .unwrap();
    let (status, _, body) = send(proxy, get).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert!(
        body.contains(&format!("https://127.0.0.1:{}", api.port())),
        "the answer names the upstream: {body}"
    );
    assert!(body.contains("user name or password"), "and says why: {body}");
    assert!(!body.contains("secret"), "{body}");
    assert_eq!(asked.load(Ordering::Relaxed), 0, "the cookie never left");
}

#[tokio::test]
async fn a_forward_to_what_is_not_a_url_names_no_secret() {
    let (proxy, _) = proxy(
        &[PAGE],
        "user:secret@dev-api.example.com",
        BTreeMap::new(),
        &tls(),
    )
    .await;
    let get = to(PAGE, Method::GET, "/api/cart").body(Empty::new()).unwrap();
    let (status, _, body) = send(proxy, get).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(body.contains("`dev-api.example.com`"), "{body}");
}

#[tokio::test]
async fn an_upstream_answer_with_as_many_headers_as_node_sends_is_carried() {
    let tls = tls();
    let (api, _) = api(&tls).await;
    let upstream = format!("https://127.0.0.1:{}/v1", api.port());
    let (proxy, _) = proxy(&[PAGE], &upstream, BTreeMap::new(), &tls).await;
    let stream = TcpStream::connect(proxy).await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::Builder::new()
        .max_headers(2000)
        .handshake(TokioIo::new(stream))
        .await
        .unwrap();
    tokio::spawn(conn);
    let get = to(PAGE, Method::GET, "/api/many")
        .body(Empty::<Bytes>::new())
        .unwrap();
    let res = tokio::time::timeout(Duration::from_secs(10), sender.send_request(get))
        .await
        .expect("the upstream answer was carried")
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers().get_all("link").iter().count(), 1500);
}

#[tokio::test]
async fn a_forward_sends_nothing_while_the_oss_cas_cannot_be_read_and_reaches_the_upstream_once_they_can() {
    let tls = tls();
    let (api, asked) = api(&tls).await;
    let upstream = format!("https://127.0.0.1:{}", api.port());
    let readable = Arc::new(AtomicBool::new(false));
    let can_read = readable.clone();
    let ca = tls.ca.clone();
    let roots: Roots = Arc::new(move || {
        if can_read.load(Ordering::Relaxed) {
            Ok(ca.clone())
        } else {
            Err(std::io::Error::other("the keychain is locked"))
        }
    });
    let (proxy, _) = proxy_trusting(&[PAGE], &upstream, BTreeMap::new(), roots).await;
    let get = || {
        to(PAGE, Method::GET, "/api/cart")
            .header("cookie", "sid=1")
            .body(Empty::new())
            .unwrap()
    };

    let (status, _, body) = send(proxy, get()).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert!(
        body.contains(&format!("jiyu cannot check the certificate of {upstream}")),
        "{body}"
    );
    assert!(body.contains("the keychain is locked"), "{body}");
    assert_eq!(asked.load(Ordering::Relaxed), 0, "the cookie never left");

    readable.store(true, Ordering::Relaxed);
    let (status, _, body) = send(proxy, get()).await;
    assert_eq!(status, StatusCode::OK, "a failed read is tried again: {body}");
    assert_eq!(asked.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn an_upstream_that_does_not_answer_is_named_without_the_path_or_the_query() {
    let tls = tls();
    let held = tokio::net::TcpSocket::new_v4().unwrap();
    held.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let closed = held.local_addr().unwrap();
    let upstream = format!("https://127.0.0.1:{}", closed.port());
    let (proxy, _) = proxy(&[PAGE], &upstream, BTreeMap::new(), &tls).await;

    let get = to(PAGE, Method::GET, "/api/orders/42?token=secret")
        .body(Empty::new())
        .unwrap();
    let (status, _, body) = send(proxy, get).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert!(
        body.starts_with(&format!("jiyu could not reach {upstream}, ")),
        "{body}"
    );
    assert!(!body.contains("orders"), "{body}");
    assert!(!body.contains("secret"), "{body}");
}
