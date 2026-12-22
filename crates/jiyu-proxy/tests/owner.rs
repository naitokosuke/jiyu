mod common;

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{HOST_NAME, body_text, dev_server, dev_server_https};
use http_body_util::Empty;
use hyper::body::{Bytes, Incoming};
use hyper::header::{AUTHORIZATION, HOST};
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use jiyu_core::server::{Scheme, Upstream};
use jiyu_proxy::owner::OwnerCheck;
use jiyu_proxy::routes::shared;
use jiyu_proxy::{Proxy, Route, Routes, Timeouts};
use tokio::io::AsyncReadExt;
use tokio::net::{TcpListener, TcpStream};

async fn proxy_checking(upstream: Upstream, check: OwnerCheck) -> SocketAddr {
    let routes: Routes = [(HOST_NAME.to_owned(), Route::Running { upstream, pid: 1 })]
        .into_iter()
        .collect();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let timeouts = Timeouts {
        connect: Duration::from_millis(300),
        restart_grace: Duration::from_millis(300),
    };
    let proxy = Proxy::with_timeouts(shared(routes), timeouts).checking_owners(check);
    tokio::spawn(jiyu_proxy::serve(listener, Arc::new(proxy)));
    addr
}

async fn send(proxy: SocketAddr, req: Request<Empty<Bytes>>) -> Response<Incoming> {
    let stream = TcpStream::connect(proxy).await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .unwrap();
    tokio::spawn(conn);
    sender.send_request(req).await.unwrap()
}

fn request() -> Request<Empty<Bytes>> {
    Request::get("/echo")
        .header(HOST, format!("{HOST_NAME}:8480"))
        .header(AUTHORIZATION, "Bearer secret")
        .body(Empty::new())
        .unwrap()
}

fn foreign() -> OwnerCheck {
    Arc::new(|_, _| false)
}

fn recording(seen: Arc<Mutex<Vec<(SocketAddr, SocketAddr)>>>) -> OwnerCheck {
    Arc::new(move |local, peer| {
        seen.lock().unwrap().push((local, peer));
        true
    })
}

async fn listener_counting_bytes() -> (SocketAddr, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let received = Arc::new(AtomicUsize::new(0));
    let counter = received.clone();
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let counter = counter.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                while let Ok(read) = stream.read(&mut buf).await {
                    if read == 0 {
                        break;
                    }
                    counter.fetch_add(read, Ordering::Relaxed);
                }
            });
        }
    });
    (addr, received)
}

#[tokio::test]
async fn a_port_another_user_holds_is_refused_and_sent_nothing() {
    let (addr, received) = listener_counting_bytes().await;
    let upstream = Upstream {
        addr,
        scheme: Scheme::Http,
    };
    let proxy = proxy_checking(upstream, foreign()).await;

    let res = send(proxy, request()).await;

    assert_eq!(res.status(), StatusCode::BAD_GATEWAY);
    assert!(body_text(res).await.contains("not answering"));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(received.load(Ordering::Relaxed), 0, "no request bytes reach it");
}

#[tokio::test]
async fn an_https_port_another_user_holds_gets_no_handshake() {
    let (addr, received) = listener_counting_bytes().await;
    let upstream = Upstream {
        addr,
        scheme: Scheme::Https,
    };
    let proxy = proxy_checking(upstream, foreign()).await;

    let res = send(proxy, request()).await;

    assert_eq!(res.status(), StatusCode::BAD_GATEWAY);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(received.load(Ordering::Relaxed), 0, "not even a ClientHello");
}

#[tokio::test]
async fn a_port_of_this_user_is_reached_after_the_check() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let addr = dev_server("127.0.0.1:0").await;
    let upstream = Upstream {
        addr,
        scheme: Scheme::Http,
    };
    let proxy = proxy_checking(upstream, recording(seen.clone())).await;

    let res = send(proxy, request()).await;

    assert_eq!(res.status(), StatusCode::OK);
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "checked once, on connecting");
    assert_eq!(seen[0].1, addr);
    assert!(seen[0].0.ip().is_loopback());
}

#[tokio::test]
async fn an_https_port_of_this_user_is_reached_after_the_check() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let addr = dev_server_https().await;
    let upstream = Upstream {
        addr,
        scheme: Scheme::Https,
    };
    let proxy = proxy_checking(upstream, recording(seen.clone())).await;

    let res = send(proxy, request()).await;

    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(seen.lock().unwrap().first().map(|(_, peer)| *peer), Some(addr));
}
