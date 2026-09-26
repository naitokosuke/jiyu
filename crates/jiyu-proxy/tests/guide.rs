//! The guide page, its reload signal, and waiting for a dev server to restart.

mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{HOST_NAME, body_text, dev_server};
use http_body_util::{BodyExt, Empty};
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

/// A port nobody listens on, held so no other test can take it.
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

    // Scripts and fetches get a short status, not HTML.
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
    // Detection reports the restarted server, with a new process, a little later.
    tokio::time::sleep(Duration::from_millis(400)).await;
    let dev = dev_server("127.0.0.1:0").await;
    hub.publish([(HOST_NAME.to_owned(), running(dev, 2))].into_iter().collect());

    let res = request.await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert!(body_text(res).await.starts_with(&format!("host={HOST_NAME} ")));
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

/// The proxy's half of the 3 seconds a restarted dev server has to put the
/// original screen back (requirements: 応答性, 規模).
///
/// The requirement's clock starts when the dev server can answer again and
/// this one starts later, when detection has published the route. What
/// fills the gap is a scan and the settling of what it found, measured
/// where a daemon can run (`urls_arrive_within_the_requirement_at_size`,
/// `crates/jiyu/tests/detection.rs`); nothing in this crate can start one,
/// so the 3 seconds are checked as two halves that add up to it, and this
/// is the half that has to fit in what the other leaves — 500 ms, which
/// the arrival measurement asserts it leaves.
///
/// Both snapshots hold the 500 names 規模 names, because what wakes the
/// waiting browser is a snapshot being published and a snapshot is built
/// whole: the sorted list of running names it carries for the guide page
/// is the part that grows with them (#168).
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

/// What the proxy's half of a restart is allowed, which is what is left of
/// the requirement's 3 seconds after the arrival measurement's 95th
/// percentile (`crates/jiyu/tests/detection.rs`).
const GUIDE_BUDGET: Duration = Duration::from_millis(500);

/// URLs kept, running and stopped (requirements: 規模).
const KEPT: usize = 500;

/// Dev servers running at once (requirements: 規模).
const RUNNING: usize = 50;

/// A routes table of the size 規模 names, with `host` in it as `route`.
fn kept_with(host: &str, route: Route) -> Routes {
    // Nothing in this test reaches the other names, so where they point is
    // only what makes them running names rather than stopped ones.
    let elsewhere: SocketAddr = "127.0.0.1:9".parse().unwrap();
    (0..KEPT - RUNNING)
        .map(|i| (format!("stopped-{i}.shop.localhost"), Route::Stopped))
        .chain((0..RUNNING - 1).map(|i| (format!("running-{i}.shop.localhost"), running(elsewhere, 9))))
        .chain(std::iter::once((host.to_owned(), route)))
        .collect()
}

/// Only `GET /__jiyu/events` is the reload signal. Anything else under
/// the reserved prefix is a path jiyu does not serve, and answering one
/// with an endless stream would hold open a connection that asked for a
/// page.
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
