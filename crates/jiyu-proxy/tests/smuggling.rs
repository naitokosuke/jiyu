mod common;

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::HOST_NAME;
use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use jiyu_core::server::{Scheme, Upstream};
use jiyu_proxy::routes::shared;
use jiyu_proxy::{Intercept, Proxy, Route, Routes};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const GUARD: Duration = Duration::from_secs(5);

type Seen = Arc<Mutex<Vec<String>>>;

async fn recording_dev() -> (SocketAddr, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Seen::default();
    let log = seen.clone();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let log = log.clone();
            tokio::spawn(async move {
                let service = service_fn(move |req: Request<Incoming>| {
                    let log = log.clone();
                    async move {
                        let header = |name: &str| {
                            req.headers()
                                .get(name)
                                .map_or_default(|v| v.to_str().unwrap().to_owned())
                        };
                        let head = format!(
                            "{} {} xfh={} hops={}",
                            req.method(),
                            req.uri().path(),
                            header("x-forwarded-host"),
                            header("x-jiyu-hops"),
                        );
                        let body = match req.into_body().collect().await {
                            Ok(body) => String::from_utf8_lossy(&body.to_bytes()).into_owned(),
                            Err(_) => "<broken>".to_owned(),
                        };
                        log.lock().unwrap().push(format!("{head} body={body}"));
                        Ok::<_, Infallible>(Response::new(Full::new(Bytes::from_static(b"ok"))))
                    }
                });
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    (addr, seen)
}

async fn raw_dev() -> (SocketAddr, Arc<Mutex<Vec<u8>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let received = Arc::new(Mutex::new(Vec::new()));
    let log = received.clone();
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let log = log.clone();
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut byte = [0];
                while !head.ends_with(b"\r\n\r\n") && stream.read_exact(&mut byte).await.is_ok() {
                    head.push(byte[0]);
                }
                log.lock().unwrap().extend_from_slice(&head);
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                    .await;
            });
        }
    });
    (addr, received)
}

async fn proxy_to(dev: SocketAddr) -> SocketAddr {
    let upstream = Upstream {
        addr: dev,
        scheme: Scheme::Http,
    };
    let routes: Routes = [(HOST_NAME.to_owned(), Route::Running { upstream, pid: 1 })]
        .into_iter()
        .collect();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(jiyu_proxy::serve(listener, Arc::new(Proxy::new(shared(routes)))));
    addr
}

async fn exchange(proxy: SocketAddr, bytes: &[u8]) -> String {
    let mut stream = TcpStream::connect(proxy).await.unwrap();
    let _ = stream.write_all(bytes).await;
    let mut answer = Vec::new();
    let read = tokio::time::timeout(GUARD, stream.read_to_end(&mut answer)).await;
    let answer = String::from_utf8_lossy(&answer).into_owned();
    assert!(read.is_ok(), "jiyu kept the connection open after: {answer}");
    answer
}

fn statuses(answer: &str) -> Vec<&str> {
    answer
        .match_indices("HTTP/1.1 ")
        .map(|(at, _)| &answer[at + 9..at + 12])
        .collect()
}

fn smuggled() -> String {
    format!("GET /smuggled HTTP/1.1\r\nHost: {HOST_NAME}\r\n\r\n")
}

fn seen(log: &Seen) -> Vec<String> {
    log.lock().unwrap().clone()
}

fn first_seen(body: &str) -> String {
    format!("POST /first xfh={HOST_NAME} hops=1 body={body}")
}

#[tokio::test]
async fn a_request_with_both_content_length_and_transfer_encoding_is_read_as_chunked_and_closed() {
    let (dev, log) = recording_dev().await;
    let proxy = proxy_to(dev).await;
    let body = format!("5\r\nhello\r\n0\r\n\r\n{}", smuggled());
    for framing in [
        format!("Content-Length: {}\r\nTransfer-Encoding: chunked", body.len()),
        format!("Transfer-Encoding: chunked\r\nContent-Length: {}", body.len()),
    ] {
        log.lock().unwrap().clear();
        let request = format!("POST /first HTTP/1.1\r\nHost: {HOST_NAME}\r\n{framing}\r\n\r\n{body}");
        let answer = exchange(proxy, request.as_bytes()).await;
        assert_eq!(statuses(&answer), ["200"], "{framing}: {answer}");
        assert_eq!(seen(&log), [first_seen("hello")], "{framing}");
    }
}

#[tokio::test]
async fn differing_content_lengths_are_answered_400() {
    let (dev, log) = recording_dev().await;
    let proxy = proxy_to(dev).await;
    for framing in [
        "Content-Length: 5\r\nContent-Length: 6",
        "Content-Length: 5, 6",
        "Content-Length: +5",
    ] {
        let request = format!(
            "POST /first HTTP/1.1\r\nHost: {HOST_NAME}\r\n{framing}\r\n\r\nhello!{}",
            smuggled()
        );
        let answer = exchange(proxy, request.as_bytes()).await;
        assert_eq!(statuses(&answer), ["400"], "{framing}: {answer}");
    }
    assert_eq!(seen(&log), Vec::<String>::new());
}

