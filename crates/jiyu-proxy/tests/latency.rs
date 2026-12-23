//! What the proxy adds to one round trip on loopback (requirements: 応答性).
//!
//! The number is jiyu's own overhead, so every measurement here is a
//! difference: the same request to the same dev server, once straight and
//! once through the proxy, taken in turn so that both meet the machine in
//! the same state. Only the difference is judged; the straight-through
//! timing is the machine's, not jiyu's.
//!
//! This lives beside the proxy's other tests rather than in
//! `crates/jiyu/tests/scale.rs` with the detection measurements, because it
//! needs what those tests already have: the fake dev server in
//! `tests/common`, the certificate authority the HTTPS listener resolves
//! leaves from, and a client that trusts it. `cargo xtask measure`
//! runs the `#[ignore]`d tests of the whole workspace in a release build,
//! so it runs these from here just the same.
//!
//! What these paths must not stop doing — one leaf certificate per name, a
//! resumed session on the second connection, one connection to the dev
//! server for every request — is asserted exactly in `tests/reuse.rs`.
//! Those are counts rather than timings, so they hold on a busy machine and
//! in either build, and they run with the ordinary tests. This file is for
//! the part of the requirement that only a clock can answer.
//!
//! Ignored by default so the ordinary test run stays quick. By hand:
//! `cargo test -p jiyu-proxy --test latency -- --ignored --nocapture`.
#![allow(clippy::print_stdout, reason = "the timings are the point")]

mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use common::{HOST_NAME, dev_server, dev_server_counting};
use http_body_util::{BodyExt, Empty};
use hyper::body::{Bytes, Incoming};
use hyper::client::conn::http1::SendRequest;
use hyper::header::HOST;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use jiyu_core::server::{Scheme, Upstream};
use jiyu_pki::{Authority, Resolver, ca};
use jiyu_proxy::routes::shared;
use jiyu_proxy::{Proxy, Route, Routes};
use rustls::RootCertStore;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

const BUDGET: Duration = Duration::from_millis(5);

const QUIET: Duration = Duration::from_micros(500);

const SAMPLES: usize = 1000;

const CONNECTIONS: usize = 300;

const WARMUP: usize = 100;

