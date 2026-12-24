mod common;

use std::convert::Infallible;
use std::fmt::Write as _;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use common::HOST_NAME;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Empty, Full, StreamBody};
use hyper::body::{Bytes, Frame, Incoming};
use hyper::client::conn::http1::SendRequest;
use hyper::header::{CONNECTION, CONTENT_LENGTH, HOST, TRANSFER_ENCODING, UPGRADE};
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use jiyu_core::server::{Scheme, Upstream};
use jiyu_proxy::routes::shared;
use jiyu_proxy::{Proxy, Route, Routes, Timeouts};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Barrier, mpsc, oneshot};
use tokio::task::{JoinHandle, JoinSet};

type Body = BoxBody<Bytes, Infallible>;

const GUARD: Duration = Duration::from_secs(10);
const LARGE: usize = 16 * 1024 * 1024;
const TIMEOUTS: Timeouts = Timeouts {
    connect: Duration::from_millis(300),
    restart_grace: Duration::from_millis(300),
};

async fn within<T>(what: &str, fut: impl Future<Output = T>) -> T {
    tokio::time::timeout(GUARD, fut)
        .await
        .unwrap_or_else(|_| panic!("{what} did not happen within {GUARD:?}"))
}

fn full(bytes: impl Into<Bytes>) -> Body {
    Full::new(bytes.into()).boxed()
}

fn empty() -> Body {
    Empty::new().boxed()
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| u8::try_from(i % 251).unwrap()).collect()
}

fn get(path: &str) -> hyper::http::request::Builder {
    Request::get(path).header(HOST, format!("{HOST_NAME}:8480"))
}

struct ChannelBody(mpsc::Receiver<Bytes>);

impl hyper::body::Body for ChannelBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        self.0
            .poll_recv(cx)
            .map(|chunk| chunk.map(|bytes| Ok(Frame::data(bytes))))
    }
}

async fn upstream<F, Fut>(handler: F) -> SocketAddr
where
    F: Fn(Request<Incoming>) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Response<Body>> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    tokio::spawn(async move {
        serve_upstream(listener, handler, stopped).await;
        drop(stop);
    });
    addr
}

async fn serve_upstream<F, Fut>(listener: TcpListener, handler: F, mut stop: oneshot::Receiver<()>)
where
    F: Fn(Request<Incoming>) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Response<Body>> + Send + 'static,
{
    let mut connections = JoinSet::new();
    loop {
        let stream = tokio::select! {
            accepted = listener.accept() => accepted.unwrap().0,
            _ = &mut stop => break,
        };
        let handler = handler.clone();
        connections.spawn(async move {
            let service = service_fn(move |req| {
                let answer = handler(req);
                async move { Ok::<_, Infallible>(answer.await) }
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service)
                .with_upgrades()
                .await;
        });
    }
    drop(listener);
    connections.shutdown().await;
}

struct Restartable {
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Restartable {
    async fn start(bind: &str, tag: String) -> (SocketAddr, Self) {
        let listener = TcpListener::bind(bind).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (stop, stopped) = oneshot::channel();
        let handler = move |_req: Request<Incoming>| {
            let tag = tag.clone();
            async move { Response::new(full(tag)) }
        };
        let task = tokio::spawn(serve_upstream(listener, handler, stopped));
        (addr, Self { stop, task })
    }

    async fn stop(self) {
        let _ = self.stop.send(());
        self.task.await.unwrap();
    }
}

async fn accepting() -> (SocketAddr, mpsc::UnboundedReceiver<TcpStream>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            if tx.send(stream).is_err() {
                break;
            }
        }
    });
    (addr, rx)
}

async fn proxy_with(dev: SocketAddr, timeouts: Timeouts) -> SocketAddr {
    let upstream = Upstream {
        addr: dev,
        scheme: Scheme::Http,
    };
    let routes: Routes = [(HOST_NAME.to_owned(), Route::Running { upstream, pid: 1 })]
        .into_iter()
        .collect();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let proxy = Arc::new(Proxy::with_timeouts(shared(routes), timeouts));
    tokio::spawn(jiyu_proxy::serve(listener, proxy));
    addr
}

async fn proxy_to(dev: SocketAddr) -> SocketAddr {
    proxy_with(dev, TIMEOUTS).await
}

