//! The proxy over plain HTTP against real fake dev servers.

mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use common::{HOST_NAME, body_text, dev_server, dev_server_https, dev_server_on, streaming_dev_server};
use http_body_util::{BodyExt, Empty};
use hyper::body::{Bytes, Frame, Incoming};
use hyper::header::{CONNECTION, HOST, ORIGIN, UPGRADE};
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use jiyu_core::server::{Scheme, Upstream};
use jiyu_proxy::routes::shared;
use jiyu_proxy::{Proxy, Route, Routes, Timeouts};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

async fn proxy_to(upstream: Option<Upstream>) -> SocketAddr {
    proxy_and_handle(upstream).await.0
}

async fn proxy_and_handle(upstream: Option<Upstream>) -> (SocketAddr, Arc<Proxy>) {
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
    let proxy = Arc::new(Proxy::with_timeouts(shared(routes), timeouts));
    tokio::spawn(jiyu_proxy::serve(listener, Arc::clone(&proxy)));
    (addr, proxy)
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

const OTHER_PROJECT: &str = "main.blog.localhost";

async fn proxy_pinning_the_origin(upstream: Upstream) -> SocketAddr {
    pinning(upstream, "http://localhost:1111", false).await
}

async fn pinning(upstream: Upstream, origin: &str, log: bool) -> SocketAddr {
    let routes: Routes = [HOST_NAME, OTHER_PROJECT]
        .into_iter()
        .map(|host| (host.to_owned(), Route::Running { upstream, pid: 1 }))
        .collect();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let proxy = Proxy::new(shared(routes));
    proxy.set_rewrites(jiyu_core::rewrite::Rewrites::new(
        [(
            "shop".to_owned(),
            jiyu_core::rewrite::Rewrite {
                origin: Some(origin.to_owned()),
                referer: Some(format!("{origin}/")),
                ..Default::default()
            },
        )]
        .into_iter()
        .collect(),
    ));
    proxy.set_log_rewrites(log);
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

#[tokio::test]
async fn a_page_of_another_project_gets_no_help_reaching_the_dev_api() {
    let proxy = proxy_pinning_the_origin(http(dev_server("127.0.0.1:0").await).unwrap()).await;
    let request = get("/api")
        .header("origin", format!("https://{OTHER_PROJECT}"))
        .header("referer", format!("https://{OTHER_PROJECT}/"))
        .body(Empty::new())
        .unwrap();
    let res = send(proxy, request).await;

    assert!(res.headers().get("access-control-allow-origin").is_none());
    assert_eq!(
        body_text(res).await,
        format!("origin=https://{OTHER_PROJECT} referer=https://{OTHER_PROJECT}/")
    );
}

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

#[tokio::test]
async fn a_request_with_neither_header_passes_through_untouched() {
    let proxy = proxy_pinning_the_origin(http(dev_server("127.0.0.1:0").await).unwrap()).await;
    let res = send(proxy, get("/api").body(Empty::new()).unwrap()).await;
    assert!(res.headers().get("access-control-allow-origin").is_none());
    assert_eq!(body_text(res).await, "origin= referer=");
}

#[tokio::test]
async fn the_log_says_what_the_browser_sent_and_what_the_upstream_was_given() {
    captured::start();
    let proxy = pinning(
        http(dev_server("127.0.0.1:0").await).unwrap(),
        "http://localhost:3333",
        true,
    )
    .await;
    let request = get("/api")
        .header("origin", "https://main.shop.localhost")
        .header("referer", "https://main.shop.localhost/cart")
        .body(Empty::new())
        .unwrap();
    send(proxy, request).await;

    let line = captured::line_about("http://localhost:3333");
    assert!(line.contains(&format!("host={HOST_NAME}")), "{line}");
    assert!(
        line.contains("origin=https://main.shop.localhost -> http://localhost:3333"),
        "the origin before and after: {line}"
    );
    assert!(
        line.contains("referer=https://main.shop.localhost/cart -> http://localhost:3333/"),
        "the referer before and after: {line}"
    );
}

#[tokio::test]
async fn the_log_tells_a_changed_referer_from_an_origin_that_was_never_sent() {
    captured::start();
    let proxy = pinning(
        http(dev_server("127.0.0.1:0").await).unwrap(),
        "http://localhost:4444",
        true,
    )
    .await;
    let request = get("/api")
        .header("referer", "https://main.shop.localhost/cart")
        .body(Empty::new())
        .unwrap();
    send(proxy, request).await;

    let line = captured::line_about("http://localhost:4444");
    assert!(
        line.contains("referer=https://main.shop.localhost/cart -> http://localhost:4444/"),
        "{line}"
    );
    assert!(
        line.contains("origin=(not sent)"),
        "the browser sent no origin, and none was invented: {line}"
    );
}

#[tokio::test]
async fn a_rewrite_says_once_that_it_is_in_effect_without_being_asked() {
    captured::start();
    let proxy = pinning(
        http(dev_server("127.0.0.1:0").await).unwrap(),
        "http://localhost:5555",
        false,
    )
    .await;
    // A page's worth of requests, differing as a page's do: one carries
    // the origin, the rest are the sub-resources of two pages, each with
    // its own `Referer`.
    let request = || {
        get("/api")
            .header("origin", "https://main.shop.localhost")
            .body(Empty::new())
            .unwrap()
    };
    let from_page = |path: &str| {
        get("/api")
            .header("referer", format!("https://main.shop.localhost/{path}"))
            .body(Empty::new())
            .unwrap()
    };
    send(proxy, request()).await;
    send(proxy, request()).await;
    for path in ["cart", "checkout", "product/1"] {
        send(proxy, from_page(path)).await;
    }

    let lines = captured::lines_about("http://localhost:5555");
    assert_eq!(
        lines.len(),
        2,
        "one line for the origin and one for the referer, whatever the traffic: {lines:?}"
    );
    assert!(
        lines[0].contains("origin=https://main.shop.localhost -> http://localhost:5555"),
        "{lines:?}"
    );
    assert!(
        lines[1].contains("-> http://localhost:5555/"),
        "the pages differ, and the change they get does not: {lines:?}"
    );
}

#[tokio::test]
async fn the_setting_turns_it_into_a_line_for_every_request() {
    captured::start();
    let proxy = pinning(
        http(dev_server("127.0.0.1:0").await).unwrap(),
        "http://localhost:6666",
        true,
    )
    .await;
    for _ in 0..3 {
        let request = get("/api")
            .header("origin", "https://main.shop.localhost")
            .body(Empty::new())
            .unwrap();
        send(proxy, request).await;
    }

    assert_eq!(captured::lines_about("http://localhost:6666").len(), 3);
}

#[tokio::test]
async fn a_carried_request_is_one_line_saying_what_answered_it() {
    captured::start();
    let addr = dev_server("127.0.0.1:0").await;
    let (proxy, handle) = proxy_and_handle(http(addr)).await;
    handle.set_log_requests(true);

    send(
        proxy,
        get("/assets/with-the-setting.css").body(Empty::new()).unwrap(),
    )
    .await;

    let line = captured::line_about("/assets/with-the-setting.css");
    assert!(line.contains("GET /assets/with-the-setting.css -> 200"), "{line}");
    assert!(
        line.contains(&format!("from port {}", addr.port())),
        "which dev server answered, for a name that has two worktrees behind it: {line}"
    );
    assert!(line.contains(&format!("host={HOST_NAME}")), "{line}");
    assert!(line.contains("ms="), "how long the browser waited: {line}");
}

#[tokio::test]
async fn a_request_that_worked_says_nothing_until_the_setting_asks_for_it() {
    captured::start();
    let proxy = proxy_to(http(dev_server("127.0.0.1:0").await)).await;

    send(proxy, get("/assets/silent.css").body(Empty::new()).unwrap()).await;

    assert_eq!(
        captured::lines_about("/assets/silent.css"),
        Vec::<String>::new(),
        "a request that worked, on a machine nobody has configured"
    );
}

#[tokio::test]
async fn a_request_that_did_not_work_is_written_without_being_asked_for() {
    captured::start();
    let proxy = proxy_to(http(dev_server("127.0.0.1:0").await)).await;
    send(proxy, get("/missing/page.css").body(Empty::new()).unwrap()).await;

    let line = captured::line_about("/missing/page.css");
    assert!(line.contains("GET /missing/page.css -> 404 from port"), "{line}");

    // And one that reached no dev server at all says so: the answer is
    // jiyu's, and no port gave it.
    let nowhere = proxy_to(None).await;
    send(nowhere, get("/nobody/home.css").body(Empty::new()).unwrap()).await;

    let line = captured::line_about("/nobody/home.css");
    assert!(line.contains("GET /nobody/home.css -> 404 from jiyu"), "{line}");
}

#[tokio::test]
async fn no_header_body_or_query_reaches_the_request_log() {
    captured::start();
    let (proxy, handle) = proxy_and_handle(http(dev_server("127.0.0.1:0").await)).await;
    handle.set_log_requests(true);

    let request = get("/auth/callback?code=s3cret-code&state=s3cret-state")
        .header("cookie", "session=s3cret-session")
        .header("authorization", "Bearer s3cret-token")
        .body(Empty::new())
        .unwrap();
    send(proxy, request).await;

    let line = captured::line_about("/auth/callback");
    assert!(
        line.contains("GET /auth/callback?… -> 200"),
        "the query is not written: {line}"
    );
    for secret in ["s3cret-code", "s3cret-state", "s3cret-session", "s3cret-token"] {
        assert!(!line.contains(secret), "{secret} reached the log: {line}");
    }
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
async fn a_dev_server_that_reopens_where_it_was_is_reached_again() {
    // A port nothing listens on yet, so the first request is refused.
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let addr = socket.local_addr().unwrap();
    let proxy = proxy_to(http(addr)).await;

    let refused = send(proxy, get("/echo").body(Empty::new()).unwrap()).await;
    assert_eq!(refused.status(), StatusCode::BAD_GATEWAY);

    // The same address, listening again — as the same process would.
    let (served, _) = dev_server_on(socket.listen(1024).unwrap());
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
    let (upstream, chunks) = streaming_dev_server().await;
    let proxy = proxy_to(http(upstream)).await;
    chunks
        .send(Ok(Frame::data(Bytes::from_static(b"data: first\n\n"))))
        .await
        .unwrap();
    let res = send(proxy, get("/stream").body(Empty::new()).unwrap()).await;
    let mut body = res.into_body();
    let first = body.frame().await.unwrap().unwrap().into_data().unwrap();
    assert_eq!(first, "data: first\n\n");
    chunks
        .send(Ok(Frame::data(Bytes::from_static(b"data: second\n\n"))))
        .await
        .unwrap();
    drop(chunks);
    let second = body.frame().await.unwrap().unwrap().into_data().unwrap();
    assert_eq!(second, "data: second\n\n");
    assert!(body.frame().await.is_none());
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
async fn a_switching_protocols_answer_reaches_the_browser_without_hop_by_hop_headers() {
    let proxy = proxy_to(http(dev_server("127.0.0.1:0").await)).await;
    let req = get("/upgrade")
        .header(CONNECTION, "upgrade")
        .header(UPGRADE, "websocket")
        .body(Empty::new())
        .unwrap();
    let res = send(proxy, req).await;
    assert_eq!(res.status(), StatusCode::SWITCHING_PROTOCOLS);
    assert_eq!(res.headers()[CONNECTION], "upgrade");
    assert_eq!(res.headers()[UPGRADE], "echo");
    assert_eq!(
        res.headers()["sec-websocket-accept"],
        "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
    );
    assert!(res.headers().get("x-dev-hop").is_none());
    assert!(res.headers().get("keep-alive").is_none());

    let mut io = TokioIo::new(hyper::upgrade::on(res).await.unwrap());
    io.write_all(b"hot update").await.unwrap();
    let mut buf = [0u8; 10];
    io.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"hot update");
}

#[tokio::test]
async fn an_h2c_upgrade_is_not_passed_to_the_dev_server() {
    let proxy = proxy_to(http(dev_server("127.0.0.1:0").await)).await;
    let req = get("/seen")
        .header(CONNECTION, "Upgrade, HTTP2-Settings")
        .header(UPGRADE, "h2c")
        .header("http2-settings", "AAMAAABkAARAAAAAAAIAAAAA")
        .body(Empty::new())
        .unwrap();
    let res = send(proxy, req).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()["x-seen"], "upgrade= connection= http2-settings=");
}

#[tokio::test]
async fn a_websocket_upgrade_still_reaches_the_dev_server() {
    let proxy = proxy_to(http(dev_server("127.0.0.1:0").await)).await;
    let req = get("/seen")
        .header(CONNECTION, "Upgrade")
        .header(UPGRADE, "websocket")
        .header("http2-settings", "AAMAAABkAARAAAAAAAIAAAAA")
        .body(Empty::new())
        .unwrap();
    let res = send(proxy, req).await;
    assert_eq!(res.status(), StatusCode::SWITCHING_PROTOCOLS);
    assert_eq!(
        res.headers()["x-seen"],
        "upgrade=websocket connection=upgrade http2-settings="
    );

    let mut io = TokioIo::new(hyper::upgrade::on(res).await.unwrap());
    io.write_all(b"hot update").await.unwrap();
    let mut buf = [0u8; 10];
    io.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"hot update");
}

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

mod captured {
    use std::fmt::Write as _;
    use std::sync::{Mutex, Once};

    use tracing::field::{Field, Visit};

    static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
    static INSTALLED: Once = Once::new();

    pub(crate) fn start() {
        INSTALLED.call_once(|| {
            tracing::subscriber::set_global_default(Collector).expect("no other global subscriber");
        });
    }

    pub(crate) fn line_about(what: &str) -> String {
        let mut lines = lines_about(what);
        assert_eq!(lines.len(), 1, "one line about {what}, got {lines:?}");
        lines.remove(0)
    }

    pub(crate) fn lines_about(what: &str) -> Vec<String> {
        LINES
            .lock()
            .unwrap()
            .iter()
            .filter(|line| line.contains(what))
            .cloned()
            .collect()
    }

    struct Collector;

    impl tracing::Subscriber for Collector {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }

        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            let mut line = String::new();
            event.record(&mut Fields(&mut line));
            LINES.lock().unwrap().push(line);
        }

        fn enter(&self, _: &tracing::span::Id) {}

        fn exit(&self, _: &tracing::span::Id) {}
    }

    struct Fields<'a>(&'a mut String);

    impl Visit for Fields<'_> {
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            let _ = write!(self.0, "{field}={value:?} ");
        }

        fn record_str(&mut self, field: &Field, value: &str) {
            let _ = write!(self.0, "{field}={value} ");
        }
    }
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

