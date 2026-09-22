//! The proxy over plain HTTP against real fake dev servers.

mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{HOST_NAME, body_text, dev_server, dev_server_https};
use http_body_util::{BodyExt, Empty};
use hyper::body::{Bytes, Incoming};
use hyper::header::{CONNECTION, HOST, UPGRADE};
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use jiyu_core::server::{Scheme, Upstream};
use jiyu_proxy::routes::shared;
use jiyu_proxy::{Proxy, Route, Routes, Timeouts};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

async fn proxy_to(upstream: Option<Upstream>) -> SocketAddr {
    let routes: Routes = upstream
        .map(|upstream| (HOST_NAME.to_owned(), Route::Running { upstream, pid: 1 }))
        .into_iter()
        .collect();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let timeouts = Timeouts {
        connect: Duration::from_millis(300),
        restart_grace: Duration::from_millis(300),
    };
    let proxy = Proxy::with_timeouts(shared(routes), timeouts);
    tokio::spawn(jiyu_proxy::serve(listener, Arc::new(proxy)));
    addr
}

#[allow(
    clippy::unnecessary_wraps,
    reason = "reads as the route handed to proxy_to, which takes none for no route"
)]
fn http(addr: SocketAddr) -> Option<Upstream> {
    Some(Upstream {
        addr,
        scheme: Scheme::Http,
    })
}

async fn send(proxy: SocketAddr, req: Request<Empty<Bytes>>) -> Response<Incoming> {
    let stream = TcpStream::connect(proxy).await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .unwrap();
    tokio::spawn(conn.with_upgrades());
    sender.send_request(req).await.unwrap()
}

fn get(path: &str) -> hyper::http::request::Builder {
    Request::get(path).header(HOST, format!("{HOST_NAME}:8480"))
}

/// A proxy that presents `http://localhost:1111` for the shop project.
async fn proxy_pinning_the_origin(upstream: Upstream) -> SocketAddr {
    let routes: Routes = [(HOST_NAME.to_owned(), Route::Running { upstream, pid: 1 })]
        .into_iter()
        .collect();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let proxy = Proxy::new(shared(routes));
    proxy.set_rewrites(jiyu_core::rewrite::Rewrites::new(
        [(
            "shop".to_owned(),
            jiyu_core::rewrite::Rewrite {
                origin: Some("http://localhost:1111".to_owned()),
                referer: Some("http://localhost:1111/".to_owned()),
            },
        )]
        .into_iter()
        .collect(),
    ));
    tokio::spawn(jiyu_proxy::serve(listener, Arc::new(proxy)));
    addr
}

#[tokio::test]
async fn presents_the_origin_the_upstream_expects_and_answers_the_browser_its_own() {
    let proxy = proxy_pinning_the_origin(http(dev_server("127.0.0.1:0").await).unwrap()).await;
    let request = get("/api")
        .header("origin", "https://main.shop.localhost")
        .header("referer", "https://main.shop.localhost/cart")
        .body(Empty::new())
        .unwrap();
    let res = send(proxy, request).await;

    assert_eq!(
        res.headers()
            .get("access-control-allow-origin")
            .map(|v| v.to_str().unwrap()),
        Some("https://main.shop.localhost"),
        "the browser sees its own origin allowed"
    );
    assert_eq!(
        res.headers()
            .get("access-control-allow-credentials")
            .map(|v| v.to_str().unwrap()),
        Some("true"),
        "credentials keep working"
    );
    assert!(
        res.headers()
            .get_all("vary")
            .iter()
            .any(|v| v.to_str().unwrap().eq_ignore_ascii_case("origin")),
        "the answer depends on the origin that asked"
    );
    assert_eq!(
        body_text(res).await,
        "origin=http://localhost:1111 referer=http://localhost:1111/",
        "the upstream saw the origin it expects"
    );
}

/// Any site on the web can reach `*.localhost` — it resolves to loopback,
/// and jiyu's certificates are trusted — so a page elsewhere must not get
/// jiyu to present the origin the API expects and hand back the answer.
#[tokio::test]
async fn a_page_on_another_site_gets_no_help_reaching_the_dev_api() {
    let proxy = proxy_pinning_the_origin(http(dev_server("127.0.0.1:0").await).unwrap()).await;
    let request = get("/api")
        .header("origin", "https://evil.example.com")
        .body(Empty::new())
        .unwrap();
    let res = send(proxy, request).await;

    assert!(
        res.headers().get("access-control-allow-origin").is_none(),
        "the upstream never allowed that origin, and jiyu must not say it did"
    );
    assert_eq!(
        body_text(res).await,
        "origin=https://evil.example.com referer=",
        "the upstream saw the origin that really asked"
    );
}