const CONNECT_WARMUP: usize = 30;

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement; `cargo xtask measure` runs it"]
async fn plain_http_through_the_proxy_stays_within_the_budget() {
    let _turn = turn().await;
    let (dev, accepted) = dev_server_counting("127.0.0.1:0").await;
    let proxy = http_proxy_to(dev).await;
    let mut straight = keepalive("straight", dev).await;
    let mut proxied = keepalive("proxied", proxy).await;

    for _ in 0..WARMUP {
        straight.round_trip(echo()).await;
        proxied.round_trip(echo()).await;
    }
    let opened_before = accepted.load(Ordering::Relaxed);
    let (mut straights, mut proxies) = (Vec::new(), Vec::new());
    for _ in 0..SAMPLES {
        straights.push(straight.round_trip(echo()).await);
        proxies.push(proxied.round_trip(echo()).await);
    }

    // A proxy that opened a connection to the dev server for every request
    // would pay for a handshake it could have kept, and most of what it
    // added would be that rather than the forwarding. So the count is part
    // of the measurement, and what it should say is none at all: the pool
    // holds the connection the warm-up opened.
    println!(
        "upstream connections opened during {SAMPLES} requests: {}",
        accepted.load(Ordering::Relaxed) - opened_before
    );
    judge(&compare(
        "plain HTTP, connection held open",
        &mut straights,
        &mut proxies,
    ));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement; `cargo xtask measure` runs it"]
async fn https_on_a_held_connection_stays_within_the_budget() {
    let _turn = turn().await;
    let dev = dev_server("127.0.0.1:0").await;
    let setup = https_proxy_to(dev).await;
    let mut straight = keepalive("straight", dev).await;
    let mut proxied = Held::open(
        "proxied",
        setup.connect(&setup.resuming).await.expect("a handshake"),
    )
    .await;

    for _ in 0..WARMUP {
        straight.round_trip(echo()).await;
        proxied.round_trip(echo()).await;
    }
    let (mut straights, mut proxies) = (Vec::new(), Vec::new());
    for _ in 0..SAMPLES {
        straights.push(straight.round_trip(echo()).await);
        proxies.push(proxied.round_trip(echo()).await);
    }
    judge(&compare(
        "HTTPS, connection held open",
        &mut straights,
        &mut proxies,
    ));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement; `cargo xtask measure` runs it"]
async fn a_new_https_connection_stays_within_the_budget() {
    let _turn = turn().await;
    let dev = dev_server("127.0.0.1:0").await;
    let setup = https_proxy_to(dev).await;

    // Both arrivals are measured, because they are different numbers and a
    // browser meets both: one that has been to this name before resumes the
    // session jiyu gave it, and one arriving cold pays for a full handshake.
    for (label, client) in [("resumed", &setup.resuming), ("cold", &setup.cold)] {
        for _ in 0..CONNECT_WARMUP {
            fresh_straight(dev).await;
            fresh_proxied(&setup, client).await;
        }
        let (mut straights, mut proxies, mut handshakes) = (Vec::new(), Vec::new(), Vec::new());
        let mut resumptions = 0;
        for _ in 0..CONNECTIONS {
            straights.push(fresh_straight(dev).await);
            let opened = fresh_proxied(&setup, client).await;
            proxies.push(opened.round_trip);
            handshakes.push(opened.handshake);
            if opened.kind == Some(rustls::HandshakeKind::Resumed) {
                resumptions += 1;
            }
        }
        println!(
            "the TLS handshake alone, {label}: {} ({resumptions} of {CONNECTIONS} resumed)",
            Shape::of(&mut handshakes)
        );
        judge_what_a_handshake_costs(&compare(
            &format!("HTTPS, a new connection each time, {label}"),
            &mut straights,
            &mut proxies,
        ));
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement; `cargo xtask measure` runs it"]
async fn rewriting_the_origin_and_logging_it_stays_within_the_budget() {
    let _turn = turn().await;
    let dev = dev_server("127.0.0.1:0").await;
    let proxy = rewriting_proxy_to(dev).await;
    let mut straight = keepalive("straight", dev).await;
    let mut proxied = keepalive("proxied", proxy).await;

    for _ in 0..WARMUP {
        straight.round_trip(from_a_page()).await;
        proxied.round_trip(from_a_page()).await;
    }
    let (mut straights, mut proxies) = (Vec::new(), Vec::new());
    for _ in 0..SAMPLES {
        straights.push(straight.round_trip(from_a_page()).await);
        proxies.push(proxied.round_trip(from_a_page()).await);
    }
    judge(&compare(
        "plain HTTP, the origin rewritten and logged",
        &mut straights,
        &mut proxies,
    ));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement; `cargo xtask measure` runs it"]
async fn carrying_a_request_and_logging_it_stays_within_the_budget() {
    let _turn = turn().await;
    let dev = dev_server("127.0.0.1:0").await;
    let proxy = logging_proxy_to(dev).await;
    let mut straight = keepalive("straight", dev).await;
    let mut proxied = keepalive("proxied", proxy).await;

    for _ in 0..WARMUP {
        straight.round_trip(echo()).await;
        proxied.round_trip(echo()).await;
    }
    let (mut straights, mut proxies) = (Vec::new(), Vec::new());
    for _ in 0..SAMPLES {
        straights.push(straight.round_trip(echo()).await);
        proxies.push(proxied.round_trip(echo()).await);
    }
    judge(&compare(
        "plain HTTP, every request logged",
        &mut straights,
        &mut proxies,
    ));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement; `cargo xtask measure` runs it"]
async fn a_streamed_response_is_not_held_back_by_more_than_the_budget() {
    let _turn = turn().await;
    let dev = dev_server("127.0.0.1:0").await;
    let proxy = http_proxy_to(dev).await;

    for _ in 0..CONNECT_WARMUP {
        first_chunk(dev).await;
        first_chunk(proxy).await;
    }
    let (mut straights, mut proxies) = (Vec::new(), Vec::new());
    for _ in 0..CONNECTIONS {
        straights.push(first_chunk(dev).await);
        proxies.push(first_chunk(proxy).await);
    }
    judge(&compare(
        "a streamed answer, to the first chunk",
        &mut straights,
        &mut proxies,
    ));
}

fn judge(measured: &Measured) {
    let added = &measured.added;
    assert!(
        added.median <= BUDGET,
        "the proxy added {:?} to the middle round trip, over the {BUDGET:?} the requirement allows",
        added.median
    );

    let spread = measured.straight.p99.saturating_sub(measured.straight.median);
    if spread > QUIET {
        println!(
            "  the machine was busy: the same request with nothing in the way spread {spread:?} \
             between its median and its p99, so the p99 above is not judged"
        );
        return;
    }
    assert!(
        added.p99 <= BUDGET,
        "the proxy added {:?} to the slowest round trip in a hundred, over the {BUDGET:?} the \
         requirement allows, on a machine quiet enough for that to be the proxy's doing (the \
         same request straight through spread only {spread:?})",
        added.p99
    );
}

fn judge_what_a_handshake_costs(measured: &Measured) {
    if cfg!(debug_assertions) {
        println!(
            "  not judged in a debug build: the handshake alone costs several times what it costs \
             a user, so this says nothing about the requirement"
        );
        return;
    }
    judge(measured);
}

async fn turn() -> tokio::sync::MutexGuard<'static, ()> {
    static ONE_AT_A_TIME: std::sync::LazyLock<tokio::sync::Mutex<()>> =
        std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));
    ONE_AT_A_TIME.lock().await
}

fn compare(label: &str, straight: &mut [Duration], proxied: &mut [Duration]) -> Measured {
    let straight = Shape::of(straight);
    let mut added: Vec<Duration> = proxied
        .iter()
        .map(|round_trip| round_trip.saturating_sub(straight.median))
        .collect();
    let proxied = Shape::of(proxied);
    let added = Shape::of(&mut added);
    println!(
        "{label} ({} requests): straight {straight}; through the proxy {proxied}; added {added}",
        added.samples
    );
    println!(
        "measured: {label}, added median = {:.1} µs",
        added.median.as_secs_f64() * 1e6
    );
    println!(
        "measured: {label}, added p99 = {:.1} µs",
        added.p99.as_secs_f64() * 1e6
    );
    Measured { straight, added }
}

struct Measured {
    straight: Shape,
    added: Shape,
}

struct Shape {
    samples: usize,
    median: Duration,
    p99: Duration,
    worst: Duration,
}

impl Shape {
    fn of(samples: &mut [Duration]) -> Self {
        samples.sort_unstable();
        Self {
            samples: samples.len(),
            median: at(samples, 50),
            p99: at(samples, 99),
            worst: *samples.last().expect("at least one sample"),
        }
    }
}

impl std::fmt::Display for Shape {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "median {:?}, p99 {:?}, worst {:?}",
            self.median, self.p99, self.worst
        )
    }
}

fn at(sorted: &[Duration], percent: usize) -> Duration {
    let index = (sorted.len() * percent).div_ceil(100).saturating_sub(1);
    sorted[index]
}

async fn http_proxy_to(dev: SocketAddr) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(jiyu_proxy::serve(
        listener,
        Arc::new(Proxy::new(shared(routes_to(dev)))),
    ));
    addr
}

