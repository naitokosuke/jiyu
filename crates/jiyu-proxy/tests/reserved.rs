//! The listener on a port held for a project's unified origin (ADR 0008).
//!
//! The user is sent to this number by an API's allow-list, so what they
//! meet has to be the list of worktrees rather than a refused connection.

use std::sync::Arc;
use std::time::Duration;

use http_body_util::{BodyExt, Empty};
use hyper::body::Bytes;
use hyper::header::{CONTENT_TYPE, HOST};
use hyper::{Request, StatusCode};
use hyper_util::rt::TokioIo;
use jiyu_core::routes::{Route, Routes};
use jiyu_core::server::{Scheme, Upstream};
use jiyu_proxy::Proxy;
use tokio::net::{TcpListener, TcpStream};

fn running(hosts: &[&str]) -> Routes {
    hosts
        .iter()
        .map(|host| {
            let route = Route::Running {
                upstream: Upstream {
                    addr: "127.0.0.1:5173".parse().unwrap(),
                    scheme: Scheme::Http,
                },
                pid: 42,
            };
            ((*host).to_owned(), route)
        })
        .collect()
}

async fn get(addr: std::net::SocketAddr, path: &str) -> (StatusCode, String, String) {
    get_as(addr, path, &format!("localhost:{}", addr.port())).await
}

async fn get_as(addr: std::net::SocketAddr, path: &str, host: &str) -> (StatusCode, String, String) {
    let stream = TcpStream::connect(addr).await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .unwrap();
    tokio::spawn(conn);
    let req = Request::builder()
        .uri(path)
        .header(HOST, host)
        .body(Empty::<Bytes>::new())
        .unwrap();
    let res = tokio::time::timeout(Duration::from_secs(5), sender.send_request(req))
        .await
        .expect("the held port answered")
        .unwrap();
    let status = res.status();
    let kind = res.headers()[CONTENT_TYPE].to_str().unwrap().to_owned();
    let body = res.into_body().collect().await.unwrap().to_bytes();
    (status, kind, String::from_utf8(body.to_vec()).unwrap())
}

#[tokio::test]
async fn the_held_port_names_the_worktrees_whatever_is_asked_of_it() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let routes = jiyu_proxy::routes::shared(running(&["main.shop.localhost", "fix-cart.shop.localhost"]));
    tokio::spawn(jiyu_proxy::serve_reserved(
        listener,
        Arc::new(Proxy::new(routes)),
        addr.port(),
        "shop".to_owned(),
    ));

    // With no project declaring the path an auth provider sends the
    // browser back to, it is as much this port as `/` is.
    for path in ["/", "/callback?code=1", "/api/cart"] {
        let (status, kind, body) = get(addr, path).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        assert!(kind.starts_with("text/html"), "{path}: {kind}");
        assert!(body.contains("https://main.shop.localhost"), "{path}");
        assert!(body.contains("https://fix-cart.shop.localhost"), "{path}");
        assert!(body.contains("shop"), "{path}");
        assert!(body.contains(&addr.port().to_string()), "{path}");
    }
}

#[tokio::test]
async fn with_nothing_running_the_page_says_so_rather_than_listing_nothing() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let routes = jiyu_proxy::routes::shared(Routes::default());
    tokio::spawn(jiyu_proxy::serve_reserved(
        listener,
        Arc::new(Proxy::new(routes)),
        addr.port(),
        "shop".to_owned(),
    ));

    let (status, _, body) = get(addr, "/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("No dev servers are running"), "{body}");
}

#[tokio::test]
async fn the_held_port_names_nothing_to_a_host_that_is_not_loopback() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let routes = jiyu_proxy::routes::shared(running(&["main.shop.localhost"]));
    tokio::spawn(jiyu_proxy::serve_reserved(
        listener,
        Arc::new(Proxy::new(routes)),
        addr.port(),
        "shop".to_owned(),
    ));

    for host in ["attacker.example", "main.shop.localhost", "127.0.0.2"] {
        let host = format!("{host}:{}", addr.port());
        let (status, kind, body) = get_as(addr, "/callback?code=1", &host).await;
        assert_eq!(status, StatusCode::MISDIRECTED_REQUEST, "{host}");
        assert!(kind.starts_with("text/plain"), "{host}: {kind}");
        assert!(!body.contains("shop"), "{host}: {body}");
    }

    for host in ["127.0.0.1", "[::1]"] {
        let host = format!("{host}:{}", addr.port());
        let (status, _, body) = get_as(addr, "/", &host).await;
        assert_eq!(status, StatusCode::OK, "{host}");
        assert!(body.contains("https://main.shop.localhost"), "{host}");
    }
}