#[tokio::test]
async fn a_page_that_says_nothing_of_caching_is_asked_for_again() {
    let proxy = proxy_to(http(dev_server("127.0.0.1:0").await)).await;
    let cache_control = |res: &Response<Incoming>| {
        res.headers()
            .get("cache-control")
            .map(|v| v.to_str().unwrap().to_owned())
    };
    let navigate = |path: &str| {
        get(path)
            .header("sec-fetch-mode", "navigate")
            .body(Empty::new())
            .unwrap()
    };

    // Kept by heuristic, the page would be shown again after the dev
    // server stopped, in place of the waiting page.
    let page = send(proxy, navigate("/static")).await;
    assert_eq!(cache_control(&page).as_deref(), Some("no-cache"));
    // And a 304 stays possible.
    assert!(page.headers().contains_key("last-modified"));

    // What a dev server says of caching is its own.
    let page = send(proxy, navigate("/static-cached")).await;
    assert_eq!(cache_control(&page).as_deref(), Some("max-age=60"));

    // And a script or an image is left as it was answered.
    let script = send(
        proxy,
        get("/static")
            .header("sec-fetch-mode", "no-cors")
            .body(Empty::new())
            .unwrap(),
    )
    .await;
    assert_eq!(cache_control(&script), None);
}

#[tokio::test]
async fn a_rejection_is_recognized_in_a_page_longer_than_the_cap() {
    let proxy = proxy_to(http(dev_server("127.0.0.1:0").await)).await;
    let page = send(
        proxy,
        get("/django-blocked")
            .header("sec-fetch-mode", "navigate")
            .body(Empty::new())
            .unwrap(),
    )
    .await;
    // The guide page answers with its own status, as it does for Vite.
    assert_eq!(page.status(), StatusCode::FORBIDDEN);
    let html = body_text(page).await;
    assert!(html.contains("Django turned this name away"), "{html}");
    assert!(html.contains("settings.py"));
    assert!(html.contains("ALLOWED_HOSTS = [..., "));
}

