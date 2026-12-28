//! What the proxy makes of a CORS refusal it carried (ADR 0037).

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;

use http_body_util::{BodyExt, Empty, Full};
use hyper::HeaderMap;
use hyper::body::{Bytes, Incoming};
use hyper::header::HOST;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use jiyu_core::rewrite::{Approved, ApprovedByHost, Rewrite};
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
    if let Some(origin) = &origin {
        headers.insert("x-seen-origin", origin.clone());
    }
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
    exchange(proxy, req).await.0
}

async fn exchange(proxy: SocketAddr, req: Request<Empty<Bytes>>) -> (StatusCode, HeaderMap) {
    let stream = TcpStream::connect(proxy).await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .unwrap();
    tokio::spawn(conn);
    let res = sender.send_request(req).await.unwrap();
    let (parts, body) = res.into_parts();
    let _ = body.collect().await;
    (parts.status, parts.headers)
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).map(|v| v.to_str().unwrap())
}

/// The approved settings of `host`, for its API `api` alone.
fn approve(proxy: &Proxy, host: &str, api: &str, origin: Option<&str>, allow_cors: bool) {
    let rewrite = Rewrite {
        origin: origin.map(str::to_owned),
        ..Default::default()
    };
    proxy.set_approved(ApprovedByHost::new(
        [(
            host.to_owned(),
            Approved {
                rewrites: [(api.to_owned(), rewrite)].into_iter().collect(),
                allow_cors: if allow_cors {
                    vec![api.to_owned()]
                } else {
                    Vec::new()
                },
                ..Approved::default()
            },
        )]
        .into_iter()
        .collect(),
    ));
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

#[tokio::test]
async fn an_approved_project_presents_its_origin_and_answers_the_page_its_own() {
    let fixture = fixture().await;
    approve(&fixture.proxy, API, "api", Some("http://localhost:3000"), false);
    let (_, headers) = exchange(fixture.addr, fetch("/fixed")).await;
    assert_eq!(header(&headers, "x-seen-origin"), Some("http://localhost:3000"));
    assert_eq!(header(&headers, "access-control-allow-origin"), Some(PAGE));
    assert!(fixture.proxy.cors().now().is_empty());

    // Another name of the project, with its own config, is not approved.
    let other = from_page(Method::GET, "main.shop.localhost", "/fixed")
        .body(Empty::new())
        .unwrap();
    let (_, headers) = exchange(fixture.addr, other).await;
    assert_eq!(header(&headers, "x-seen-origin"), Some(PAGE));
}

#[tokio::test]
async fn a_rewrite_for_a_path_leaves_the_rest_of_the_page_alone() {
    let fixture = fixture().await;
    let page = "main.shop.localhost";
    approve(&fixture.proxy, page, "/api", Some("http://localhost:3000"), false);
    let to = |path: &str| from_page(Method::POST, page, path).body(Empty::new()).unwrap();
    let (_, headers) = exchange(fixture.addr, to("/api/refuses")).await;
    assert_eq!(header(&headers, "x-seen-origin"), Some("http://localhost:3000"));
    // What the page sends its own server, such as a form or a server
    // action that checks the `Origin` against the `Host`, is as it was.
    let (_, headers) = exchange(fixture.addr, to("/checkout")).await;
    assert_eq!(header(&headers, "x-seen-origin"), Some(PAGE));
}

#[tokio::test]
async fn a_page_on_another_port_of_a_plain_http_name_gets_no_allowance() {
    let fixture = fixture().await;
    approve(&fixture.proxy, API, "api", None, true);
    let from = |origin: &str| {
        Request::get("/none")
            .header(HOST, API)
            .header("origin", origin)
            .body(Empty::new())
            .unwrap()
    };
    let squatter = "http://main.shop.localhost:9999";
    let (_, headers) = exchange(fixture.addr, from(squatter)).await;
    assert_eq!(header(&headers, "access-control-allow-origin"), None);
    let (_, headers) = exchange(fixture.addr, from("http://main.shop.localhost")).await;
    assert_eq!(header(&headers, "access-control-allow-origin"), None);

    let own = format!("http://main.shop.localhost:{}", fixture.addr.port());
    let (_, headers) = exchange(fixture.addr, from(&own)).await;
    assert_eq!(
        header(&headers, "access-control-allow-origin"),
        Some(own.as_str())
    );
}

#[tokio::test]
async fn the_users_own_setting_comes_before_the_projects() {
    let fixture = fixture().await;
    approve(&fixture.proxy, API, "api", Some("http://localhost:3000"), false);
    fixture.proxy.set_rewrites(jiyu_core::rewrite::Rewrites::new(
        [(
            "shop".to_owned(),
            Rewrite {
                origin: Some("http://localhost:5173".to_owned()),
                ..Default::default()
            },
        )]
        .into_iter()
        .collect(),
    ));
    let (_, headers) = exchange(fixture.addr, fetch("/fixed")).await;
    assert_eq!(header(&headers, "x-seen-origin"), Some("http://localhost:5173"));
}

#[tokio::test]
async fn an_approved_allowance_answers_the_preflight_and_lets_the_page_read_the_answer() {
    let fixture = fixture().await;
    approve(&fixture.proxy, API, "api", None, true);
    let preflight = from_page(Method::OPTIONS, API, "/none")
        .header("access-control-request-method", "PUT")
        .header("access-control-request-headers", "authorization")
        .body(Empty::new())
        .unwrap();
    let (status, headers) = exchange(fixture.addr, preflight).await;
    assert_eq!(status, StatusCode::OK, "the API's own 404 would stop the browser");
    assert_eq!(header(&headers, "access-control-allow-origin"), Some(PAGE));
    assert_eq!(header(&headers, "access-control-allow-credentials"), Some("true"));
    assert_eq!(header(&headers, "access-control-allow-methods"), Some("PUT"));
    assert_eq!(
        header(&headers, "access-control-allow-headers"),
        Some("authorization")
    );
    assert_eq!(header(&headers, "vary"), Some("Origin"));

    let (_, headers) = exchange(fixture.addr, fetch("/none")).await;
    assert_eq!(header(&headers, "access-control-allow-origin"), Some(PAGE));
    assert_eq!(
        header(&headers, "x-seen-origin"),
        Some(PAGE),
        "the request itself is not changed"
    );
    assert!(fixture.proxy.cors().now().is_empty());

    let (status, headers) = exchange(fixture.addr, fetch("/api/refuses")).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "only a preflight is answered for the API"
    );
    assert_eq!(header(&headers, "access-control-allow-origin"), Some(PAGE));
}

