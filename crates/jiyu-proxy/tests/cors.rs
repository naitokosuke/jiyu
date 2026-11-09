//! What the proxy makes of a CORS refusal it carried (ADR 0037).

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;

use http_body_util::{BodyExt, Empty, Full};
use hyper::body::{Bytes, Incoming};
use hyper::header::HOST;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use jiyu_core::server::{Scheme, Upstream};
use jiyu_proxy::cors::{Reason, Refusal};
use jiyu_proxy::routes::shared;
use jiyu_proxy::{Proxy, Route, Routes};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

const PAGE: &str = "https://main.shop.localhost";
const API: &str = "api.main.shop.localhost";

/// A dev API whose answers are named by their path.
async fn api() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service_fn(answer))
                    .await;
            });
        }
    });
    addr
}

async fn answer(req: Request<Incoming>) -> Result<Response<Full<Bytes>>, Infallible> {
    let origin = req.headers().get("origin").cloned();
    let mut res = Response::new(Full::new(Bytes::new()));
    let headers = res.headers_mut();
    match (req.method(), req.uri().path()) {
        // `cors({ origin: "http://localhost:3000" })` in Express: the one
        // origin it allows, whoever asks.
        (_, "/fixed") => {
            headers.insert(
                "access-control-allow-origin",
                "http://localhost:3000".parse().unwrap(),
            );
        }
        (_, "/reflects") => {
            if let Some(origin) = origin {
                headers.insert("access-control-allow-origin", origin);
            }
        }
        (&Method::OPTIONS, "/none") => *res.status_mut() = StatusCode::NOT_FOUND,
        (_, "/api/refuses") => {
            headers.insert(
                "access-control-allow-origin",
                "http://localhost:3000".parse().unwrap(),
            );
            *res.status_mut() = StatusCode::FORBIDDEN;
        }
        _ => {}
    }
    Ok(res)
}

struct Fixture {
    addr: SocketAddr,
    proxy: Arc<Proxy>,
    began: mpsc::Receiver<Refusal>,
}

async fn fixture() -> Fixture {
    let upstream = Upstream {
        addr: api().await,
        scheme: Scheme::Http,
    };
    let routes: Routes = ["main.shop.localhost", API]
        .into_iter()
        .map(|host| (host.to_owned(), Route::Running { upstream, pid: 1 }))
        .collect();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let proxy = Arc::new(Proxy::new(shared(routes)));
    let (tell, began) = mpsc::channel(8);
    proxy.cors().tell(tell);
    tokio::spawn(jiyu_proxy::serve(listener, Arc::clone(&proxy)));
    Fixture { addr, proxy, began }
}

async fn send(proxy: SocketAddr, req: Request<Empty<Bytes>>) -> StatusCode {
    let stream = TcpStream::connect(proxy).await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .unwrap();
    tokio::spawn(conn);
    let res = sender.send_request(req).await.unwrap();
    let status = res.status();
    let _ = res.into_body().collect().await;
    status
}

fn from_page(method: Method, host: &str, path: &str) -> hyper::http::request::Builder {
    Request::builder()
        .method(method)
        .uri(path)
        .header(HOST, host)
        .header("origin", PAGE)
        .header("sec-fetch-mode", "cors")
}

fn fetch(path: &str) -> Request<Empty<Bytes>> {
    from_page(Method::GET, API, path).body(Empty::new()).unwrap()
}

#[tokio::test]
async fn a_refusal_names_the_origin_the_api_allows_and_begins_once() {
    let mut fixture = fixture().await;
    send(fixture.addr, fetch("/fixed?page=1")).await;

    let kept = fixture.proxy.cors().now();
    assert_eq!(kept.len(), 1, "{kept:?}");
    let refusal = &kept[0];
    assert_eq!((refusal.project.as_str(), refusal.api.as_str()), ("shop", "api"));
    assert_eq!(refusal.host, API);
    assert_eq!(refusal.path, "/fixed", "no query");
    assert_eq!(refusal.origin, PAGE);
    assert_eq!(refusal.reason, Reason::OtherOrigin);
    assert_eq!(refusal.allowed, ["http://localhost:3000"]);
    assert_eq!(fixture.began.try_recv().ok().as_ref(), Some(refusal));

    send(fixture.addr, fetch("/fixed")).await;
    assert!(fixture.began.try_recv().is_err(), "still the same refusal");
    assert_eq!(fixture.proxy.cors().now().len(), 1);
}

#[tokio::test]
async fn an_answer_that_lets_the_page_in_ends_the_refusal() {
    let mut fixture = fixture().await;
    send(fixture.addr, fetch("/fixed")).await;
    assert_eq!(fixture.proxy.cors().now().len(), 1);

    send(fixture.addr, fetch("/reflects")).await;
    assert!(fixture.proxy.cors().now().is_empty());

    send(fixture.addr, fetch("/fixed")).await;
    assert!(fixture.began.try_recv().is_ok());
    assert!(
        fixture.began.try_recv().is_ok(),
        "begun again, and handed on again"
    );
}

#[tokio::test]
async fn a_preflight_the_api_does_not_answer_is_the_refusal() {
    let fixture = fixture().await;
    let preflight = from_page(Method::OPTIONS, API, "/none")
        .header("access-control-request-method", "PUT")
        .body(Empty::new())
        .unwrap();
    assert_eq!(send(fixture.addr, preflight).await, StatusCode::NOT_FOUND);
    let kept = fixture.proxy.cors().now();
    assert_eq!(kept[0].reason, Reason::PreflightStatus);
    assert!(kept[0].preflight);
    assert_eq!(kept[0].status, 404);
}

#[tokio::test]
async fn an_api_behind_the_dev_server_refusing_the_origin_is_seen_by_what_it_names() {
    let fixture = fixture().await;
    let own = from_page(Method::POST, "main.shop.localhost", "/api/refuses")
        .body(Empty::new())
        .unwrap();
    send(fixture.addr, own).await;
    let kept = fixture.proxy.cors().now();
    assert_eq!(kept[0].api, "/api");
    assert_eq!(kept[0].allowed, ["http://localhost:3000"]);
}

#[tokio::test]
async fn only_a_request_the_browser_checks_from_a_page_jiyu_serves_is_judged() {
    let fixture = fixture().await;
    let elsewhere = Request::get("/fixed")
        .header(HOST, API)
        .header("origin", "https://evil.example.com")
        .header("sec-fetch-mode", "cors")
        .body(Empty::new())
        .unwrap();
    send(fixture.addr, elsewhere).await;
    let image = Request::get("/fixed")
        .header(HOST, API)
        .header("origin", PAGE)
        .header("sec-fetch-mode", "no-cors")
        .body(Empty::new())
        .unwrap();
    send(fixture.addr, image).await;
    let curl = Request::get("/fixed")
        .header(HOST, API)
        .body(Empty::new())
        .unwrap();
    send(fixture.addr, curl).await;
    assert!(fixture.proxy.cors().now().is_empty());
}

#[tokio::test]
async fn a_rewrite_that_puts_the_page_back_into_the_answer_is_no_refusal() {
    let fixture = fixture().await;
    fixture.proxy.set_rewrites(jiyu_core::rewrite::Rewrites::new(
        [(
            "shop".to_owned(),
            jiyu_core::rewrite::Rewrite {
                origin: Some("http://localhost:3000".to_owned()),
                ..Default::default()
            },
        )]
        .into_iter()
        .collect(),
    ));
    send(fixture.addr, fetch("/fixed")).await;
    assert!(fixture.proxy.cors().now().is_empty());
}