#[tokio::test]
async fn a_rejection_is_held_for_the_name_until_the_dev_server_takes_it() {
    let (addr, proxy) = proxy_and_handle(http(dev_server("127.0.0.1:0").await)).await;
    assert!(
        proxy.rejections().get(HOST_NAME).is_none(),
        "nothing is held before anything is asked"
    );

    let page = send(
        addr,
        get("/vite-blocked")
            .header("sec-fetch-mode", "navigate")
            .body(Empty::new())
            .unwrap(),
    )
    .await;
    assert_eq!(page.status(), StatusCode::FORBIDDEN);
    let turned = proxy
        .rejections()
        .get(HOST_NAME)
        .expect("the rejection outlives the request that met it");
    assert_eq!(turned.rejection.framework, "Vite");
    assert!(
        turned
            .rejection
            .diff
            .contains("allowedHosts: [..., '.localhost']")
    );
    assert_eq!(turned.pid, 1, "the process that turned the name away");

    // The user adds the line, the dev server restarts, and the next
    // request goes through. Nothing is restarted to clear this.
    let ok = send(addr, get("/echo").body(Empty::new()).unwrap()).await;
    assert_eq!(ok.status(), StatusCode::OK);
    assert!(
        proxy.rejections().get(HOST_NAME).is_none(),
        "a name that gets through is no longer turned away"
    );
}