struct Browser {
    sender: SendRequest<Body>,
    conn: JoinHandle<()>,
}

impl Browser {
    async fn open(proxy: SocketAddr) -> Self {
        let stream = TcpStream::connect(proxy).await.unwrap();
        let (sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .unwrap();
        let conn = tokio::spawn(async move {
            let _ = conn.with_upgrades().await;
        });
        Self { sender, conn }
    }

    async fn send(&mut self, req: Request<Body>) -> Response<Incoming> {
        self.sender.ready().await.unwrap();
        self.sender.send_request(req).await.unwrap()
    }

    fn leave(self) {
        self.conn.abort();
    }
}

async fn ask(proxy: SocketAddr, req: Request<Body>) -> Response<Incoming> {
    Browser::open(proxy).await.send(req).await
}

async fn text(res: Response<Incoming>) -> String {
    String::from_utf8(res.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap()
}

async fn read_head(io: &mut (impl AsyncRead + Unpin)) -> String {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(io.read_u8().await.expect("the head ended early"));
    }
    String::from_utf8(head).unwrap().to_ascii_lowercase()
}

fn values<'a>(seen: &'a str, name: &str) -> Vec<&'a str> {
    seen.lines()
        .filter_map(|line| line.split_once(": "))
        .filter(|(key, _)| *key == name)
        .map(|(_, value)| value)
        .collect()
}

async fn headers_seen(req: Request<Incoming>) -> Response<Body> {
    let mut seen = String::new();
    for (name, value) in req.headers() {
        writeln!(seen, "{name}: {}", value.to_str().unwrap()).unwrap();
    }
    let mut res = Response::new(full(seen));
    let headers = res.headers_mut();
    headers.insert(CONNECTION, "x-internal".parse().unwrap());
    headers.insert("x-internal", "1".parse().unwrap());
    headers.insert("keep-alive", "timeout=5".parse().unwrap());
    headers.insert("x-kept", "1".parse().unwrap());
    res
}

async fn upload_seen(req: Request<Incoming>) -> Response<Body> {
    let header = |name| {
        req.headers()
            .get(name)
            .map_or_default(|value: &hyper::header::HeaderValue| value.to_str().unwrap().to_owned())
    };
    let length = header(CONTENT_LENGTH);
    let encoding = header(TRANSFER_ENCODING);
    let expect = header(hyper::header::EXPECT);
    let body = req.into_body().collect().await.unwrap().to_bytes();
    let intact = body == pattern(body.len());
    Response::new(full(format!(
        "cl={length} te={encoding} expect={expect} len={} intact={intact}",
        body.len()
    )))
}

#[tokio::test]
async fn a_websocket_upstream_may_speak_first_and_its_close_reaches_the_browser() {
    let (dev, mut accepted) = accepting().await;
    let proxy = proxy_to(dev).await;
    let req = get("/hmr")
        .header(CONNECTION, "Upgrade")
        .header(UPGRADE, "websocket")
        .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
        .header("sec-websocket-version", "13")
        .header("sec-websocket-protocol", "vite-hmr")
        .body(empty())
        .unwrap();
    let asking = tokio::spawn(ask(proxy, req));

    let mut server = within("the proxy connecting", accepted.recv()).await.unwrap();
    let head = read_head(&mut server).await;
    assert!(head.starts_with("get /hmr http/1.1\r\n"), "{head}");
    for line in [
        "connection: upgrade",
        "upgrade: websocket",
        "sec-websocket-key: dghlihnhbxbszsbub25jzq==",
        "sec-websocket-version: 13",
        "sec-websocket-protocol: vite-hmr",
    ] {
        assert!(
            head.contains(&format!("\r\n{line}\r\n")),
            "{line} missing from {head}"
        );
    }
    server
        .write_all(
            b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
              Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\nSec-WebSocket-Protocol: vite-hmr\r\n\r\n\
              connected",
        )
        .await
        .unwrap();

    let res = within("the 101", asking).await.unwrap();
    assert_eq!(res.status(), StatusCode::SWITCHING_PROTOCOLS);
    assert_eq!(res.headers()[UPGRADE], "websocket");
    assert_eq!(
        res.headers()["sec-websocket-accept"],
        "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
    );
    assert_eq!(res.headers()["sec-websocket-protocol"], "vite-hmr");
    let mut browser = TokioIo::new(within("the upgrade", hyper::upgrade::on(res)).await.unwrap());

    let mut greeting = [0u8; 9];
    within("the greeting", browser.read_exact(&mut greeting))
        .await
        .unwrap();
    assert_eq!(&greeting, b"connected");

    browser.write_all(b"ping").await.unwrap();
    let mut ping = [0u8; 4];
    within("the ping", server.read_exact(&mut ping)).await.unwrap();
    assert_eq!(&ping, b"ping");

    drop(server);
    let mut rest = Vec::new();
    within("the close", browser.read_to_end(&mut rest)).await.unwrap();
    assert!(rest.is_empty(), "{rest:?}");
}