async fn logging_proxy_to(dev: SocketAddr) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let proxy = Proxy::new(shared(routes_to(dev)));
    proxy.set_log_requests(true);
    tokio::spawn(jiyu_proxy::serve(listener, Arc::new(proxy)));
    addr
}

async fn rewriting_proxy_to(dev: SocketAddr) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let proxy = Proxy::new(shared(routes_to(dev)));
    proxy.set_rewrites(jiyu_core::rewrite::Rewrites::new(
        [(
            "shop".to_owned(),
            jiyu_core::rewrite::Rewrite {
                origin: Some("http://localhost:1111".to_owned()),
                referer: Some("http://localhost:1111/".to_owned()),
                ..Default::default()
            },
        )]
        .into_iter()
        .collect(),
    ));
    proxy.set_log_rewrites(true);
    tokio::spawn(jiyu_proxy::serve(listener, Arc::new(proxy)));
    addr
}

fn routes_to(dev: SocketAddr) -> Routes {
    let upstream = Upstream {
        addr: dev,
        scheme: Scheme::Http,
    };
    // The name under measurement is the last of the running ones, so a
    // lookup that walked the table would have to walk the whole of it.
    (0..KEPT - RUNNING)
        .map(|i| (format!("stopped-{i}.shop.localhost"), Route::Stopped))
        .chain((0..RUNNING - 1).map(|i| {
            (
                format!("running-{i}.shop.localhost"),
                Route::Running { upstream, pid: 2 },
            )
        }))
        .chain(std::iter::once((
            HOST_NAME.to_owned(),
            Route::Running { upstream, pid: 1 },
        )))
        .collect()
}

const KEPT: usize = 500;

const RUNNING: usize = 50;

struct Https {
    addr: SocketAddr,
    resuming: Arc<rustls::ClientConfig>,
    cold: Arc<rustls::ClientConfig>,
    _dir: tempfile::TempDir,
}

async fn https_proxy_to(dev: SocketAddr) -> Https {
    let dir = tempfile::tempdir().unwrap();
    ca::generate(dir.path(), &["localhost"]).unwrap();
    let authority = Authority::load(dir.path()).unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(authority.root().clone()).unwrap();
    let resolver = Resolver::new(authority, "localhost", |host| host == HOST_NAME);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let config = jiyu_proxy::tls_config(Arc::new(resolver));
    tokio::spawn(jiyu_proxy::serve_tls(
        listener,
        Arc::new(Proxy::new(shared(routes_to(dev)))),
        config,
    ));

    let resuming = client_config(&roots);
    let mut cold = client_config(&roots);
    cold.resumption = rustls::client::Resumption::disabled();
    Https {
        addr,
        resuming: Arc::new(resuming),
        cold: Arc::new(cold),
        _dir: dir,
    }
}

