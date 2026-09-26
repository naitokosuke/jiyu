//! What the proxy's request log costs the file it lands in (requirements:
//! 観測性).
//!
//! The size the log is held to and the request log are one decision, which
//! is what #156 asks: a line for every request the proxy carries is worth
//! having only if the file can still answer for a problem that started
//! days ago. So this sends a page load's worth of requests through a real
//! proxy, renders what they write through the same subscriber `jiyu`
//! installs, and reports what a page load costs and how many of them the
//! default limit allows.
//!
//! Its own test binary because it installs a global subscriber. In
//! `scale.rs` that would have the daemon's events formatted while the idle
//! measurement is counting processor time, and in the proxy's `latency.rs`
//! it would make the rewrite measurement pay for writing a line it is
//! written not to pay for.
//!
//! What the log does by default, rather than what it costs when it is
//! asked for everything, is a behaviour, and the proxy's own tests hold it:
//! `a_request_that_worked_says_nothing_until_the_setting_asks_for_it`.
#![allow(clippy::print_stdout, reason = "the measurement is the point")]

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use http_body_util::{BodyExt, Empty};
use hyper::body::Bytes;
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use jiyu_core::server::{Scheme, Upstream};
use jiyu_proxy::{Proxy, Route, Routes};
use tokio::net::{TcpListener, TcpStream};

const HOST_NAME: &str = "main.shop.localhost";

/// Requests in one page load of a dev server.
///
/// A framework's dev server answers a navigation with the document, its
/// own client runtime, the modules of the page it is on, and every
/// stylesheet, font and image they name — each as its own request, because
/// a dev server serves modules unbundled so that a save can replace one of
/// them. A hundred is what a small project's first load comes to; a real
/// application is several times that, and every save adds more.
const PAGE_LOAD: usize = 100;

/// What one line may cost, in bytes as the file holds them.
///
/// The daemon's own lines average 177 bytes on the machine in the report
/// (`jiyu logs -n 40`), escape codes and all — the subscriber colours its
/// output whether it is writing to a terminal or to launchd's file. A
/// request line reads beside those, so it is held to the same order: past
/// this it is no longer one line about one request.
const BYTES_PER_LINE: usize = 256;

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement; `cargo xtask measure` runs it"]
async fn a_page_load_of_request_lines_against_the_limit_the_log_is_held_to() {
    let kept = Kept::installed();
    let dev = dev_server().await;
    let (proxy, handle) = proxy_to(dev).await;

    // The default first: a page load that works, on a machine where nobody
    // has set anything.
    for i in 0..PAGE_LOAD {
        get(proxy, &format!("/assets/silent-{i}.css")).await;
    }
    assert_eq!(
        kept.lines_about("/assets/silent-"),
        0,
        "a page load that worked, with the request log off, costs the file nothing"
    );

    handle.set_log_requests(true);
    let before = kept.bytes();
    for i in 0..PAGE_LOAD {
        get(proxy, &format!("/assets/index-{i}.css")).await;
    }
    let written = kept.bytes() - before;
    assert_eq!(
        kept.lines_about("/assets/index-"),
        PAGE_LOAD,
        "one line for one request"
    );

    let limit =
        usize::try_from(jiyu::config::Config::default().logs.max_size.bytes()).expect("a megabyte fits");
    let per_line = written / PAGE_LOAD;
    println!(
        "one line, as `jiyu logs` shows it:\n{}",
        kept.first_line_about("/assets/index-0")
    );
    println!(
        "a page load of {PAGE_LOAD} requests writes {written} bytes, {per_line} a line; the \
         {} MB the log is held to by default is {} such page loads",
        limit / 1024 / 1024,
        limit / written,
    );
    assert!(
        per_line <= BYTES_PER_LINE,
        "a request line came to {per_line} bytes, past the {BYTES_PER_LINE} a line about one \
         request is worth"
    );
}

/// The daemon's own subscriber, writing where the test can read it back.
///
/// It is what `jiyu::main` installs, so the bytes counted here are the
/// bytes launchd's file would hold, colour codes and all.
#[derive(Clone)]
struct Kept(Arc<Mutex<Vec<u8>>>);

impl Kept {
    fn installed() -> Self {
        let kept = Self(Arc::new(Mutex::new(Vec::new())));
        tracing_subscriber::fmt()
            .with_env_filter(tracing_subscriber::EnvFilter::new("info"))
            .with_writer(kept.clone())
            .init();
        kept
    }

    fn bytes(&self) -> usize {
        self.0.lock().expect("the buffer lock is not poisoned").len()
    }

    fn lines_about(&self, what: &str) -> usize {
        let held = self.0.lock().expect("the buffer lock is not poisoned");
        String::from_utf8_lossy(&held)
            .lines()
            .filter(|line| line.contains(what))
            .count()
    }

    /// One line as the file holds it, so that a run says what a reader of
    /// `jiyu logs` would see and not only how long it is.
    fn first_line_about(&self, what: &str) -> String {
        let held = self.0.lock().expect("the buffer lock is not poisoned");
        String::from_utf8_lossy(&held)
            .lines()
            .find(|line| line.contains(what))
            .unwrap_or_default()
            .to_owned()
    }
}

impl std::io::Write for Kept {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .expect("the buffer lock is not poisoned")
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl tracing_subscriber::fmt::MakeWriter<'_> for Kept {
    type Writer = Self;

    fn make_writer(&self) -> Self::Writer {
        self.clone()
    }
}

/// A dev server that answers everything, as one does for the assets of a
/// page it has.
async fn dev_server() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a free port");
    let addr = listener.local_addr().expect("an address");
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let answer = service_fn(|_: Request<hyper::body::Incoming>| async {
                    Ok::<_, Infallible>(Response::new(Empty::<Bytes>::new().boxed()))
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), answer)
                    .await;
            });
        }
    });
    addr
}

async fn proxy_to(dev: SocketAddr) -> (SocketAddr, Arc<Proxy>) {
    let routes: Routes = [(
        HOST_NAME.to_owned(),
        Route::Running {
            upstream: Upstream {
                addr: dev,
                scheme: Scheme::Http,
            },
            pid: 1,
        },
    )]
    .into_iter()
    .collect();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("a free port");
    let addr = listener.local_addr().expect("an address");
    let proxy = Arc::new(Proxy::new(jiyu_proxy::routes::shared(routes)));
    tokio::spawn(jiyu_proxy::serve(listener, Arc::clone(&proxy)));
    (addr, proxy)
}

/// One request, on a connection of its own, as a page's requests are
/// spread over the handful of connections a browser holds.
async fn get(proxy: SocketAddr, path: &str) {
    let stream = TcpStream::connect(proxy).await.expect("the proxy listens");
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .expect("a handshake");
    tokio::spawn(conn);
    let request = Request::get(path)
        .header(hyper::header::HOST, HOST_NAME)
        .body(Empty::<Bytes>::new())
        .expect("a request");
    let res = sender.send_request(request).await.expect("an answer");
    let _ = res.into_body().collect().await;
}