#[tokio::test]
async fn a_transfer_encoding_other_than_plain_chunked_is_answered_400() {
    let (dev, log) = recording_dev().await;
    let proxy = proxy_to(dev).await;
    for (version, framing) in [
        ("1.1", "Transfer-Encoding: chunked, identity"),
        ("1.1", "Transfer-Encoding: chunked\r\nTransfer-Encoding: identity"),
        ("1.1", "Transfer-Encoding: xchunked"),
        ("1.1", "Transfer-Encoding: identity"),
        ("1.1", "Transfer-Encoding : chunked"),
        ("1.1", "Transfer-Encoding\t: chunked"),
        ("1.1", "Transfer-Encoding: identity\r\n chunked"),
        ("1.1", "X-Padding: a\r\n\tTransfer-Encoding: chunked"),
        ("1.0", "Transfer-Encoding: chunked"),
    ] {
        let request = format!(
            "POST /first HTTP/{version}\r\nHost: {HOST_NAME}\r\nContent-Length: 5\r\n{framing}\r\n\r\n\
             5\r\nhello\r\n0\r\n\r\n{}",
            smuggled()
        );
        let answer = exchange(proxy, request.as_bytes()).await;
        assert_eq!(statuses(&answer), ["400"], "{framing:?}: {answer}");
    }
    assert_eq!(seen(&log), Vec::<String>::new());
}

#[tokio::test]
async fn a_bare_cr_in_a_header_line_is_answered_400() {
    let (dev, log) = recording_dev().await;
    let proxy = proxy_to(dev).await;
    for line in [
        "X-Probe: a\rContent-Length: 5",
        "X-Probe: a\r Transfer-Encoding: chunked",
    ] {
        let request = format!(
            "POST /first HTTP/1.1\r\nHost: {HOST_NAME}\r\n{line}\r\n\r\nhello{}",
            smuggled()
        );
        let answer = exchange(proxy, request.as_bytes()).await;
        assert_eq!(statuses(&answer), ["400"], "{line:?}: {answer}");
    }
    assert_eq!(seen(&log), Vec::<String>::new());
}

#[tokio::test]
async fn a_bare_lf_in_a_header_line_reaches_the_dev_server_as_crlf() {
    let (dev, received) = raw_dev().await;
    let proxy = proxy_to(dev).await;
    let request = format!("GET /first HTTP/1.1\r\nHost: {HOST_NAME}\nX-Probe: a\nConnection: close\r\n\r\n");
    let answer = exchange(proxy, request.as_bytes()).await;
    assert_eq!(statuses(&answer), ["200"], "{answer}");
    let received = String::from_utf8(received.lock().unwrap().clone()).unwrap();
    assert_eq!(received.matches(" HTTP/1.1\r\n").count(), 1, "{received:?}");
    assert_eq!(
        received.matches('\n').count(),
        received.matches("\r\n").count(),
        "{received:?}"
    );
    assert!(
        received.to_ascii_lowercase().contains("\r\nx-probe: a\r\n"),
        "{received:?}"
    );
}

#[tokio::test]
async fn an_invalid_chunk_size_line_ends_the_connection_without_a_second_request() {
    let (dev, log) = recording_dev().await;
    let proxy = proxy_to(dev).await;
    for size in ["zz", "-5", "5 5", "5\n", "5;a\n", "1ffffffffffffffff5"] {
        log.lock().unwrap().clear();
        let request = format!(
            "POST /first HTTP/1.1\r\nHost: {HOST_NAME}\r\nTransfer-Encoding: chunked\r\n\r\n\
             {size}\r\nhello\r\n0\r\n\r\n{}",
            smuggled()
        );
        let answer = exchange(proxy, request.as_bytes()).await;
        assert_eq!(statuses(&answer), ["502"], "{size:?}: {answer}");
        let broken = first_seen("<broken>");
        assert!(
            seen(&log).iter().all(|entry| *entry == broken),
            "{size:?}: {:?}",
            seen(&log)
        );
    }
}

#[tokio::test]
async fn the_intercept_listener_answers_malformed_framing_400() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let intercept = listener.local_addr().unwrap();
    let dir = tempfile::tempdir().unwrap();
    tokio::spawn(jiyu_proxy::serve_intercept(
        listener,
        Arc::new(Proxy::new(shared(Routes::default()))),
        Intercept {
            is_target: Box::new(|_| false),
            ca_dir: dir.path().to_owned(),
            upstream_roots: Arc::new(|| Ok(String::new())),
            is_own_client: Arc::new(|_, _| true),
        },
    ));
    for framing in [
        "Content-Length: 5\r\nContent-Length: 6",
        "Content-Length: 5\r\nTransfer-Encoding: xchunked",
        "Transfer-Encoding : chunked",
        "X-Probe: a\rContent-Length: 5",
    ] {
        let request =
            format!("POST http://localhost/ HTTP/1.1\r\nHost: localhost\r\n{framing}\r\n\r\nhello!");
        let answer = exchange(intercept, request.as_bytes()).await;
        assert_eq!(statuses(&answer), ["400"], "{framing:?}: {answer}");
    }
}

#[tokio::test]
async fn bytes_after_the_declared_length_are_read_by_jiyu_as_its_own_next_request() {
    let (dev, log) = recording_dev().await;
    let proxy = proxy_to(dev).await;
    let request = format!(
        "POST /first HTTP/1.1\r\nHost: {HOST_NAME}\r\nContent-Length: 5\r\n\r\nhello\
         GET /second HTTP/1.1\r\nHost: {HOST_NAME}\r\nX-Jiyu-Hops: 0\r\nConnection: close\r\n\r\n"
    );
    let answer = exchange(proxy, request.as_bytes()).await;
    assert_eq!(statuses(&answer), ["200", "200"], "{answer}");
    assert_eq!(
        seen(&log),
        [
            first_seen("hello"),
            format!("GET /second xfh={HOST_NAME} hops=1 body="),
        ]
    );
}
