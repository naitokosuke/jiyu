//! The unified origin's two-way conversion on the path route, with two
//! worktrees using one API at once (ADR 0008, ADR 0035).

use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;

use http_body_util::{BodyExt, Empty, Full};
use hyper::body::{Bytes, Incoming};
use hyper::header::{HOST, ORIGIN, REFERER};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use jiyu_core::server::{Scheme, Upstream};
use jiyu_core::unified::{Route as Way, UnifiedOrigin};
use jiyu_proxy::routes::shared;
use jiyu_proxy::{Proxy, Route, Routes};
use tokio::net::{TcpListener, TcpStream};

const UNIFIED: &str = "http://localhost:3000";
const WORKTREES: [&str; 2] = ["main.shop.localhost", "fix-cart.shop.localhost"];
const OTHER_PROJECT: &str = "main.blog.localhost";

type TestBody = http_body_util::combinators::BoxBody<Bytes, Infallible>;

/// A deployed dev API whose allow-list names the unified origin alone, as
/// both worktrees' dev servers pass `/api` on to it. It answers with what
/// it was shown, so a test can tell whose request it saw.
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

async fn answer(req: Request<Incoming>) -> Result<Response<TestBody>, Infallible> {
    let header = |name: &str| {
        req.headers()
            .get(name)
            .map_or_default(|v| v.to_str().unwrap().to_owned())
    };
    let body = format!(
        "origin={} referer={} path={}",
        header("origin"),
        header("referer"),
        req.uri().path()
    );
    let mut res = Response::new(Full::new(Bytes::from(body)).boxed());
    if !req.uri().path().starts_with("/api") {
        return Ok(res);
    }
    if header("origin") != UNIFIED {
        *res.status_mut() = StatusCode::FORBIDDEN;
        return Ok(res);
    }
    let headers = res.headers_mut();
    headers.insert("access-control-allow-origin", UNIFIED.parse().unwrap());
    headers.insert("access-control-allow-credentials", "true".parse().unwrap());
    if req.method() == Method::OPTIONS {
        headers.insert("access-control-allow-methods", "POST".parse().unwrap());
        *res.status_mut() = StatusCode::NO_CONTENT;
    } else {
        headers.append(
            "set-cookie",
            "sid=1; Domain=dev-api.example.com; Path=/; HttpOnly; SameSite=None"
                .parse()
                .unwrap(),
        );
        headers.append("set-cookie", "theme=dark; Path=/".parse().unwrap());
    }
    Ok(res)
}

