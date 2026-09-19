//! The proxy against real fake dev servers.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use http_body_util::{BodyExt, Empty, Full};
use hyper::body::{Bytes, Frame, Incoming};
use hyper::header::{CONNECTION, HOST, UPGRADE};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use jiyu_core::server::{Scheme, Upstream};
use jiyu_proxy::routes::shared;
use jiyu_proxy::{Proxy, Routes};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const HOST_NAME: &str = "main.shop.localhost";

/// A fake dev server:
/// - `/echo` answers with the request's Host, forwarding headers, and path.
/// - `/stream` sends one chunk, waits, then sends another.
/// - `/upgrade` switches protocols and echoes bytes back.
async fn dev_server(bind: &str) -> SocketAddr {
    let listener = TcpListener::bind(bind).await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                let service = service_fn(dev_route);
                let _ = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .with_upgrades()
                    .await;
            });
        }
    });
    addr
}

type TestBody = http_body_util::combinators::BoxBody<Bytes, Infallible>;

async fn dev_route(mut req: Request<Incoming>) -> Result<Response<TestBody>, Infallible> {
    let header = |name: &str| {
        req.headers()
            .get(name)
            .map(|v| v.to_str().unwrap().to_owned())
            .unwrap_or_default()
    };
    match req.uri().path() {
        "/echo" => {
            let body = format!(
                "host={} xfh={} xfp={} xff={} hops={} path={}",
                header("host"),
                header("x-forwarded-host"),
                header("x-forwarded-proto"),
                header("x-forwarded-for"),
                header("x-jiyu-hops"),
                req.uri().path_and_query().unwrap(),
            );
            Ok(Response::new(Full::new(Bytes::from(body)).boxed()))
        }
        "/stream" => {
            let (tx, rx) = tokio::sync::mpsc::channel::<Result<Frame<Bytes>, Infallible>>(2);
            tokio::spawn(async move {
                let _ = tx
                    .send(Ok(Frame::data(Bytes::from_static(b"data: first\n\n"))))
                    .await;
                tokio::time::sleep(Duration::from_millis(800)).await;
                let _ = tx
                    .send(Ok(Frame::data(Bytes::from_static(b"data: second\n\n"))))
                    .await;
            });
            let body = ChannelBody(rx).boxed();
            let mut res = Response::new(body);
            res.headers_mut()
                .insert("content-type", "text/event-stream".parse().unwrap());
            Ok(res)
        }
        "/upgrade" => {
            let on_upgrade = hyper::upgrade::on(&mut req);
            tokio::spawn(async move {
                let mut io = TokioIo::new(on_upgrade.await.unwrap());
                let mut buf = [0u8; 64];
                loop {
                    let n = io.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    io.write_all(&buf[..n]).await.unwrap();
                }
            });
            let mut res = Response::new(Empty::new().boxed());
            *res.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
            res.headers_mut().insert(CONNECTION, "upgrade".parse().unwrap());
            res.headers_mut().insert(UPGRADE, "echo".parse().unwrap());
            Ok(res)
        }
        _ => Ok(Response::new(Empty::new().boxed())),
    }
}

/// A body that yields frames as they arrive on a channel.
struct ChannelBody(tokio::sync::mpsc::Receiver<Result<Frame<Bytes>, Infallible>>);

impl hyper::body::Body for ChannelBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        self.0.poll_recv(cx)
    }
}

async fn proxy_to(upstream: Option<SocketAddr>) -> SocketAddr {
    let routes: Routes = upstream
        .map(|addr| {
            (
                HOST_NAME.to_owned(),
                Upstream {
                    addr,
                    scheme: Scheme::Http,
                },
            )
        })
        .into_iter()
        .collect();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let proxy = Proxy::with_connect_timeout(shared(routes), "https", Duration::from_millis(300));
    tokio::spawn(jiyu_proxy::serve(listener, Arc::new(proxy)));
    addr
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

async fn body_text(res: Response<Incoming>) -> String {
    String::from_utf8(res.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap()
}

#[tokio::test]
async fn forwards_with_the_original_host_and_forwarding_headers() {
    let proxy = proxy_to(Some(dev_server("127.0.0.1:0").await)).await;
    let res = send(proxy, get("/echo?a=1").body(Empty::new()).unwrap()).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        body_text(res).await,
        format!("host={HOST_NAME}:8480 xfh={HOST_NAME}:8480 xfp=https xff=127.0.0.1 hops=1 path=/echo?a=1")
    );
}

#[tokio::test]
async fn reaches_a_dev_server_listening_only_on_ipv6() {
    let Ok(listener) = std::net::TcpListener::bind("[::1]:0") else {
        return; // No IPv6 loopback on this machine.
    };
    drop(listener);
    let proxy = proxy_to(Some(dev_server("[::1]:0").await)).await;
    let res = send(proxy, get("/echo").body(Empty::new()).unwrap()).await;
    assert_eq!(res.status(), StatusCode::OK);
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
    let proxy = proxy_to(Some(socket.local_addr().unwrap())).await;
    let res = send(proxy, get("/").body(Empty::new()).unwrap()).await;
    assert_eq!(res.status(), StatusCode::BAD_GATEWAY);
}

#[tokio::test]
async fn a_request_looping_through_jiyu_is_stopped() {
    let proxy = proxy_to(Some(dev_server("127.0.0.1:0").await)).await;
    let req = get("/echo")
        .header("x-jiyu-hops", "5")
        .body(Empty::new())
        .unwrap();
    assert_eq!(send(proxy, req).await.status(), StatusCode::LOOP_DETECTED);
}

#[tokio::test]
async fn streamed_responses_are_not_held_back() {
    let proxy = proxy_to(Some(dev_server("127.0.0.1:0").await)).await;
    let res = send(proxy, get("/stream").body(Empty::new()).unwrap()).await;
    let started = Instant::now();
    let mut body = res.into_body();
    let first = body.frame().await.unwrap().unwrap().into_data().unwrap();
    assert_eq!(first, "data: first\n\n");
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "first chunk took {:?}",
        started.elapsed()
    );
    let second = body.frame().await.unwrap().unwrap().into_data().unwrap();
    assert_eq!(second, "data: second\n\n");
}

#[tokio::test]
async fn upgraded_connections_are_relayed_both_ways() {
    let proxy = proxy_to(Some(dev_server("127.0.0.1:0").await)).await;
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
