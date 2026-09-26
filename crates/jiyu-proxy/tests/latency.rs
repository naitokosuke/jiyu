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

/// The requirement: on loopback, the proxy adds no more than this to a
/// round trip, in 99 of every 100 (requirements: 応答性).
///
/// It is the requirement and not what this Mac gave on the day: a
/// measurement whose bound is yesterday's result reports the machine's mood
/// rather than a regression.
const BUDGET: Duration = Duration::from_millis(5);

/// How far the straight-through 99th percentile may sit above its own
/// median before the run is taken as having happened on a machine that was
/// busy with something else.
///
/// The baseline is the same request to the same dev server with nothing of
/// jiyu's in the way, so its own spread is the machine talking and not the
/// proxy: whatever stalls it stalls the proxied samples taken between them
/// just the same. Half a millisecond, a tenth of the budget, is a line
/// that neither side of it comes near: on this Mac with nothing else
/// running, the baseline's p99 sits 24 to 293 microseconds above its
/// median, and beside another build it sits 0.6 to 11.6 milliseconds above
/// it.
const QUIET: Duration = Duration::from_micros(500);

/// Round trips measured on a connection that stays open, which is what a
/// browser holds while a page loads.
const SAMPLES: usize = 1000;

/// Round trips measured on a connection opened for the request. Fewer,
/// because each pays for a handshake as well.
const CONNECTIONS: usize = 300;

/// Requests made before the measurement starts, to keep the first-time
/// costs out of it: the pool to the upstream is empty until the first
/// request, the leaf certificate is minted on the first handshake, and both
/// ends fault in their pages as they go.
const WARMUP: usize = 100;

/// The same, for the paths that pay a handshake per sample.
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

/// What a connection costs, as against a request on one already open: the
/// browser's first request to a name, and every request after it that finds
/// no connection to reuse.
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

/// What the origin rewrite costs, which is what #85 and #101 left open: the
/// rewrite fires for far more requests than it used to, and each request it
/// changes may have what the browser sent copied for the log.
///
/// The daemon's subscriber is not here, so `tracing` never formats the
/// line; what this measures is that copy and the rewriting itself, which
/// happen whether anything is listening or not.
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

/// What the request log costs, which is the other half of what #156 left
/// open. Every request pays for it whether or not a line is written: the
/// ones that did not work are written whatever the settings say, so the
/// clock has to start and the request has to be remembered before the
/// answer is known.
///
/// The daemon's subscriber is not here, so `tracing` never formats the
/// line; what this measures is what every request pays. What a line costs
/// once it is written is a size and not a delay, and
/// `crates/jiyu/tests/log_volume.rs` measures it there.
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

/// A streamed answer has to reach the browser as the dev server writes it,
/// so what counts is when the first chunk arrives and not when the body
/// ends. `streamed_responses_are_not_held_back` shows that as a behaviour;
/// this says what the waiting costs.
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

/// The verdict: the median every time, and the 99th percentile the
/// requirement is written in whenever this run was in a position to say
/// anything about it.
///
/// These run wherever `cargo xtask measure` runs: on a developer's Mac with
/// builds in other windows, and on GitHub's shared Linux runner, where two
/// cores are handed out between whoever else is on the machine. The work
/// the proxy adds is real work, so when the machine is oversubscribed it
/// queues behind everything else: the same measurement that gives an added
/// p99 of 0.2 ms on a quiet Mac gives 6 ms beside a `cargo build`, and
/// nothing about jiyu changed between the two. A test that fails then says
/// only that the machine was busy, and a measurement people learn to re-run
/// is a measurement nobody reads — which is how #94 happened.
///
/// So the median is judged every time: a stall cannot move it without half
/// the samples being stalled. On this Mac it runs from 0.04 ms to 0.4 ms
/// depending on the path, so a change that costs an order of magnitude
/// fails here whatever else the machine is doing.
///
/// The p99 is judged on the runs where the machine was quiet, and the run
/// itself says which those are: the straight-through baseline is the same
/// request with nothing of jiyu's in the way, and when its own p99 sits
/// close to its own median, nothing was stalling while the proxied samples
/// were taken between them. That is the state in which the requirement's
/// 99 in 100 can be held against the proxy rather than against the machine,
/// and it is the ordinary state of a developer's Mac — so this is not a
/// verdict that only ever runs by hand (#113). On the runs where the
/// baseline is spread out, the numbers are printed and the p99 is left
/// alone, which is all a busy machine has earned the right to say.
///
/// The threshold is the requirement itself either way, never what the
/// machine gave today.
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

/// The verdict for the paths whose cost is a TLS handshake, which is judged
/// only in an optimized build.
///
/// A handshake is arithmetic, and arithmetic is what a debug build is worst
/// at. On this Mac the handshake alone is 0.7 ms built with optimizations
/// and 2 ms in the debug build the measurements stage runs; beside another
/// build it has been seen at 5.2 ms, which is the whole budget before jiyu
/// has forwarded anything. Judging that would be judging the build profile
/// and the machine's load, not the proxy, and it is the optimized build
/// that a user runs and the requirement is about.
///
/// The numbers are printed in either build, and the release run is written
/// down in `docs/tech-notes/performance-2026-09.md`; taking it again is
/// `cargo test --release -p jiyu-proxy --test latency -- --ignored
/// --nocapture` on a machine with nothing else on it.
///
/// What would make this path cost more — a leaf minted per handshake
/// instead of per name, a session that stops resuming, a connection that
/// shakes hands twice — is checked as a count in `tests/reuse.rs`, which
/// the ordinary test run runs in either build.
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

