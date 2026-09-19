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
