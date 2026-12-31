use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;

use http_body_util::{BodyExt, Empty, Full};
use hyper::body::{Bytes, Incoming};
use hyper::header::{CONTENT_TYPE, HOST, LOCATION};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use jiyu_core::server::{Scheme, Upstream};
use jiyu_core::unified::{Route as Way, UnifiedOrigin};
use jiyu_proxy::routes::shared;
use jiyu_proxy::{Proxy, Route, Routes};
use tokio::net::{TcpListener, TcpStream};

const WORKTREES: [&str; 2] = ["main.shop.localhost", "fix-cart.shop.localhost"];

type TestBody = http_body_util::combinators::BoxBody<Bytes, Infallible>;

async fn app(unified: String) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let unified = unified.clone();
            tokio::spawn(async move {
                let service = service_fn(move |req: Request<Incoming>| {
                    let unified = unified.clone();
                    async move { Ok::<_, Infallible>(answer(&req, &unified)) }
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    addr
}

fn answer(req: &Request<Incoming>, unified: &str) -> Response<TestBody> {
    let mut res = Response::new(Full::new(Bytes::from_static(b"<!doctype html>")).boxed());
    if req.uri().path() == "/login" {
        let state = req.uri().query().unwrap().trim_start_matches("s=");
        let redirect = format!("{unified}/callback")
            .replace(':', "%3A")
            .replace('/', "%2F");
        *res.status_mut() = StatusCode::FOUND;
        res.headers_mut().insert(
            LOCATION,
            format!(
                "https://auth.example.com/authorize?client_id=shop&redirect_uri={redirect}&state={state}"
            )
            .parse()
            .unwrap(),
        );
    }
    res
}

struct Setup {
    proxy: SocketAddr,
    reserved: SocketAddr,
}

async fn setup() -> Setup {
    let reserved_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let reserved = reserved_listener.local_addr().unwrap();
    let unified = format!("http://localhost:{}", reserved.port());
    let upstream = Upstream {
        addr: app(unified.clone()).await,
        scheme: Scheme::Http,
    };
    let routes: Routes = WORKTREES
        .iter()
        .map(|host| ((*host).to_owned(), Route::Running { upstream, pid: 1 }))
        .collect();
    let proxy = Arc::new(Proxy::new(shared(routes)));
    let declared = UnifiedOrigin {
        origin: Some(unified),
        route: Way::Path,
        paths: Vec::new(),
        callbacks: vec!["/callback".to_owned()],
    };
    proxy.set_unified(
        WORKTREES
            .iter()
            .map(|host| ((*host).to_owned(), declared.clone()))
            .collect::<HashMap<_, _>>(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(jiyu_proxy::serve(listener, proxy.clone()));
    tokio::spawn(jiyu_proxy::serve_reserved(
        reserved_listener,
        proxy,
        reserved.port(),
        "shop".to_owned(),
    ));
    Setup {
        proxy: addr,
        reserved,
    }
}

async fn send(to: SocketAddr, host: &str, path: &str) -> Response<Incoming> {
    let stream = TcpStream::connect(to).await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .unwrap();
    tokio::spawn(conn);
    let req = Request::get(path)
        .header(HOST, host)
        .header("sec-fetch-mode", "navigate")
        .header("accept", "text/html")
        .body(Empty::<Bytes>::new())
        .unwrap();
    sender.send_request(req).await.unwrap()
}

fn at(setup: &Setup, host: &str) -> String {
    format!("{host}:{}", setup.proxy.port())
}

fn home(setup: &Setup, host: &str) -> String {
    format!("http://{}", at(setup, host))
}

async fn visit(setup: &Setup, host: &str, path: &str) -> Response<Incoming> {
    send(setup.proxy, &at(setup, host), path).await
}

async fn back(setup: &Setup, path: &str) -> Response<Incoming> {
    let host = format!("localhost:{}", setup.reserved.port());
    send(setup.reserved, &host, path).await
}

fn location(res: &Response<Incoming>) -> Option<&str> {
    res.headers().get(LOCATION).map(|v| v.to_str().unwrap())
}

#[tokio::test]
async fn two_worktrees_logging_in_close_together_are_each_answered_at_home() {
    let setup = setup().await;
    let started = WORKTREES.map(|host| {
        let proxy = setup.proxy;
        let path = format!("/login?s={host}-state");
        let host = at(&setup, host);
        tokio::spawn(async move { send(proxy, &host, &path).await })
    });
    for started in started {
        let res = started.await.unwrap();
        assert_eq!(res.status(), StatusCode::FOUND, "the login went to the provider");
    }

    for host in WORKTREES.iter().rev() {
        let res = back(&setup, &format!("/callback?code=for-{host}&state={host}-state")).await;
        assert_eq!(res.status(), StatusCode::FOUND, "{host}");
        assert_eq!(
            location(&res),
            Some(
                format!(
                    "{}/callback?code=for-{host}&state={host}-state",
                    home(&setup, host)
                )
                .as_str()
            ),
            "the answer reaches the worktree that started the login, path and query kept"
        );
    }
}

#[tokio::test]
async fn an_answer_no_login_was_seen_for_lets_the_user_pick_between_worktrees_in_use() {
    let setup = setup().await;
    for host in WORKTREES {
        assert_eq!(visit(&setup, host, "/").await.status(), StatusCode::OK);
    }

    let res = back(&setup, "/callback?code=1&state=from-a-script").await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = String::from_utf8(res.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    for host in WORKTREES {
        assert!(
            body.contains(&format!(
                "href=\"{}/callback?code=1&amp;state=from-a-script\"",
                home(&setup, host)
            )),
            "{host} is a choice, with what the provider sent: {body}"
        );
    }
}

#[tokio::test]
async fn an_answer_no_login_was_seen_for_goes_to_the_one_worktree_in_use() {
    let setup = setup().await;
    visit(&setup, WORKTREES[1], "/account").await;

    let res = back(&setup, "/callback?code=1").await;
    assert_eq!(res.status(), StatusCode::FOUND);
    assert_eq!(
        location(&res),
        Some(format!("{}/callback?code=1", home(&setup, WORKTREES[1])).as_str())
    );

    let res = back(&setup, "/").await;
    assert_eq!(
        res.status(),
        StatusCode::OK,
        "anything else is the page naming the worktrees"
    );
    assert_eq!(location(&res), None);
}

async fn post_back(setup: &Setup, path: &str, content_type: &str, form: &'static str) -> Response<Incoming> {
    let stream = TcpStream::connect(setup.reserved).await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .unwrap();
    tokio::spawn(conn);
    let req = Request::post(path)
        .header(HOST, format!("localhost:{}", setup.reserved.port()))
        .header(CONTENT_TYPE, content_type)
        .body(Full::new(Bytes::from_static(form.as_bytes())))
        .unwrap();
    sender.send_request(req).await.unwrap()
}

#[tokio::test]
async fn an_answer_posted_back_as_a_form_reaches_the_worktree_its_state_names_with_its_body_kept() {
    let setup = setup().await;
    for host in WORKTREES {
        let res = visit(&setup, host, &format!("/login?s={host}-state")).await;
        assert_eq!(res.status(), StatusCode::FOUND);
    }

    for host in WORKTREES.iter().rev() {
        let res = post_back(
            &setup,
            "/callback",
            "application/x-www-form-urlencoded; charset=utf-8",
            if *host == WORKTREES[0] {
                "code=1&state=main.shop.localhost-state&id_token=t"
            } else {
                "code=2&state=fix-cart.shop.localhost-state&id_token=t"
            },
        )
        .await;
        assert_eq!(
            res.status(),
            StatusCode::TEMPORARY_REDIRECT,
            "a 307 has the browser post the same form again: {host}"
        );
        assert_eq!(
            location(&res),
            Some(format!("{}/callback", home(&setup, host)).as_str())
        );
    }
}

#[tokio::test]
async fn an_answer_as_long_as_a_real_id_token_reaches_the_worktree_its_state_names() {
    let setup = setup().await;
    for host in WORKTREES {
        visit(&setup, host, &format!("/login?s={host}-state")).await;
    }

    let host = WORKTREES[0];
    let res = post_back(
        &setup,
        "/callback",
        "application/x-www-form-urlencoded",
        format!("id_token={}&state={host}-state", "t".repeat(4096)).leak(),
    )
    .await;
    assert_eq!(res.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(
        location(&res),
        Some(format!("{}/callback", home(&setup, host)).as_str())
    );
}

#[tokio::test]
async fn a_posted_answer_no_login_was_seen_for_offers_each_worktree_a_form_carrying_the_same_fields() {
    let setup = setup().await;
    for host in WORKTREES {
        assert_eq!(visit(&setup, host, "/").await.status(), StatusCode::OK);
    }

    let res = post_back(
        &setup,
        "/callback",
        "application/x-www-form-urlencoded",
        "code=a%2Fb&state=from-a-script&user=%7B%22n%22%3A%22%3Cx%3E%22%7D",
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = String::from_utf8(res.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
    for host in WORKTREES {
        assert!(
            body.contains(&format!(
                "<form method=\"post\" action=\"{}/callback\">",
                home(&setup, host)
            )),
            "{host} is a choice that posts: {body}"
        );
    }
    assert!(
        body.contains("<input type=\"hidden\" name=\"code\" value=\"a/b\">"),
        "{body}"
    );
    assert!(
        body.contains("<input type=\"hidden\" name=\"state\" value=\"from-a-script\">"),
        "{body}"
    );
    assert!(
        body.contains(
            "<input type=\"hidden\" name=\"user\" value=\"{&quot;n&quot;:&quot;&lt;x&gt;&quot;}\">"
        ),
        "values are escaped: {body}"
    );
    assert!(!body.contains("<a href"), "{body}");
}

#[tokio::test]
async fn a_post_that_is_not_a_form_still_keeps_its_method_and_body() {
    let setup = setup().await;
    visit(&setup, WORKTREES[1], "/account").await;

    let res = post_back(
        &setup,
        "/callback?code=1",
        "application/json",
        "{\"state\":\"x\"}",
    )
    .await;
    assert_eq!(res.status(), StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(
        location(&res),
        Some(format!("{}/callback?code=1", home(&setup, WORKTREES[1])).as_str())
    );
}

#[tokio::test]
async fn a_host_naming_a_port_the_request_did_not_arrive_on_is_not_where_an_answer_goes() {
    let setup = setup().await;
    visit(&setup, WORKTREES[1], "/account").await;
    for elsewhere in ["fix-cart.shop.localhost:9", "fix-cart.shop.localhost"] {
        send(setup.proxy, elsewhere, "/account").await;
    }
    send(setup.proxy, "main.shop.localhost:9", "/account").await;

    let res = back(&setup, "/callback?code=1").await;
    assert_eq!(res.status(), StatusCode::FOUND);
    assert_eq!(
        location(&res),
        Some(format!("{}/callback?code=1", home(&setup, WORKTREES[1])).as_str())
    );
}

#[tokio::test]
async fn a_page_opened_by_a_host_with_capitals_and_a_trailing_dot_is_answered_at_its_canonical_name() {
    let setup = setup().await;
    visit(&setup, "Fix-Cart.Shop.Localhost.", "/account").await;

    let res = back(&setup, "/callback?code=1").await;
    assert_eq!(res.status(), StatusCode::FOUND);
    assert_eq!(
        location(&res),
        Some(format!("{}/callback?code=1", home(&setup, WORKTREES[1])).as_str())
    );
}
