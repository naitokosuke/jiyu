//! A fake dev server and helpers shared by the proxy tests.

#![allow(dead_code)]

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use http_body_util::{BodyExt, Empty, Full};
use hyper::body::{Bytes, Frame, Incoming};
use hyper::header::{CONNECTION, UPGRADE};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;

pub(crate) const HOST_NAME: &str = "main.shop.localhost";

/// A fake dev server over plain HTTP:
/// - `/echo` answers with the request's Host, forwarding headers, and path.
/// - `/stream` sends one chunk, waits, then sends another.
/// - `/upgrade` switches protocols and echoes bytes back.
/// - `/cable` does the same, but only for an origin on its own allowlist.
pub(crate) async fn dev_server(bind: &str) -> SocketAddr {
    dev_server_counting(bind).await.0
}

/// The same dev server, counting the connections it accepted, which tells
/// whether the proxy opens one per request or keeps them.
pub(crate) async fn dev_server_counting(bind: &str) -> (SocketAddr, Arc<AtomicUsize>) {
    dev_server_on(TcpListener::bind(bind).await.unwrap())
}

pub(crate) fn dev_server_on(listener: TcpListener) -> (SocketAddr, Arc<AtomicUsize>) {
    let addr = listener.local_addr().unwrap();
    let accepted = Arc::new(AtomicUsize::new(0));
    let counter = accepted.clone();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            counter.fetch_add(1, Ordering::Relaxed);
            tokio::spawn(serve_dev(stream));
        }
    });
    (addr, accepted)
}

/// The same dev server, listening with HTTPS and a self-signed certificate,
/// as Vite does with its basic SSL plugin.
pub(crate) async fn dev_server_https() -> SocketAddr {
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let key = rustls::pki_types::PrivateKeyDer::Pkcs8(cert.signing_key.serialize_der().into());
    let config =
        rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert.cert.der().clone()], key)
            .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                if let Ok(tls) = acceptor.accept(stream).await {
                    serve_dev(tls).await;
                }
            });
        }
    });
    addr
}

async fn serve_dev(io: impl AsyncRead + AsyncWrite + Send + Unpin + 'static) {
    let _ = http1::Builder::new()
        .serve_connection(TokioIo::new(io), service_fn(dev_route))
        .with_upgrades()
        .await;
}

type TestBody = http_body_util::combinators::BoxBody<Bytes, Infallible>;