#[tokio::test]
async fn a_rejection_answered_to_a_fetch_or_curl_is_held_and_passed_through() {
    let (addr, proxy) = proxy_and_handle(http(dev_server("127.0.0.1:0").await)).await;
    let fetch = |path: &str, name: &'static str, value: &'static str| {
        send(addr, get(path).header(name, value).body(Empty::new()).unwrap())
    };
    for (name, value) in [("sec-fetch-mode", "cors"), ("accept", "*/*")] {
        let answered = fetch("/vite-blocked", name, value).await;
        assert_eq!(answered.status(), StatusCode::FORBIDDEN);
        assert!(body_text(answered).await.starts_with("Blocked request."));
        let turned = proxy.rejections().get(HOST_NAME).expect("the rejection is held");
        assert_eq!((turned.rejection.framework, turned.pid), ("Vite", 1));

        assert_eq!(fetch("/echo", name, value).await.status(), StatusCode::OK);
        assert!(proxy.rejections().get(HOST_NAME).is_none());
    }

    let long = body_text(fetch("/django-blocked", "accept", "*/*").await).await;
    assert!(!long.contains("turned this name away"));
    let turned = proxy.rejections().get(HOST_NAME).expect("the rejection is held");
    assert_eq!(turned.rejection.framework, "Django");
}