/// A stylesheet, a font, an image, a plain script and an ordinary
/// navigation all carry a `Referer` and no `Origin`. Those are the requests
/// an API that allow-lists by `Referer` sees, so the rewrite has to reach
/// them; the `Origin` the browser withheld is still not invented.
#[tokio::test]
async fn presents_the_referer_of_a_request_that_carries_no_origin() {
    let proxy = proxy_pinning_the_origin(http(dev_server("127.0.0.1:0").await).unwrap()).await;
    let request = get("/api")
        .header("referer", "https://main.shop.localhost/cart")
        .body(Empty::new())
        .unwrap();
    let res = send(proxy, request).await;

    assert!(
        res.headers().get("access-control-allow-origin").is_none(),
        "the browser sent no origin, so there is none to reflect back to it"
    );
    assert_eq!(
        body_text(res).await,
        "origin= referer=http://localhost:1111/",
        "the upstream saw the referer it expects, and no invented origin"
    );
}

/// The `Referer` answers the same question about provenance the `Origin`
/// does, so it is held against the names jiyu serves in the same way: a
/// page elsewhere gets no help reaching the dev API by sending one.
#[tokio::test]
async fn a_referer_from_another_site_gets_no_help_reaching_the_dev_api() {
    let proxy = proxy_pinning_the_origin(http(dev_server("127.0.0.1:0").await).unwrap()).await;
    let request = get("/api")
        .header("referer", "https://evil.example.com/page")
        .body(Empty::new())
        .unwrap();
    let res = send(proxy, request).await;

    assert!(
        res.headers().get("access-control-allow-origin").is_none(),
        "the upstream never allowed that origin, and jiyu must not say it did"
    );
    assert_eq!(
        body_text(res).await,
        "origin= referer=https://evil.example.com/page",
        "the upstream saw the referer that really asked"
    );
}

/// curl and server-to-server calls send neither header; adding one would
/// tell the upstream something that is not so.
#[tokio::test]
async fn a_request_with_neither_header_passes_through_untouched() {
    let proxy = proxy_pinning_the_origin(http(dev_server("127.0.0.1:0").await).unwrap()).await;
    let res = send(proxy, get("/api").body(Empty::new()).unwrap()).await;
    assert!(res.headers().get("access-control-allow-origin").is_none());
    assert_eq!(body_text(res).await, "origin= referer=");
}

#[tokio::test]
async fn forwards_with_the_original_host_and_forwarding_headers() {
    let proxy = proxy_to(http(dev_server("127.0.0.1:0").await)).await;
    let res = send(proxy, get("/echo?a=1").body(Empty::new()).unwrap()).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        body_text(res).await,
        format!("host={HOST_NAME}:8480 xfh={HOST_NAME}:8480 xfp=http xff=127.0.0.1 hops=1 path=/echo?a=1")
    );
}

#[tokio::test]
async fn reaches_a_dev_server_listening_only_on_ipv6() {
    let Ok(listener) = std::net::TcpListener::bind("[::1]:0") else {
        return; // No IPv6 loopback on this machine.
    };
    drop(listener);
    let proxy = proxy_to(http(dev_server("[::1]:0").await)).await;
    let res = send(proxy, get("/echo").body(Empty::new()).unwrap()).await;
    assert_eq!(res.status(), StatusCode::OK);
}

#[tokio::test]
async fn reaches_a_dev_server_listening_with_https() {
    let upstream = Upstream {
        addr: dev_server_https().await,
        scheme: Scheme::Https,
    };
    let proxy = proxy_to(Some(upstream)).await;
    let res = send(proxy, get("/echo").body(Empty::new()).unwrap()).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert!(
        body_text(res)
            .await
            .starts_with(&format!("host={HOST_NAME}:8480 "))
    );
}

