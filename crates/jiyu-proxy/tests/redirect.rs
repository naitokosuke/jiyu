//! The listener on port 80, which answers everything with the same name
//! over HTTPS (requirements: 使用ポート).

use std::time::Duration;

use http_body_util::Empty;
use hyper::body::Bytes;
use hyper::header::{HOST, LOCATION};
use hyper::{Request, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::net::{TcpListener, TcpStream};

/// 307 keeps the method and is not cached, so nothing lingers in the
/// browser if jiyu is removed and something else takes port 80.
#[tokio::test]
async fn http_is_answered_with_the_same_name_over_https() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(jiyu_proxy::serve_redirect(listener));

    for (method, path, expected) in [
        ("GET", "/", "https://main.shop.localhost/"),
        ("GET", "/cart?x=1", "https://main.shop.localhost/cart?x=1"),
        ("POST", "/checkout", "https://main.shop.localhost/checkout"),
    ] {
        let stream = TcpStream::connect(addr).await.unwrap();
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .unwrap();
        tokio::spawn(conn);

        let req = Request::builder()
            .method(method)
            .uri(path)
            .header(HOST, "main.shop.localhost")
            .body(Empty::<Bytes>::new())
            .unwrap();
        let res = tokio::time::timeout(Duration::from_secs(5), sender.send_request(req))
            .await
            .expect("the redirect listener answered")
            .unwrap();

        assert_eq!(res.status(), StatusCode::TEMPORARY_REDIRECT, "{method} {path}");
        assert_eq!(res.headers()[LOCATION], expected, "{method} {path}");
    }
}
