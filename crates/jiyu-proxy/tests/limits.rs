mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use common::{HOST_NAME, dev_server};
use jiyu_core::server::{Scheme, Upstream};
use jiyu_proxy::routes::shared;
use jiyu_proxy::{Limits, Proxy, Route, Routes};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

async fn proxy_limited(limits: Limits) -> SocketAddr {
    let upstream = Upstream {
        addr: dev_server("127.0.0.1:0").await,
        scheme: Scheme::Http,
    };
    let routes: Routes = [(HOST_NAME.to_owned(), Route::Running { upstream, pid: 1 })]
        .into_iter()
        .collect();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let proxy = Proxy::new(shared(routes)).limited(limits);
    tokio::spawn(jiyu_proxy::serve(listener, Arc::new(proxy)));
    addr
}

async fn read_for(stream: &mut TcpStream, wait: Duration) -> (String, bool) {
    let mut answer = Vec::new();
    let ended = tokio::time::timeout(wait, stream.read_to_end(&mut answer))
        .await
        .is_ok();
    (String::from_utf8_lossy(&answer).into_owned(), ended)
}

async fn answer_to(proxy: SocketAddr, head: &str) -> String {
    let mut stream = TcpStream::connect(proxy).await.unwrap();
    stream.write_all(head.as_bytes()).await.unwrap();
    read_for(&mut stream, Duration::from_secs(5)).await.0
}

fn get(fields: &str) -> String {
    format!("GET /echo HTTP/1.1\r\nHost: {HOST_NAME}\r\nConnection: close\r\n{fields}\r\n")
}

#[tokio::test]
async fn a_request_head_over_about_400_kib_is_answered_431() {
    let proxy = proxy_limited(Limits::default()).await;

    let cookie = format!("Cookie: a={}\r\n", "x".repeat(256 * 1024));
    let answer = answer_to(proxy, &get(&cookie)).await;
    assert!(
        answer.starts_with("HTTP/1.1 200"),
        "a 256 KiB cookie is carried: {answer}"
    );

    let cookie = format!("Cookie: a={}\r\n", "x".repeat(512 * 1024));
    let answer = answer_to(proxy, &get(&cookie)).await;
    assert!(answer.starts_with("HTTP/1.1 431"), "{answer}");
}

#[tokio::test]
async fn more_than_a_hundred_header_fields_are_answered_431() {
    let proxy = proxy_limited(Limits::default()).await;
    let fields: String = "X-Field: x\r\n".repeat(101);
    let answer = answer_to(proxy, &get(&fields)).await;
    assert!(answer.starts_with("HTTP/1.1 431"), "{answer}");
}

#[tokio::test]
async fn a_request_head_not_sent_in_time_closes_the_connection() {
    let proxy = proxy_limited(Limits {
        header_read: Duration::from_millis(200),
        ..Limits::default()
    })
    .await;
    let answer = answer_to(proxy, &format!("GET /echo HTTP/1.1\r\nHost: {HOST_NAME}\r\n")).await;
    assert_eq!(answer, "");
}

#[tokio::test]
async fn a_kept_alive_connection_left_idle_is_closed_after_the_same_time() {
    let proxy = proxy_limited(Limits {
        header_read: Duration::from_millis(200),
        ..Limits::default()
    })
    .await;
    let mut stream = TcpStream::connect(proxy).await.unwrap();
    let head = format!("GET /echo HTTP/1.1\r\nHost: {HOST_NAME}\r\n\r\n");
    stream.write_all(head.as_bytes()).await.unwrap();
    let (answer, ended) = read_for(&mut stream, Duration::from_secs(5)).await;
    assert!(ended, "the idle connection was closed");
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
}

#[tokio::test]
async fn a_connection_past_the_limit_waits_for_a_free_one() {
    let proxy = proxy_limited(Limits {
        connections: 1,
        ..Limits::default()
    })
    .await;
    let first = TcpStream::connect(proxy).await.unwrap();
    let mut second = TcpStream::connect(proxy).await.unwrap();
    second.write_all(get("").as_bytes()).await.unwrap();
    let (answer, ended) = read_for(&mut second, Duration::from_millis(300)).await;
    assert!(!ended && answer.is_empty(), "answered past the limit: {answer}");

    drop(first);
    let (answer, _) = read_for(&mut second, Duration::from_secs(5)).await;
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
}

#[tokio::test]
async fn an_upgraded_connection_keeps_its_place_until_it_closes() {
    let proxy = proxy_limited(Limits {
        connections: 1,
        ..Limits::default()
    })
    .await;
    let mut socket = TcpStream::connect(proxy).await.unwrap();
    let head =
        format!("GET /upgrade HTTP/1.1\r\nHost: {HOST_NAME}\r\nConnection: upgrade\r\nUpgrade: echo\r\n\r\n");
    socket.write_all(head.as_bytes()).await.unwrap();
    let mut buf = [0u8; 1024];
    let n = socket.read(&mut buf).await.unwrap();
    assert!(
        buf[..n].starts_with(b"HTTP/1.1 101"),
        "{}",
        String::from_utf8_lossy(&buf[..n])
    );

    let mut second = TcpStream::connect(proxy).await.unwrap();
    second.write_all(get("").as_bytes()).await.unwrap();
    let (answer, ended) = read_for(&mut second, Duration::from_millis(300)).await;
    assert!(!ended && answer.is_empty(), "answered past the limit: {answer}");

    drop(socket);
    let (answer, _) = read_for(&mut second, Duration::from_secs(5)).await;
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
}

#[tokio::test]
async fn a_connection_that_sends_nothing_gives_its_slot_back_after_the_idle_limit() {
    let proxy = proxy_limited(Limits {
        connections: 1,
        idle: Duration::from_millis(200),
        ..Limits::default()
    })
    .await;
    let mut silent = TcpStream::connect(proxy).await.unwrap();
    let mut second = TcpStream::connect(proxy).await.unwrap();
    second.write_all(get("").as_bytes()).await.unwrap();
    let (answer, _) = read_for(&mut second, Duration::from_secs(5)).await;
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    let (answer, ended) = read_for(&mut silent, Duration::from_secs(1)).await;
    assert!(
        ended && answer.is_empty(),
        "the silent connection was closed unanswered: {answer}"
    );
}