#[tokio::test]
async fn a_browser_closing_a_websocket_closes_it_upstream() {
    let (dev, mut accepted) = accepting().await;
    let proxy = proxy_to(dev).await;
    let req = get("/hmr")
        .header(CONNECTION, "Upgrade")
        .header(UPGRADE, "websocket")
        .body(empty())
        .unwrap();
    let asking = tokio::spawn(ask(proxy, req));

    let mut server = within("the proxy connecting", accepted.recv()).await.unwrap();
    read_head(&mut server).await;
    server
        .write_all(b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n")
        .await
        .unwrap();
    let res = within("the 101", asking).await.unwrap();
    let mut browser = TokioIo::new(within("the upgrade", hyper::upgrade::on(res)).await.unwrap());
    browser.write_all(b"bye").await.unwrap();
    drop(browser);

    let mut rest = Vec::new();
    within("the close upstream", server.read_to_end(&mut rest))
        .await
        .unwrap();
    assert_eq!(rest, b"bye");
}

#[tokio::test]
async fn a_refused_upgrade_is_an_ordinary_answer_on_a_connection_that_keeps_working() {
    let dev = upstream(|req: Request<Incoming>| async move {
        if req.headers().contains_key(UPGRADE) {
            let mut res = Response::new(full("upgrade required elsewhere"));
            *res.status_mut() = StatusCode::BAD_REQUEST;
            return res;
        }
        Response::new(full("plain"))
    })
    .await;
    let proxy = proxy_to(dev).await;
    let mut browser = Browser::open(proxy).await;

    let refused = browser
        .send(
            get("/hmr")
                .header(CONNECTION, "Upgrade")
                .header(UPGRADE, "websocket")
                .body(empty())
                .unwrap(),
        )
        .await;
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    assert_eq!(text(refused).await, "upgrade required elsewhere");

    let plain = browser.send(get("/").body(empty()).unwrap()).await;
    assert_eq!(text(plain).await, "plain");
}

#[tokio::test]
async fn server_sent_events_reach_the_browser_one_by_one_and_end_with_the_stream() {
    let (feeds_tx, mut feeds) = mpsc::unbounded_channel();
    let dev = upstream(move |_req| {
        let feeds_tx = feeds_tx.clone();
        async move {
            let (tx, rx) = mpsc::channel(1);
            feeds_tx.send(tx).unwrap();
            let mut res = Response::new(ChannelBody(rx).boxed());
            res.headers_mut()
                .insert("content-type", "text/event-stream".parse().unwrap());
            res
        }
    })
    .await;
    let proxy = proxy_to(dev).await;

    let res = ask(proxy, get("/events").body(empty()).unwrap()).await;
    assert_eq!(res.headers()["content-type"], "text/event-stream");
    let feed = within("the stream opening", feeds.recv()).await.unwrap();
    let mut body = res.into_body();
    for event in ["data: one\n\n", "data: two\n\n", "data: three\n\n"] {
        feed.send(Bytes::from(event)).await.unwrap();
        let frame = within("an event", body.frame()).await.unwrap().unwrap();
        assert_eq!(frame.into_data().unwrap(), event);
    }
    drop(feed);
    assert!(within("the end of the stream", body.frame()).await.is_none());
}

#[tokio::test]
async fn a_browser_leaving_a_stream_closes_it_upstream() {
    let (feeds_tx, mut feeds) = mpsc::unbounded_channel();
    let dev = upstream(move |_req| {
        let feeds_tx = feeds_tx.clone();
        async move {
            let (tx, rx) = mpsc::channel(1);
            feeds_tx.send(tx).unwrap();
            Response::new(ChannelBody(rx).boxed())
        }
    })
    .await;
    let proxy = proxy_to(dev).await;

    let mut browser = Browser::open(proxy).await;
    let res = browser.send(get("/events").body(empty()).unwrap()).await;
    let feed = within("the stream opening", feeds.recv()).await.unwrap();
    feed.send(Bytes::from_static(b"data: one\n\n")).await.unwrap();
    let mut body = res.into_body();
    within("the first event", body.frame()).await.unwrap().unwrap();

    drop(body);
    browser.leave();
    within("the dev server seeing the stream closed", feed.closed()).await;
}

#[tokio::test]
async fn a_browser_giving_up_on_a_stalled_dev_server_closes_the_connection_to_it() {
    let (dev, mut accepted) = accepting().await;
    let proxy = proxy_to(dev).await;
    let mut browser = Browser::open(proxy).await;
    let req = get("/slow").body(empty()).unwrap();
    let asking = tokio::spawn(async move {
        let _ = browser.send(req).await;
    });

    let mut server = within("the proxy connecting", accepted.recv()).await.unwrap();
    read_head(&mut server).await;
    asking.abort();
    let _ = asking.await;

    let mut rest = Vec::new();
    within("the proxy closing its connection", server.read_to_end(&mut rest))
        .await
        .unwrap();
    assert!(rest.is_empty(), "{rest:?}");
}

#[tokio::test]
async fn a_long_poll_is_answered_whenever_the_dev_server_answers() {
    let (held_tx, mut held) = mpsc::unbounded_channel();
    let dev = upstream(move |_req| {
        let held_tx = held_tx.clone();
        async move {
            let (release, released) = oneshot::channel::<&'static str>();
            held_tx.send(release).unwrap();
            Response::new(full(released.await.unwrap()))
        }
    })
    .await;
    let quick = Timeouts {
        connect: Duration::from_millis(20),
        restart_grace: Duration::from_millis(20),
    };
    let proxy = proxy_with(dev, quick).await;

    let asking = tokio::spawn(ask(proxy, get("/poll").body(empty()).unwrap()));
    let release = within("the poll arriving", held.recv()).await.unwrap();
    tokio::time::sleep(quick.connect * 10).await;
    assert!(!asking.is_finished(), "the proxy answered a held poll by itself");
    release.send("news").unwrap();
    let res = within("the answer", asking).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(text(res).await, "news");
}

#[tokio::test]
async fn a_large_download_arrives_whole() {
    let dev = upstream(|_req| async { Response::new(full(pattern(LARGE))) }).await;
    let proxy = proxy_to(dev).await;

    let res = ask(proxy, get("/bundle.js").body(empty()).unwrap()).await;
    assert_eq!(res.headers()[CONTENT_LENGTH], LARGE.to_string());
    let body = within("the download", res.into_body().collect())
        .await
        .unwrap()
        .to_bytes();
    assert_eq!(body.len(), LARGE);
    assert!(body == pattern(LARGE), "the body arrived changed");
}

#[tokio::test]
async fn a_large_upload_arrives_whole_with_its_length() {
    let dev = upstream(upload_seen).await;
    let proxy = proxy_to(dev).await;

    let req = Request::post("/upload")
        .header(HOST, HOST_NAME)
        .body(full(pattern(LARGE)))
        .unwrap();
    let res = within("the upload", ask(proxy, req)).await;
    assert_eq!(
        text(res).await,
        format!("cl={LARGE} te= expect= len={LARGE} intact=true")
    );
}

#[tokio::test]
async fn a_streamed_upload_arrives_whole_and_chunked() {
    let dev = upstream(upload_seen).await;
    let proxy = proxy_to(dev).await;

    let whole = Bytes::from(pattern(64 * 64 * 1024));
    let chunks: Vec<_> = whole.chunks(64 * 1024).map(Bytes::copy_from_slice).collect();
    let body = StreamBody::new(tokio_stream::iter(
        chunks
            .into_iter()
            .map(|chunk| Ok::<_, Infallible>(Frame::data(chunk))),
    ));
    let req = Request::post("/upload")
        .header(HOST, HOST_NAME)
        .body(body.boxed())
        .unwrap();
    let res = within("the upload", ask(proxy, req)).await;
    assert_eq!(
        text(res).await,
        format!("cl= te=chunked expect= len={} intact=true", whole.len())
    );
}

#[tokio::test]
async fn an_upload_that_waits_for_100_continue_gets_it() {
    let dev = upstream(upload_seen).await;
    let proxy = proxy_to(dev).await;

    let mut client = TcpStream::connect(proxy).await.unwrap();
    client
        .write_all(
            format!(
                "POST /upload HTTP/1.1\r\nHost: {HOST_NAME}\r\nContent-Length: 11\r\n\
                 Expect: 100-continue\r\nConnection: close\r\n\r\n"
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let interim = within("the 100", read_head(&mut client)).await;
    assert!(interim.starts_with("http/1.1 100 continue\r\n"), "{interim}");
    client.write_all(&pattern(11)).await.unwrap();

    let mut answer = String::new();
    within("the answer", client.read_to_string(&mut answer))
        .await
        .unwrap();
    assert!(answer.starts_with("HTTP/1.1 200 OK\r\n"), "{answer}");
    assert!(
        answer.ends_with("cl=11 te= expect=100-continue len=11 intact=true"),
        "{answer}"
    );
}

#[tokio::test]
async fn a_dev_server_dying_mid_answer_is_an_error_for_the_browser_not_a_short_body() {
    let (dev, mut accepted) = accepting().await;
    let proxy = proxy_to(dev).await;
    for head in [
        "HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n0123456789",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\na\r\n0123456789\r\n",
    ] {
        let asking = tokio::spawn(ask(proxy, get("/app.js").body(empty()).unwrap()));
        let mut server = within("the proxy connecting", accepted.recv()).await.unwrap();
        read_head(&mut server).await;
        server.write_all(head.as_bytes()).await.unwrap();
        let res = within("the head", asking).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        drop(server);
        let body = within("the body ending", res.into_body().collect()).await;
        assert!(
            body.is_err(),
            "a cut answer reached the browser as complete for {head:?}"
        );
    }
}

#[tokio::test]
async fn a_request_the_dev_server_read_and_dropped_is_not_sent_to_it_again() {
    let (dev, mut accepted) = accepting().await;
    let proxy = proxy_to(dev).await;
    let asking = tokio::spawn(ask(proxy, get("/").body(empty()).unwrap()));
    let mut server = within("the proxy connecting", accepted.recv()).await.unwrap();
    read_head(&mut server).await;
    drop(server);
    let res = within("the answer", async {
        tokio::select! {
            res = asking => res.unwrap(),
            again = accepted.recv() => panic!(
                "the dev server read the request and hung up, and it was sent again ({})",
                again.is_some()
            ),
        }
    })
    .await;
    assert_eq!(res.status(), StatusCode::BAD_GATEWAY);
}

#[tokio::test]
async fn a_dev_server_that_hangs_up_or_answers_nonsense_is_a_bad_gateway() {
    let (dev, mut accepted) = accepting().await;
    let proxy = proxy_to(dev).await;
    for reply in [&b""[..], b"nonsense\r\n\r\n"] {
        let asking = tokio::spawn(ask(proxy, get("/").body(empty()).unwrap()));
        let mut server = within("the proxy connecting", accepted.recv()).await.unwrap();
        read_head(&mut server).await;
        server.write_all(reply).await.unwrap();
        drop(server);
        let res = within("the answer", asking).await.unwrap();
        assert_eq!(res.status(), StatusCode::BAD_GATEWAY, "for {reply:?}");
    }
}

#[tokio::test]
async fn a_dev_server_restarting_on_its_port_is_reached_on_the_same_browser_connection() {
    let (addr, mut server) = Restartable::start("127.0.0.1:0", "run 0".into()).await;
    let proxy = proxy_to(addr).await;
    let mut browser = Browser::open(proxy).await;
    assert_eq!(
        text(browser.send(get("/").body(empty()).unwrap()).await).await,
        "run 0"
    );

    for run in 1..=20 {
        server.stop().await;
        server = Restartable::start(&addr.to_string(), format!("run {run}"))
            .await
            .1;
        let res = browser.send(get("/").body(empty()).unwrap()).await;
        assert_eq!(res.status(), StatusCode::OK, "after restart {run}");
        assert_eq!(text(res).await, format!("run {run}"));
    }
}

#[tokio::test]
async fn forwarding_headers_say_what_jiyu_saw_and_keep_the_chain_before_it() {
    let dev = upstream(headers_seen).await;
    let proxy = proxy_to(dev).await;

    let req = get("/")
        .header("x-forwarded-for", "203.0.113.7")
        .header("x-forwarded-for", "198.51.100.2")
        .header("x-forwarded-host", "evil.example")
        .header("x-forwarded-proto", "https")
        .body(empty())
        .unwrap();
    let seen = text(ask(proxy, req).await).await;
    let host = format!("{HOST_NAME}:8480");
    assert_eq!(values(&seen, "host"), [host.as_str()], "{seen}");
    assert_eq!(values(&seen, "x-forwarded-host"), [host.as_str()], "{seen}");
    assert_eq!(values(&seen, "x-forwarded-proto"), ["http"], "{seen}");
    assert_eq!(
        values(&seen, "x-forwarded-for").join(", "),
        "203.0.113.7, 198.51.100.2, 127.0.0.1",
        "{seen}"
    );
}

#[tokio::test]
async fn a_host_that_is_not_a_name_and_a_port_reaches_no_dev_server() {
    let dev = upstream(|_req| async { Response::new(full("reached")) }).await;
    let proxy = proxy_to(dev).await;

    for host in [
        format!("{HOST_NAME}:1@evil.example"),
        format!("{HOST_NAME}:x"),
        format!("{HOST_NAME}:443\"<"),
    ] {
        let req = Request::get("/").header(HOST, &host).body(empty()).unwrap();
        let res = ask(proxy, req).await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{host}");
        assert_eq!(
            text(res).await,
            "The request has an invalid Host header.\n",
            "{host}"
        );
    }
}

#[tokio::test]
async fn a_host_reaches_the_dev_server_as_its_lowercase_name_and_port() {
    let dev = upstream(headers_seen).await;
    let proxy = proxy_to(dev).await;

    let req = Request::get("/")
        .header(HOST, "Main.Shop.Localhost.:8480")
        .body(empty())
        .unwrap();
    let seen = text(ask(proxy, req).await).await;
    let host = format!("{HOST_NAME}:8480");
    assert_eq!(values(&seen, "host"), [host.as_str()], "{seen}");
    assert_eq!(values(&seen, "x-forwarded-host"), [host.as_str()], "{seen}");
}

#[tokio::test]
async fn hop_by_hop_headers_stop_at_jiyu_in_both_directions() {
    let dev = upstream(headers_seen).await;
    let proxy = proxy_to(dev).await;

    let req = get("/")
        .header(CONNECTION, "keep-alive, x-hop")
        .header("x-hop", "1")
        .header("keep-alive", "timeout=5")
        .header("proxy-connection", "keep-alive")
        .header("te", "trailers")
        .header("x-end", "1")
        .body(empty())
        .unwrap();
    let res = ask(proxy, req).await;
    for name in ["x-internal", "keep-alive"] {
        assert!(!res.headers().contains_key(name), "{name} reached the browser");
    }
    assert!(
        res.headers()
            .get_all(CONNECTION)
            .iter()
            .all(|value| !value.to_str().unwrap().contains("x-internal")),
        "{:?}",
        res.headers()
    );
    assert_eq!(res.headers()["x-kept"], "1");

    let seen = text(res).await;
    for name in ["x-hop", "keep-alive", "proxy-connection", "te", "connection"] {
        assert!(
            values(&seen, name).is_empty(),
            "{name} reached the dev server: {seen}"
        );
    }
    assert_eq!(values(&seen, "x-end"), ["1"], "{seen}");
}

#[tokio::test]
async fn many_browser_connections_are_carried_at_once() {
    const CONNECTIONS: usize = 64;
    let barrier = Arc::new(Barrier::new(CONNECTIONS));
    let dev = upstream(move |req: Request<Incoming>| {
        let barrier = Arc::clone(&barrier);
        async move {
            barrier.wait().await;
            Response::new(full(req.uri().path().to_owned()))
        }
    })
    .await;
    let proxy = proxy_to(dev).await;

    let mut asking = JoinSet::new();
    for n in 0..CONNECTIONS {
        asking.spawn(async move {
            let res = ask(proxy, get(&format!("/{n}")).body(empty()).unwrap()).await;
            (n, text(res).await)
        });
    }
    let answers = within("every answer", asking.join_all()).await;
    assert_eq!(answers.len(), CONNECTIONS);
    for (n, answer) in answers {
        assert_eq!(answer, format!("/{n}"));
    }
}

#[tokio::test]
async fn an_http_1_0_client_gets_a_streamed_answer_without_chunking() {
    let dev = upstream(|_req| async {
        let chunks = ["one", "two"].map(|chunk| Ok::<_, Infallible>(Frame::data(Bytes::from(chunk))));
        Response::new(StreamBody::new(tokio_stream::iter(chunks)).boxed())
    })
    .await;
    let proxy = proxy_to(dev).await;

    let mut client = TcpStream::connect(proxy).await.unwrap();
    client
        .write_all(format!("GET / HTTP/1.0\r\nHost: {HOST_NAME}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut answer = String::new();
    within("the answer and the close", client.read_to_string(&mut answer))
        .await
        .unwrap();
    let (head, body) = answer.split_once("\r\n\r\n").unwrap();
    assert!(head.contains(" 200 OK"), "{head}");
    assert!(!head.to_ascii_lowercase().contains("transfer-encoding"), "{head}");
    assert_eq!(body, "onetwo");
}

#[tokio::test]
async fn an_http_1_0_client_without_a_host_is_told_so() {
    let dev = upstream(|_req| async { Response::new(full("reached")) }).await;
    let proxy = proxy_to(dev).await;

    let mut client = TcpStream::connect(proxy).await.unwrap();
    client.write_all(b"GET / HTTP/1.0\r\n\r\n").await.unwrap();
    let mut answer = String::new();
    within("the answer and the close", client.read_to_string(&mut answer))
        .await
        .unwrap();
    assert!(answer.contains(" 400 Bad Request\r\n"), "{answer}");
    assert!(answer.ends_with("The request has no Host header.\n"), "{answer}");
}

async fn raw(proxy: SocketAddr, request: &str) -> String {
    let mut stream = TcpStream::connect(proxy).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        within("the answer", stream.read_exact(&mut byte)).await.unwrap();
        head.push(byte[0]);
    }
    String::from_utf8(head).unwrap()
}

#[tokio::test]
async fn options_asterisk_is_answered_by_jiyu_and_leaves_the_dev_server_alone() {
    let (dev, accepted) = common::dev_server_counting("127.0.0.1:0").await;
    let proxy = proxy_to(dev).await;

    let head = raw(
        proxy,
        &format!("OPTIONS * HTTP/1.1\r\nHost: {HOST_NAME}:8480\r\n\r\n"),
    )
    .await;
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    let head = raw(
        proxy,
        &format!("GET * HTTP/1.1\r\nHost: {HOST_NAME}:8480\r\n\r\n"),
    )
    .await;
    assert!(head.starts_with("HTTP/1.1 400"), "{head}");
    assert_eq!(accepted.load(std::sync::atomic::Ordering::Relaxed), 0);

    let started = std::time::Instant::now();
    let mut browser = Browser::open(proxy).await;
    let res = within(
        "the next request",
        browser.send(get("/echo").body(empty()).unwrap()),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert!(
        started.elapsed() < TIMEOUTS.restart_grace,
        "the dev server is not taken for one that stopped answering"
    );
    browser.leave();
}

#[tokio::test]
async fn an_answer_with_as_many_headers_as_node_sends_reaches_the_browser() {
    let dev = upstream(|_req| async {
        let mut res = Response::new(full("ok"));
        for i in 0..1500 {
            res.headers_mut().append(
                "link",
                format!("</chunk-{i}.js>; rel=modulepreload").parse().unwrap(),
            );
        }
        res
    })
    .await;
    let proxy = proxy_to(dev).await;
    let stream = TcpStream::connect(proxy).await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::Builder::new()
        .max_headers(2000)
        .handshake(TokioIo::new(stream))
        .await
        .unwrap();
    tokio::spawn(conn);
    let res = within("the answer", sender.send_request(get("/").body(empty()).unwrap())).await;
    let res = res.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers().get_all("link").iter().count(), 1500);
}
