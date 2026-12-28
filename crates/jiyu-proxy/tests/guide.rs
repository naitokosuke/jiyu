mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{HOST_NAME, body_text, dev_server, dev_server_counting};
use http_body_util::{BodyExt, Empty, Full};
use hyper::body::{Bytes, Incoming};
use hyper::header::{CONTENT_TYPE, HOST};
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use jiyu_core::server::{Scheme, Upstream};
use jiyu_proxy::routes::shared;
use jiyu_proxy::{Proxy, Route, Routes, SharedRoutes, Timeouts};
use tokio::net::{TcpListener, TcpStream};

const OTHER: &str = "api.main.shop.localhost";

fn running(addr: SocketAddr, pid: u32) -> Route {
    Route::Running {
        upstream: Upstream {
            addr,
            scheme: Scheme::Http,
        },
        pid,
    }
}

fn dead_port() -> (tokio::net::TcpSocket, SocketAddr) {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let addr = socket.local_addr().unwrap();
    (socket, addr)
}

async fn proxy_with(routes: Routes, grace: Duration) -> (SocketAddr, SharedRoutes) {
    let hub = shared(routes);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let timeouts = Timeouts {
        connect: Duration::from_millis(200),
        restart_grace: grace,
    };
    tokio::spawn(jiyu_proxy::serve(
        listener,
        Arc::new(Proxy::with_timeouts(hub.clone(), timeouts)),
    ));
    (addr, hub)
}

async fn send(proxy: SocketAddr, req: Request<Empty<Bytes>>) -> Response<Incoming> {
    let stream = TcpStream::connect(proxy).await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .unwrap();
    tokio::spawn(conn);
    sender.send_request(req).await.unwrap()
}

fn navigate(host: &str, path: &str) -> Request<Empty<Bytes>> {
    Request::get(path)
        .header(HOST, host)
        .header("sec-fetch-mode", "navigate")
        .body(Empty::new())
        .unwrap()
}

fn fetch(host: &str, path: &str) -> Request<Empty<Bytes>> {
    Request::get(path)
        .header(HOST, host)
        .header("sec-fetch-mode", "cors")
        .body(Empty::new())
        .unwrap()
}