async fn proxy(api: SocketAddr) -> SocketAddr {
    let upstream = Upstream {
        addr: api,
        scheme: Scheme::Http,
    };
    let routes: Routes = WORKTREES
        .iter()
        .chain([&OTHER_PROJECT])
        .map(|host| ((*host).to_owned(), Route::Running { upstream, pid: 1 }))
        .collect();
    let proxy = Proxy::new(shared(routes));
    let unified = UnifiedOrigin {
        origin: Some(UNIFIED.to_owned()),
        route: Way::Path,
        paths: vec!["/api".to_owned()],
        callbacks: Vec::new(),
    };
    proxy.set_unified(
        WORKTREES
            .iter()
            .map(|host| ((*host).to_owned(), unified.clone()))
            .collect::<HashMap<_, _>>(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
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

fn to(host: &str, method: Method, path: &str) -> hyper::http::request::Builder {
    Request::builder().method(method).uri(path).header(HOST, host)
}

struct Answer {
    status: StatusCode,
    allow_origin: Option<String>,
    varies_by_origin: bool,
    cookies: Vec<String>,
    body: String,
}

async fn read(res: Response<Incoming>) -> Answer {
    let headers = res.headers();
    let answer = Answer {
        status: res.status(),
        allow_origin: headers
            .get("access-control-allow-origin")
            .map(|v| v.to_str().unwrap().to_owned()),
        varies_by_origin: headers
            .get_all("vary")
            .iter()
            .flat_map(|v| v.to_str().unwrap().split(','))
            .any(|field| field.trim().eq_ignore_ascii_case("origin")),
        cookies: headers
            .get_all("set-cookie")
            .iter()
            .map(|v| v.to_str().unwrap().to_owned())
            .collect(),
        body: String::new(),
    };
    let body = res.into_body().collect().await.unwrap().to_bytes();
    Answer {
        body: String::from_utf8(body.to_vec()).unwrap(),
        ..answer
    }
}

#[tokio::test]
async fn two_worktrees_use_one_api_at_once_and_each_gets_its_own_answers() {
    let proxy = proxy(api().await).await;
    let mut asked = Vec::new();
    for round in 0..10 {
        for host in WORKTREES {
            let origin = format!("https://{host}");
            asked.push(tokio::spawn(async move {
                let cross_origin = to(host, Method::POST, &format!("/api/cart/{round}"))
                    .header(ORIGIN, &origin)
                    .header(REFERER, format!("{origin}/cart?round={round}"))
                    .body(Empty::new())
                    .unwrap();
                (host, round, read(send(proxy, cross_origin).await).await)
            }));
        }
    }
    for asked in asked {
        let (host, round, answer) = asked.await.unwrap();
        assert_eq!(answer.status, StatusCode::OK, "{host} {round}: {}", answer.body);
        assert_eq!(
            answer.body,
            format!("origin={UNIFIED} referer={UNIFIED}/cart?round={round} path=/api/cart/{round}"),
            "the API saw the unified origin for {host}"
        );
        assert_eq!(
            answer.allow_origin.as_deref(),
            Some(format!("https://{host}").as_str()),
            "{host} is answered for its own origin, never the other worktree's"
        );
        assert!(
            answer.varies_by_origin,
            "the browser's cache keeps {host}'s answer to {host}"
        );
        assert_eq!(
            answer.cookies,
            [
                "sid=1; Path=/; HttpOnly; SameSite=None; Secure",
                "theme=dark; Path=/"
            ],
            "{host} can keep the API's cookies"
        );
    }
}

#[tokio::test]
async fn a_same_origin_get_is_given_the_unified_origin() {
    let proxy = proxy(api().await).await;
    for host in WORKTREES {
        let get = to(host, Method::GET, "/api/me")
            .header(REFERER, format!("https://{host}/account"))
            .header("sec-fetch-site", "same-origin")
            .body(Empty::new())
            .unwrap();
        let answer = read(send(proxy, get).await).await;
        assert_eq!(answer.status, StatusCode::OK, "{host}: {}", answer.body);
        assert_eq!(
            answer.body,
            format!("origin={UNIFIED} referer={UNIFIED}/account path=/api/me")
        );
        assert_eq!(
            answer.cookies[0],
            "sid=1; Path=/; HttpOnly; SameSite=None; Secure"
        );
    }
}

#[tokio::test]
async fn a_preflight_is_converted_the_same_way() {
    let proxy = proxy(api().await).await;
    for host in WORKTREES {
        let preflight = to(host, Method::OPTIONS, "/api/cart")
            .header(ORIGIN, format!("https://{host}"))
            .header("access-control-request-method", "POST")
            .body(Empty::new())
            .unwrap();
        let answer = read(send(proxy, preflight).await).await;
        assert_eq!(answer.status, StatusCode::NO_CONTENT, "{host}: {}", answer.body);
        assert_eq!(
            answer.allow_origin.as_deref(),
            Some(format!("https://{host}").as_str())
        );
        assert!(answer.varies_by_origin, "{host}");
    }
}

#[tokio::test]
async fn the_app_s_own_paths_and_other_sites_are_left_as_they_are() {
    let proxy = proxy(api().await).await;
    let page = to(WORKTREES[0], Method::POST, "/checkout")
        .header(ORIGIN, "https://main.shop.localhost")
        .body(Empty::new())
        .unwrap();
    assert_eq!(
        read(send(proxy, page).await).await.body,
        "origin=https://main.shop.localhost referer= path=/checkout",
        "a path that does not lead to the API keeps the browser's origin"
    );

    let elsewhere = to(WORKTREES[0], Method::POST, "/api/cart")
        .header(ORIGIN, "https://evil.example.com")
        .header("sec-fetch-site", "cross-site")
        .body(Empty::new())
        .unwrap();
    let answer = read(send(proxy, elsewhere).await).await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN, "another site gets no help");
    assert_eq!(answer.allow_origin, None);

    let unreferred = to(WORKTREES[0], Method::GET, "/api/me")
        .header("sec-fetch-site", "cross-site")
        .body(Empty::new())
        .unwrap();
    assert_eq!(
        read(send(proxy, unreferred).await).await.status,
        StatusCode::FORBIDDEN,
        "nor does a request from another site that names no page"
    );
}

#[tokio::test]
async fn a_page_of_another_project_is_not_given_the_unified_origin() {
    let proxy = proxy(api().await).await;
    let other = to(WORKTREES[0], Method::POST, "/api/cart")
        .header(ORIGIN, format!("https://{OTHER_PROJECT}"))
        .header(REFERER, format!("https://{OTHER_PROJECT}/"))
        .body(Empty::new())
        .unwrap();
    let answer = read(send(proxy, other).await).await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN, "{}", answer.body);
    assert_eq!(answer.allow_origin, None);

    let own = to(WORKTREES[0], Method::POST, "/api/cart")
        .header(ORIGIN, format!("https://{}", WORKTREES[1]))
        .body(Empty::new())
        .unwrap();
    let answer = read(send(proxy, own).await).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(
        answer.allow_origin.as_deref(),
        Some(format!("https://{}", WORKTREES[1]).as_str())
    );
}