async fn dev_route(mut req: Request<Incoming>) -> Result<Response<TestBody>, Infallible> {
    let header = |name: &str| {
        req.headers()
            .get(name)
            .map_or_default(|v| v.to_str().unwrap().to_owned())
    };
    let seen = format!(
        "upgrade={} connection={} http2-settings={}",
        header("upgrade"),
        header("connection"),
        header("http2-settings")
    );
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
        // An API that only answers one origin, as a dev API with a fixed
        // allow-list does.
        "/api" => {
            let body = format!("origin={} referer={}", header("origin"), header("referer"));
            let mut res = Response::new(Full::new(Bytes::from(body)).boxed());
            if header("origin") == "http://localhost:1111" {
                res.headers_mut().insert(
                    "access-control-allow-origin",
                    "http://localhost:1111".parse().unwrap(),
                );
                res.headers_mut()
                    .insert("access-control-allow-credentials", "true".parse().unwrap());
            }
            Ok(res)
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
            let mut res = Response::new(ChannelBody(rx).boxed());
            res.headers_mut()
                .insert("content-type", "text/event-stream".parse().unwrap());
            Ok(res)
        }
        // Action Cable's own check, which is on the `Origin` and separate
        // from the host allowlist: its development default names
        // `http://localhost:<port>` and nothing else, and what it answers
        // an origin it does not know is a bare `404 Page not found`
        // (`respond_to_invalid_request`), measured against Rails 7.2.3.
        "/cable" if header("origin") != "http://localhost:1111" => {
            let mut res = Response::new(Full::new(Bytes::from_static(b"Page not found")).boxed());
            *res.status_mut() = StatusCode::NOT_FOUND;
            Ok(res)
        }
        "/seen" if header("upgrade").is_empty() => {
            let mut res = Response::new(Empty::new().boxed());
            res.headers_mut().insert("x-seen", seen.parse().unwrap());
            Ok(res)
        }
        "/upgrade" | "/cable" | "/seen" => {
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
            res.headers_mut()
                .insert(CONNECTION, "upgrade, x-dev-hop".parse().unwrap());
            res.headers_mut().insert(UPGRADE, "echo".parse().unwrap());
            res.headers_mut().insert("x-seen", seen.parse().unwrap());
            res.headers_mut().insert("x-dev-hop", "1".parse().unwrap());
            res.headers_mut()
                .insert("keep-alive", "timeout=5".parse().unwrap());
            res.headers_mut().insert(
                "sec-websocket-accept",
                "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=".parse().unwrap(),
            );
            Ok(res)
        }
        "/vite-blocked" => {
            let body = format!(
                "Blocked request. This host ({host:?}) is not allowed.\n\
                 To allow this host, add {host:?} to `server.allowedHosts` in vite.config.js.",
                host = header("host")
            );
            let mut res = Response::new(Full::new(Bytes::from(body)).boxed());
            *res.status_mut() = StatusCode::FORBIDDEN;
            Ok(res)
        }
        // The same rejection as Node really sends it: `res.end(body)` with
        // no length set by hand, so hyper answers chunked.
        "/vite-blocked-chunked" => {
            let body = format!(
                "Blocked request. This host ({host:?}) is not allowed.\n\
                 To allow this host, add {host:?} to `server.allowedHosts` in vite.config.js.",
                host = header("host")
            );
            let (tx, rx) = tokio::sync::mpsc::channel(1);
            tokio::spawn(async move {
                let _ = tx.send(Ok(Frame::data(Bytes::from(body)))).await;
            });
            let mut res = Response::new(ChannelBody(rx).boxed());
            *res.status_mut() = StatusCode::FORBIDDEN;
            Ok(res)
        }
        // What Django answers, in the shape that matters: `DEBUG` is the
        // only setting under which it names `ALLOWED_HOSTS` at all, and
        // under `DEBUG` the answer is its technical error page — a real
        // one came to 74,501 bytes for the smallest project there is, with
        // the line that names the setting near the top.
        "/django-blocked" => {
            let host = header("host");
            let body = format!(
                "<!DOCTYPE html>\n<html><head><style>{padding}</style></head>\n\
                 <body><h1>DisallowedHost at /</h1>\n\
                 <pre>Invalid HTTP_HOST header: {host:?}. \
                 You may need to add {host:?} to ALLOWED_HOSTS.</pre>\n\
                 <p>{padding}</p></body></html>",
                padding = "x".repeat(64 * 1024)
            );
            let mut res = Response::new(Full::new(Bytes::from(body)).boxed());
            *res.status_mut() = StatusCode::BAD_REQUEST;
            Ok(res)
        }
        // A file as `python3 -m http.server` answers it: dated, and
        // saying nothing of how long it may be kept (#271).
        "/static" => {
            let mut res = Response::new(Full::new(Bytes::from_static(b"<p>old</p>")).boxed());
            res.headers_mut()
                .insert("last-modified", "Tue, 10 Nov 2026 00:00:00 GMT".parse().unwrap());
            Ok(res)
        }
        // The same, from a dev server that says how long it may be kept.
        "/static-cached" => {
            let mut res = Response::new(Full::new(Bytes::from_static(b"<p>old</p>")).boxed());
            res.headers_mut()
                .insert("cache-control", "max-age=60".parse().unwrap());
            Ok(res)
        }
        // A path the dev server does not have, which is the commonest
        // thing to go wrong behind a name jiyu gave out.
        path if path.starts_with("/missing") => {
            let mut res = Response::new(Full::new(Bytes::from_static(b"Not found")).boxed());
            *res.status_mut() = StatusCode::NOT_FOUND;
            Ok(res)
        }
        _ => Ok(Response::new(Empty::new().boxed())),
    }
}

pub(crate) type Chunks = tokio::sync::mpsc::Sender<Result<Frame<Bytes>, Infallible>>;

pub(crate) async fn streaming_dev_server() -> (SocketAddr, Chunks) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    let body = std::sync::Mutex::new(Some(rx));
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let service = service_fn(move |_req: Request<Incoming>| {
            let rx = body.lock().unwrap().take().expect("the stream is asked for once");
            let mut res = Response::new(ChannelBody(rx));
            res.headers_mut()
                .insert("content-type", "text/event-stream".parse().unwrap());
            async move { Ok::<_, Infallible>(res) }
        });
        let _ = http1::Builder::new()
            .serve_connection(TokioIo::new(stream), service)
            .await;
    });
    (addr, tx)
}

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

pub(crate) async fn body_text(res: Response<Incoming>) -> String {
    String::from_utf8(res.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap()
}