#[tokio::test]
async fn a_stopped_name_shows_the_guide_page_with_running_urls() {
    let dev = dev_server("127.0.0.1:0").await;
    let routes: Routes = [
        (HOST_NAME.to_owned(), Route::Stopped),
        (OTHER.to_owned(), running(dev, 7)),
    ]
    .into_iter()
    .collect();
    let (proxy, _) = proxy_with(routes, Duration::from_millis(200)).await;

    let res = send(proxy, navigate(HOST_NAME, "/")).await;
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(res.headers()[CONTENT_TYPE], "text/html; charset=utf-8");
    let html = body_text(res).await;
    assert!(html.contains("The dev server is not running"));
    assert!(html.contains(HOST_NAME));
    assert!(html.contains(&format!("https://{OTHER}")));
    assert!(html.contains("/__jiyu/events"));

    let res = send(proxy, fetch(HOST_NAME, "/api")).await;
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(
        res.headers()[CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/plain")
    );
}

#[tokio::test]
async fn an_unassigned_name_shows_the_guide_page() {
    let (proxy, _) = proxy_with(Routes::default(), Duration::from_millis(200)).await;
    let res = send(proxy, navigate("nothing.localhost", "/")).await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    assert!(body_text(res).await.contains("No dev server has this name"));

    let res = send(proxy, fetch("nothing.localhost", "/")).await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_request_during_a_restart_waits_for_the_new_server() {
    let (_held, dead) = dead_port();
    let routes: Routes = [(HOST_NAME.to_owned(), running(dead, 1))].into_iter().collect();
    let (proxy, hub) = proxy_with(routes, Duration::from_secs(3)).await;

    let request = tokio::spawn(async move { send(proxy, navigate(HOST_NAME, "/echo")).await });
    tokio::time::sleep(Duration::from_millis(400)).await;
    let dev = dev_server("127.0.0.1:0").await;
    hub.publish([(HOST_NAME.to_owned(), running(dev, 2))].into_iter().collect());

    let res = request.await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert!(body_text(res).await.starts_with(&format!("host={HOST_NAME} ")));
}

async fn order(proxy: SocketAddr) -> Response<Incoming> {
    let stream = TcpStream::connect(proxy).await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .unwrap();
    tokio::spawn(conn);
    let req = Request::post("/echo")
        .header(HOST, HOST_NAME)
        .header("sec-fetch-mode", "cors")
        .body(Full::new(Bytes::from_static(b"order=1")))
        .unwrap();
    sender.send_request(req).await.unwrap()
}

#[tokio::test]
async fn a_request_with_a_body_waits_while_the_server_is_known_to_be_down_and_is_sent_once() {
    let (_held, dead) = dead_port();
    let routes: Routes = [(HOST_NAME.to_owned(), running(dead, 1))].into_iter().collect();
    let (proxy, hub) = proxy_with(routes, Duration::from_secs(3)).await;
    let (dev, accepted) = dev_server_counting("127.0.0.1:0").await;
    assert_eq!(order(proxy).await.status(), StatusCode::BAD_GATEWAY);

    let request = tokio::spawn(order(proxy));
    tokio::time::sleep(Duration::from_millis(400)).await;
    hub.publish([(HOST_NAME.to_owned(), running(dev, 2))].into_iter().collect());

    assert_eq!(request.await.unwrap().status(), StatusCode::OK);
    assert_eq!(accepted.load(std::sync::atomic::Ordering::Relaxed), 1);
}

#[tokio::test]
async fn a_request_with_a_body_is_not_sent_again_to_a_restarted_server() {
    let (_held, dead) = dead_port();
    let routes: Routes = [(HOST_NAME.to_owned(), running(dead, 1))].into_iter().collect();
    let (proxy, hub) = proxy_with(routes, Duration::from_secs(3)).await;
    let (dev, accepted) = dev_server_counting("127.0.0.1:0").await;

    let request = tokio::spawn(order(proxy));
    tokio::time::sleep(Duration::from_millis(400)).await;
    hub.publish([(HOST_NAME.to_owned(), running(dev, 2))].into_iter().collect());

    let res = request.await.unwrap();
    assert_eq!(res.status(), StatusCode::BAD_GATEWAY);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        accepted.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "the body was consumed by the first attempt, so nothing may reach the restarted server"
    );
}

#[tokio::test]
async fn a_dev_server_that_stays_down_gets_the_guide_page_after_the_grace() {
    let (_held, dead) = dead_port();
    let routes: Routes = [(HOST_NAME.to_owned(), running(dead, 1))].into_iter().collect();
    let (proxy, _) = proxy_with(routes, Duration::from_millis(300)).await;

    let started = Instant::now();
    let res = send(proxy, navigate(HOST_NAME, "/")).await;
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(body_text(res).await.contains("The dev server is not answering"));
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn the_guide_page_is_told_when_the_server_is_ready() {
    let (proxy, hub) = proxy_with(kept_with(HOST_NAME, Route::Stopped), Duration::from_millis(200)).await;

    let res = send(proxy, fetch(HOST_NAME, "/__jiyu/events")).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()[CONTENT_TYPE], "text/event-stream");

    let started = Instant::now();
    let dev = dev_server("127.0.0.1:0").await;
    hub.publish(kept_with(HOST_NAME, running(dev, 3)));

    let mut body = res.into_body();
    let frame = body.frame().await.unwrap().unwrap().into_data().unwrap();
    assert_eq!(frame, "event: ready\ndata: \n\n");
    assert!(
        started.elapsed() < GUIDE_BUDGET,
        "the guide page was told {:?} after the route was published, of the {GUIDE_BUDGET:?} it \
         has inside the 3 seconds a restart is allowed",
        started.elapsed()
    );
}

const GUIDE_BUDGET: Duration = Duration::from_millis(500);

const KEPT: usize = 500;

const RUNNING: usize = 50;

fn kept_with(host: &str, route: Route) -> Routes {
    let elsewhere: SocketAddr = "127.0.0.1:9".parse().unwrap();
    (0..KEPT - RUNNING)
        .map(|i| (format!("stopped-{i}.shop.localhost"), Route::Stopped))
        .chain((0..RUNNING - 1).map(|i| (format!("running-{i}.shop.localhost"), running(elsewhere, 9))))
        .chain(std::iter::once((host.to_owned(), route)))
        .collect()
}

#[tokio::test]
async fn only_a_get_of_the_events_path_opens_the_stream() {
    let routes: Routes = [(HOST_NAME.to_owned(), Route::Stopped)].into_iter().collect();
    let (proxy, _) = proxy_with(routes, Duration::from_millis(200)).await;

    let res = send(proxy, fetch(HOST_NAME, "/__jiyu/events")).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()[CONTENT_TYPE], "text/event-stream");

    let other = send(proxy, fetch(HOST_NAME, "/__jiyu/something-else")).await;
    assert_eq!(other.status(), StatusCode::NOT_FOUND);

    let posted = Request::post("/__jiyu/events")
        .header(HOST, HOST_NAME)
        .header("sec-fetch-mode", "cors")
        .body(Empty::new())
        .unwrap();
    assert_eq!(send(proxy, posted).await.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn other_sites_cannot_read_the_reserved_paths() {
    let routes: Routes = [(HOST_NAME.to_owned(), Route::Stopped)].into_iter().collect();
    let (proxy, _) = proxy_with(routes, Duration::from_millis(200)).await;
    let req = Request::get("/__jiyu/events")
        .header(HOST, HOST_NAME)
        .header("sec-fetch-site", "cross-site")
        .body(Empty::new())
        .unwrap();
    assert_eq!(send(proxy, req).await.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_host_outside_the_tld_is_told_nothing_of_the_running_names() {
    let dev = dev_server("127.0.0.1:0").await;
    let routes: Routes = [(OTHER.to_owned(), running(dev, 7))].into_iter().collect();
    let (proxy, _) = proxy_with(routes, Duration::from_millis(200)).await;

    for host in ["attacker.example", "attacker.example:8480", "localhost.example"] {
        let res = send(proxy, navigate(host, "/")).await;
        assert_eq!(res.status(), StatusCode::MISDIRECTED_REQUEST, "{host}");
        assert!(
            res.headers()[CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with("text/plain"),
            "{host}"
        );
        let body = body_text(res).await;
        assert!(!body.contains("shop"), "{host}: {body}");
    }

    let res = send(proxy, navigate("nothing.localhost", "/")).await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    assert!(body_text(res).await.contains(&format!("https://{OTHER}")));
}

async fn answering_garbage() -> SocketAddr {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                let mut request = [0; 4096];
                let _ = stream.read(&mut request).await;
                let _ = stream.write_all(b"this is not http\r\n\r\n").await;
            });
        }
    });
    addr
}