/// The measurements take the machine one at a time. The harness would
/// otherwise run all five at once, and each would be measuring the load of
/// the other four: run that way, every p99 here roughly doubles.
async fn turn() -> tokio::sync::MutexGuard<'static, ()> {
    static ONE_AT_A_TIME: std::sync::LazyLock<tokio::sync::Mutex<()>> =
        std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));
    ONE_AT_A_TIME.lock().await
}

/// Prints both shapes and what the proxy added to each round trip.
///
/// The addition is each proxied round trip less the median straight-through
/// one: the median is what this request costs the machine with nothing in
/// the way, and a stall while the baseline was being taken must not buy the
/// proxy room. Stalls on the proxied side count in full.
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
    Measured { straight, added }
}

/// One path measured: what the proxy added, and the baseline it was taken
/// against, which is the only witness the run has to how busy the machine
/// was while it ran.
struct Measured {
    straight: Shape,
    added: Shape,
}

/// The shape of a set of timings: what a round trip usually costs, what the
/// slowest in a hundred costs, and the slowest of all.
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

/// The sample at `percent` of a sorted list, rounding up, so that the p99 of
/// a hundred samples is the slowest of them and not the second slowest.
fn at(sorted: &[Duration], percent: usize) -> Duration {
    let index = (sorted.len() * percent).div_ceil(100).saturating_sub(1);
    sorted[index]
}

/// The proxy, serving plain HTTP for `HOST_NAME` in front of `dev`.
async fn http_proxy_to(dev: SocketAddr) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(jiyu_proxy::serve(
        listener,
        Arc::new(Proxy::new(shared(routes_to(dev)))),
    ));
    addr
}

/// The same proxy, writing a line for every request it carries, as
/// `requests = true` under `[logs]` asks it to.
async fn logging_proxy_to(dev: SocketAddr) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let proxy = Proxy::new(shared(routes_to(dev)));
    proxy.set_log_requests(true);
    tokio::spawn(jiyu_proxy::serve(listener, Arc::new(proxy)));
    addr
}

/// The same proxy, presenting `http://localhost:1111` to the upstream for
/// this project and writing a line for every request it changes, as the
/// settings of a project that needs both ask it to.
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

/// The routes table at the size 規模 names: 500 names kept, 50 of them
/// running, and the one this file measures among them.
///
/// The budget is a per-request one, so the size has to be here rather than
/// in a test of its own: what the proxy does on every request is look the
/// Host up, and a lookup that had become linear in the names kept would
/// cost nothing at one name and everything at five hundred. Filling the
/// table is free — it is built once, before the measurement — so this
/// costs the run nothing and makes what it judges the number 規模 asks
/// for rather than the number at size one.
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

/// URLs kept, running and stopped (requirements: 規模).
const KEPT: usize = 500;

/// Dev servers running at once (requirements: 規模).
const RUNNING: usize = 50;

/// The proxy's HTTPS listener, with jiyu's own authority behind it, and
/// clients that trust that authority and nothing else.
struct Https {
    addr: SocketAddr,
    /// Keeps what it needs to resume a session, as a browser does.
    resuming: Arc<rustls::ClientConfig>,
    /// Never resumes, so every handshake it makes is a full one.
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
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots.clone())
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    config
}

impl Https {
    /// Opens TLS to the proxy the way a browser would.
    async fn connect(&self, client: &Arc<rustls::ClientConfig>) -> std::io::Result<TlsStream<TcpStream>> {
        let stream = TcpStream::connect(self.addr).await?;
        stream.set_nodelay(true)?;
        TlsConnector::from(client.clone())
            .connect(ServerName::try_from(HOST_NAME.to_owned()).unwrap(), stream)
            .await
    }
}

/// A connection to `addr` that stays open, with Nagle off on this side too,
/// so that what is measured is the proxy and not the client's own delay.
async fn keepalive(what: &'static str, addr: SocketAddr) -> Held {
    let stream = TcpStream::connect(addr).await.unwrap();
    stream.set_nodelay(true).unwrap();
    Held::open(what, stream).await
}

/// A connection held open across round trips, keeping the reason it ended
/// if it ends.
///
/// A connection that closes in the middle of a measurement has to say so
/// plainly: every timing after it would be measuring a reconnection instead
/// of a round trip, and `send_request` reports only that the connection is
/// gone, never why.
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

    /// One round trip: the request out, the whole answer back.
    ///
    /// hyper's client takes a request only once the task driving the
    /// connection has said it wants one, and after a response that signal
    /// comes from a task like any other. On a machine with no core to
    /// spare it can lag behind the client's next request, and then
    /// `send_request` refuses it as "not ready" — which is what happened
    /// on GitHub's two-core runner, and here under ten spinning
    /// processes. Waiting for it is this client's own scheduling and not
    /// the proxy's doing, so the clock starts after the wait.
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

    /// Waits until the connection will take a request, and says what became
    /// of it if it will not: `send_request` reports only that it is gone,
    /// never why.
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

/// What a page jiyu serves sends when it calls its own dev API: the request
/// a rewrite is held against. The straight baseline sends the same headers,
/// so the two differ only in what is in the way.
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

/// A connection opened for one round trip, straight to the dev server.
async fn fresh_straight(dev: SocketAddr) -> Duration {
    let started = Instant::now();
    let mut held = keepalive("straight", dev).await;
    held.ready().await;
    let res = held.sender.send_request(echo()).await.unwrap();
    drain(res).await;
    started.elapsed()
}

/// The same through the proxy over HTTPS: connect, handshake, request. The
/// handshake is timed on its own as well, because a browser pays it once
/// for the connection rather than once for each request on it.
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

/// How long the first chunk of a streamed answer takes to arrive. The dev
/// server writes it at once and then waits, so anything the proxy held back
/// shows up here rather than in the total.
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