#[tokio::test]
async fn an_allowance_is_only_for_a_page_jiyu_serves() {
    let fixture = fixture().await;
    approve(&fixture.proxy, API, "api", None, true);
    let elsewhere = Request::get("/none")
        .header(HOST, API)
        .header("origin", "https://evil.example.com")
        .body(Empty::new())
        .unwrap();
    let (_, headers) = exchange(fixture.addr, elsewhere).await;
    assert_eq!(header(&headers, "access-control-allow-origin"), None);
}

#[tokio::test]
async fn a_referer_only_rewrite_does_not_turn_a_refusal_into_an_allowance() {
    let fixture = fixture().await;
    fixture.proxy.set_approved(ApprovedByHost::new(
        [(
            API.to_owned(),
            Approved {
                rewrites: [(
                    "api".to_owned(),
                    Rewrite {
                        referer: Some("http://localhost:3000/".to_owned()),
                        ..Default::default()
                    },
                )]
                .into_iter()
                .collect(),
                ..Approved::default()
            },
        )]
        .into_iter()
        .collect(),
    ));
    let req = from_page(Method::GET, API, "/fixed")
        .header("referer", "https://main.shop.localhost/cart")
        .body(Empty::new())
        .unwrap();
    let (_, headers) = exchange(fixture.addr, req).await;
    assert_eq!(
        header(&headers, "x-seen-origin"),
        Some(PAGE),
        "the Origin was not changed"
    );
    assert_eq!(
        header(&headers, "access-control-allow-origin"),
        Some("http://localhost:3000"),
        "the API refused the page's own origin, and jiyu changed nothing it would put back"
    );
    assert_eq!(
        fixture.proxy.cors().now().len(),
        1,
        "and the refusal is diagnosed"
    );
}