async fn next_frame(res: Response<Incoming>, within: Duration) -> Option<Bytes> {
    let mut body = res.into_body();
    tokio::time::timeout(within, body.frame())
        .await
        .ok()
        .map(|frame| frame.unwrap().unwrap().into_data().unwrap())
}

#[tokio::test]
async fn a_dev_server_that_answers_garbage_gets_a_page_that_waits_for_a_change() {
    let garbage = answering_garbage().await;
    let routes: Routes = [(HOST_NAME.to_owned(), running(garbage, 1))]
        .into_iter()
        .collect();
    let (proxy, hub) = proxy_with(routes.clone(), Duration::from_millis(300)).await;

    let res = send(proxy, navigate(HOST_NAME, "/")).await;
    assert_eq!(res.status(), StatusCode::BAD_GATEWAY);
    let page = body_text(res).await;
    assert!(page.contains("could not be read"), "{page}");
    assert!(page.contains("/__jiyu/events?after=0\""), "{page}");

    let res = send(proxy, fetch(HOST_NAME, "/")).await;
    assert_eq!(res.status(), StatusCode::BAD_GATEWAY);
    assert!(body_text(res).await.contains("could not read"));

    let events = send(proxy, fetch(HOST_NAME, "/__jiyu/events?after=0")).await;
    assert_eq!(
        next_frame(events, Duration::from_secs(1)).await,
        None,
        "nothing changed"
    );

    let events = send(proxy, fetch(HOST_NAME, "/__jiyu/events?after=0")).await;
    hub.publish(routes);
    assert_eq!(
        next_frame(events, Duration::from_secs(1)).await.as_deref(),
        Some(&b"event: ready\ndata: \n\n"[..])
    );
}

#[tokio::test]
async fn a_dev_server_that_refuses_gets_a_page_that_reloads_once_it_listens() {
    let (held, dead) = dead_port();
    let routes: Routes = [(HOST_NAME.to_owned(), running(dead, 1))].into_iter().collect();
    let (proxy, _hub) = proxy_with(routes, Duration::from_millis(300)).await;

    let res = send(proxy, navigate(HOST_NAME, "/")).await;
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    let page = body_text(res).await;
    assert!(page.contains("/__jiyu/events?after=0&probe=1\""), "{page}");

    let events = send(proxy, fetch(HOST_NAME, "/__jiyu/events?after=0&probe=1")).await;
    assert_eq!(
        next_frame(events, Duration::from_secs(1)).await,
        None,
        "still refused"
    );

    let events = send(proxy, fetch(HOST_NAME, "/__jiyu/events?after=0&probe=1")).await;
    let _listening = held.listen(16).unwrap();
    assert_eq!(
        next_frame(events, Duration::from_secs(2)).await.as_deref(),
        Some(&b"event: ready\ndata: \n\n"[..])
    );
}