fn client_config(roots: &RootCertStore) -> rustls::ClientConfig {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots.clone())
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    config
}

impl Https {
    async fn connect(&self, client: &Arc<rustls::ClientConfig>) -> std::io::Result<TlsStream<TcpStream>> {
        let stream = TcpStream::connect(self.addr).await?;
        stream.set_nodelay(true)?;
        TlsConnector::from(client.clone())
            .connect(ServerName::try_from(HOST_NAME.to_owned()).unwrap(), stream)
            .await
    }
}

async fn keepalive(what: &'static str, addr: SocketAddr) -> Held {
    let stream = TcpStream::connect(addr).await.unwrap();
    stream.set_nodelay(true).unwrap();
    Held::open(what, stream).await
}

struct Held {
    what: &'static str,
    sender: SendRequest<Empty<Bytes>>,
    ended: Arc<std::sync::Mutex<Option<String>>>,
}

impl Held {
    async fn open(what: &'static str, io: impl AsyncRead + AsyncWrite + Send + Unpin + 'static) -> Self {
        let (sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(io))
            .await
            .unwrap();
        let ended = Arc::new(std::sync::Mutex::new(None));
        let reason = ended.clone();
        tokio::spawn(async move {
            let how = match conn.await {
                Ok(()) => "the other end closed it".to_owned(),
                Err(err) => err.to_string(),
            };
            *reason.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(how);
        });
        Self { what, sender, ended }
    }

    async fn round_trip(&mut self, req: Request<Empty<Bytes>>) -> Duration {
        self.ready().await;
        let started = Instant::now();
        let res = match self.sender.send_request(req).await {
            Ok(res) => res,
            Err(err) => {
                let ended = self
                    .ended
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                panic!(
                    "the {} connection stopped taking requests ({err}); it ended because {}",
                    self.what,
                    ended.as_deref().unwrap_or("it is still open")
                )
            }
        };
        drain(res).await;
        started.elapsed()
    }

    async fn ready(&mut self) {
        if let Err(err) = self.sender.ready().await {
            let ended = self
                .ended
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            panic!(
                "the {} connection stopped taking requests ({err}); it ended because {}",
                self.what,
                ended.as_deref().unwrap_or("it is still open")
            );
        }
    }
}

fn echo() -> Request<Empty<Bytes>> {
    Request::get("/echo")
        .header(HOST, HOST_NAME)
        .body(Empty::new())
        .unwrap()
}

fn from_a_page() -> Request<Empty<Bytes>> {
    Request::get("/api")
        .header(HOST, HOST_NAME)
        .header("origin", format!("https://{HOST_NAME}"))
        .header("referer", format!("https://{HOST_NAME}/cart"))
        .body(Empty::new())
        .unwrap()
}

async fn drain(res: Response<Incoming>) {
    res.into_body().collect().await.unwrap();
}

async fn fresh_straight(dev: SocketAddr) -> Duration {
    let started = Instant::now();
    let mut held = keepalive("straight", dev).await;
    held.ready().await;
    let res = held.sender.send_request(echo()).await.unwrap();
    drain(res).await;
    started.elapsed()
}

struct Opened {
    round_trip: Duration,
    handshake: Duration,
    kind: Option<rustls::HandshakeKind>,
}

async fn fresh_proxied(setup: &Https, client: &Arc<rustls::ClientConfig>) -> Opened {
    let started = Instant::now();
    let tls = setup.connect(client).await.expect("a handshake");
    let handshake = started.elapsed();
    let kind = tls.get_ref().1.handshake_kind();
    let mut held = Held::open("proxied", tls).await;
    held.ready().await;
    let res = held.sender.send_request(echo()).await.unwrap();
    drain(res).await;
    Opened {
        round_trip: started.elapsed(),
        handshake,
        kind,
    }
}

async fn first_chunk(addr: SocketAddr) -> Duration {
    let mut held = keepalive("streaming", addr).await;
    held.ready().await;
    let started = Instant::now();
    let res = held.sender.send_request(stream()).await.unwrap();
    let first = res.into_body().frame().await.unwrap().unwrap();
    let elapsed = started.elapsed();
    assert_eq!(first.into_data().unwrap(), "data: first\n\n");
    elapsed
}

fn stream() -> Request<Empty<Bytes>> {
    Request::get("/stream")
        .header(HOST, HOST_NAME)
        .body(Empty::new())
        .unwrap()
}