#[tokio::test]
async fn unknown_host_is_not_found() {
    let proxy = proxy_to(None).await;
    let res = send(proxy, get("/").body(Empty::new()).unwrap()).await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn stopped_dev_server_is_a_bad_gateway() {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let proxy = proxy_to(http(socket.local_addr().unwrap())).await;
    let res = send(proxy, get("/").body(Empty::new()).unwrap()).await;
    assert_eq!(res.status(), StatusCode::BAD_GATEWAY);
}

/// A dev server that closes its listener and opens it again keeps its
/// process and its port, so detection reports nothing and the route never
/// changes. The name has to come back anyway.
#[tokio::test]
async fn a_dev_server_that_reopens_where_it_was_is_reached_again() {
    // A port nothing listens on yet, so the first request is refused.
    let addr = {
        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        taken.local_addr().unwrap()
    };
    let proxy = proxy_to(http(addr)).await;

    let refused = send(proxy, get("/echo").body(Empty::new()).unwrap()).await;
    assert_eq!(refused.status(), StatusCode::BAD_GATEWAY);

    // The same address, listening again — as the same process would.
    let served = dev_server(&addr.to_string()).await;
    assert_eq!(served, addr);

    let answered = send(proxy, get("/echo").body(Empty::new()).unwrap()).await;
    assert_eq!(
        answered.status(),
        StatusCode::OK,
        "the name must work again without the dev server changing process or port"
    );
}

#[tokio::test]
async fn a_request_looping_through_jiyu_is_stopped() {
    let proxy = proxy_to(http(dev_server("127.0.0.1:0").await)).await;
    let req = get("/echo")
        .header("x-jiyu-hops", "5")
        .body(Empty::new())
        .unwrap();
    assert_eq!(send(proxy, req).await.status(), StatusCode::LOOP_DETECTED);
}

#[tokio::test]
async fn streamed_responses_are_not_held_back() {
    let proxy = proxy_to(http(dev_server("127.0.0.1:0").await)).await;
    let res = send(proxy, get("/stream").body(Empty::new()).unwrap()).await;
    let started = Instant::now();
    let mut body = res.into_body();
    let first = body.frame().await.unwrap().unwrap().into_data().unwrap();
    assert_eq!(first, "data: first\n\n");
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "first chunk took {:?}",
        started.elapsed()
    );
    let second = body.frame().await.unwrap().unwrap().into_data().unwrap();
    assert_eq!(second, "data: second\n\n");
}

#[tokio::test]
async fn upgraded_connections_are_relayed_both_ways() {
    let proxy = proxy_to(http(dev_server("127.0.0.1:0").await)).await;
    let req = get("/upgrade")
        .header(CONNECTION, "upgrade")
        .header(UPGRADE, "echo")
        .body(Empty::new())
        .unwrap();
    let res = send(proxy, req).await;
    assert_eq!(res.status(), StatusCode::SWITCHING_PROTOCOLS);

    let mut io = TokioIo::new(hyper::upgrade::on(res).await.unwrap());
    io.write_all(b"hot update").await.unwrap();
    let mut buf = [0u8; 10];
    io.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"hot update");
}

/// Node sends `res.end(body)` chunked unless the length is set by hand,
/// which is how the frameworks this is for answer. Requiring a
/// `Content-Length` meant the guide page never appeared for them.
#[tokio::test]
async fn a_rejection_sent_chunked_is_recognised_too() {
    let proxy = proxy_to(http(dev_server("127.0.0.1:0").await)).await;
    let page = send(
        proxy,
        get("/vite-blocked-chunked")
            .header("sec-fetch-mode", "navigate")
            .body(Empty::new())
            .unwrap(),
    )
    .await;
    assert_eq!(page.status(), StatusCode::FORBIDDEN);
    let html = body_text(page).await;
    assert!(
        html.contains("Vite turned this name away"),
        "the guide page, not the bare rejection: {html}"
    );
}

#[tokio::test]
async fn a_host_check_rejection_becomes_a_page_with_the_fix() {
    let proxy = proxy_to(http(dev_server("127.0.0.1:0").await)).await;
    let page = send(
        proxy,
        get("/vite-blocked")
            .header("sec-fetch-mode", "navigate")
            .body(Empty::new())
            .unwrap(),
    )
    .await;
    assert_eq!(page.status(), StatusCode::FORBIDDEN);
    let html = body_text(page).await;
    assert!(html.contains("Vite turned this name away"));
    assert!(html.contains("allowedHosts: [..., '.localhost']"));

    // A script or fetch keeps the dev server's own answer.
    let fetch = send(
        proxy,
        get("/vite-blocked")
            .header("sec-fetch-mode", "cors")
            .body(Empty::new())
            .unwrap(),
    )
    .await;
    assert_eq!(fetch.status(), StatusCode::FORBIDDEN);
    assert!(body_text(fetch).await.starts_with("Blocked request."));
}