fn handshake(path: &str, origin: &str) -> hyper::http::request::Builder {
    get(path)
        .header(CONNECTION, "upgrade")
        .header(UPGRADE, "websocket")
        .header(ORIGIN, origin)
}

#[tokio::test]
async fn a_refused_websocket_is_held_until_one_succeeds_on_the_same_name() {
    let (addr, proxy) = proxy_and_handle(http(dev_server("127.0.0.1:0").await)).await;
    assert!(
        proxy.refusals().get(HOST_NAME).is_none(),
        "nothing is held before anything is asked"
    );

    let origin = format!("https://{HOST_NAME}");
    let refused = send(addr, handshake("/cable", &origin).body(Empty::new()).unwrap()).await;
    assert_eq!(refused.status(), StatusCode::NOT_FOUND);
    let held = proxy
        .refusals()
        .get(HOST_NAME)
        .expect("the refusal outlives the handshake that met it");
    assert_eq!(held.status, 404);
    assert_eq!(held.pid, 1, "the process that refused");

    // Pages work; every channel is dead. That is the whole of this bug, so
    // an answer to an ordinary request must not be read as the end of it.
    let ok = send(addr, get("/echo").body(Empty::new()).unwrap()).await;
    assert_eq!(ok.status(), StatusCode::OK);
    assert!(
        proxy.refusals().get(HOST_NAME).is_some(),
        "a page getting through says nothing about the WebSocket"
    );

    // The user adds the origin, and the next handshake switches protocols.
    let accepted = send(
        addr,
        handshake("/cable", "http://localhost:1111")
            .body(Empty::new())
            .unwrap(),
    )
    .await;
    assert_eq!(accepted.status(), StatusCode::SWITCHING_PROTOCOLS);
    assert!(
        proxy.refusals().get(HOST_NAME).is_none(),
        "a handshake that succeeds ends it, with nothing restarted"
    );
}

#[tokio::test]
async fn only_a_refusal_of_a_page_jiyu_serves_is_held() {
    let (addr, proxy) = proxy_and_handle(http(dev_server("127.0.0.1:0").await)).await;

    // An origin jiyu does not serve: the page belongs to someone else.
    let elsewhere = send(
        addr,
        handshake("/cable", "https://example.com")
            .body(Empty::new())
            .unwrap(),
    )
    .await;
    assert_eq!(elsewhere.status(), StatusCode::NOT_FOUND);
    assert!(proxy.refusals().get(HOST_NAME).is_none());

    // A client that sent no origin at all, which no origin check reads.
    let bare = send(
        addr,
        get("/cable")
            .header(CONNECTION, "upgrade")
            .header(UPGRADE, "websocket")
            .body(Empty::new())
            .unwrap(),
    )
    .await;
    assert_eq!(bare.status(), StatusCode::NOT_FOUND);
    assert!(proxy.refusals().get(HOST_NAME).is_none());

    // The same status, on a request that asked for no upgrade.
    let page = send(addr, get("/cable").body(Empty::new()).unwrap()).await;
    assert_eq!(page.status(), StatusCode::NOT_FOUND);
    assert!(proxy.refusals().get(HOST_NAME).is_none());
}
