use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Empty, Full, StreamBody};
use hyper::body::{Bytes, Frame, Incoming};
use hyper::header::HOST;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use jiyu_core::server::{Scheme, Upstream};
use jiyu_proxy::compat::MAX_BODY;
use jiyu_proxy::routes::shared;
use jiyu_proxy::{Proxy, Route, Routes};
use tokio::net::{TcpListener, TcpStream};
use tokio_stream::StreamExt as _;

const HOST_NAME: &str = "main.shop.localhost";

type TestBody = BoxBody<Bytes, Infallible>;

fn forbidden(body: TestBody) -> Response<TestBody> {
    let mut res = Response::new(body);
    *res.status_mut() = StatusCode::FORBIDDEN;
    res
}

async fn dev_route(req: Request<Incoming>) -> Result<Response<TestBody>, Infallible> {
    Ok(match req.uri().path() {
        "/vite-blocked" => {
            forbidden(Full::new(Bytes::from_static(b"add it to `server.allowedHosts`")).boxed())
        }
        "/own-403-at-the-cap" => forbidden(Full::new(Bytes::from(vec![b'x'; MAX_BODY])).boxed()),
        "/own-403-past-the-cap-and-still-going" => {
            let first = Frame::data(Bytes::from(vec![b'x'; MAX_BODY + 1]));
            let frames = tokio_stream::iter([Ok(first)]).chain(tokio_stream::pending());
            forbidden(StreamBody::new(frames).boxed())
        }
        "/a-page-still-going" => {
            let first = Frame::data(Bytes::from_static(b"<p>first</p>"));
            let frames = tokio_stream::iter([Ok(first)]).chain(tokio_stream::pending());
            Response::new(StreamBody::new(frames).boxed())
        }
        "/own-403-that-stalls" => {
            let first = Frame::data(Bytes::from(vec![b'x'; 1024]));
            let rest = Later {
                sleep: Box::pin(tokio::time::sleep(STALL)),
                frame: Some(Frame::data(Bytes::from_static(b"the rest"))),
            };
            forbidden(StreamBody::new(tokio_stream::iter([Ok(first)]).chain(rest)).boxed())
        }
        _ => Response::new(Empty::new().boxed()),
    })
}

const STALL: Duration = Duration::from_secs(6);

struct Later {
    sleep: std::pin::Pin<Box<tokio::time::Sleep>>,
    frame: Option<Frame<Bytes>>,
}

impl tokio_stream::Stream for Later {
    type Item = Result<Frame<Bytes>, Infallible>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        match self.sleep.as_mut().poll(cx) {
            std::task::Poll::Ready(()) => std::task::Poll::Ready(self.frame.take().map(Ok)),
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    }
}

async fn dev_server() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            tokio::spawn(http1::Builder::new().serve_connection(TokioIo::new(stream), service_fn(dev_route)));
        }
    });
    addr
}

async fn proxy() -> (SocketAddr, Arc<Proxy>) {
    let upstream = Upstream {
        addr: dev_server().await,
        scheme: Scheme::Http,
    };
    let routes: Routes = [(HOST_NAME.to_owned(), Route::Running { upstream, pid: 1 })]
        .into_iter()
        .collect();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let proxy = Arc::new(Proxy::new(shared(routes)));
    tokio::spawn(jiyu_proxy::serve(listener, Arc::clone(&proxy)));
    (addr, proxy)
}

async fn navigate(proxy: SocketAddr, path: &str) -> Response<Incoming> {
    ask(proxy, path, "navigate").await
}

async fn ask(proxy: SocketAddr, path: &str, mode: &str) -> Response<Incoming> {
    let stream = TcpStream::connect(proxy).await.unwrap();
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .unwrap();
    tokio::spawn(conn);
    let req = Request::get(path)
        .header(HOST, HOST_NAME)
        .header("sec-fetch-mode", mode)
        .body(Empty::<Bytes>::new())
        .unwrap();
    sender.send_request(req).await.unwrap()
}

#[tokio::test]
async fn a_fetch_the_app_itself_refuses_ends_a_held_rejection_and_one_past_the_cap_does_not() {
    let (addr, proxy) = proxy().await;
    let turned = ask(addr, "/vite-blocked", "cors").await;
    turned.into_body().collect().await.unwrap();
    assert!(proxy.rejections().get(HOST_NAME).is_some());

    let mut endless = ask(addr, "/own-403-past-the-cap-and-still-going", "cors")
        .await
        .into_body();
    let mut read = 0;
    while read <= MAX_BODY {
        read += endless.frame().await.unwrap().unwrap().into_data().unwrap().len();
    }
    assert!(proxy.rejections().get(HOST_NAME).is_some());

    let own = ask(addr, "/own-403-at-the-cap", "cors").await;
    assert_eq!(
        own.into_body().collect().await.unwrap().to_bytes().len(),
        MAX_BODY
    );
    assert!(proxy.rejections().get(HOST_NAME).is_none());
}

#[tokio::test]
async fn a_page_as_long_as_the_cap_is_read_whole_and_ends_a_held_rejection() {
    let (addr, proxy) = proxy().await;
    let turned = navigate(addr, "/vite-blocked").await;
    assert_eq!(turned.status(), StatusCode::FORBIDDEN);
    assert!(
        proxy.rejections().get(HOST_NAME).is_some(),
        "the rejection is held"
    );

    let own = navigate(addr, "/own-403-at-the-cap").await;
    assert_eq!(own.status(), StatusCode::FORBIDDEN);
    let body = own.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(body.len(), MAX_BODY);
    assert!(
        proxy.rejections().get(HOST_NAME).is_none(),
        "a 403 the app answered itself means the name got through"
    );
}

#[tokio::test]
async fn a_page_longer_than_the_cap_is_handed_on_before_it_ends() {
    let (addr, _proxy) = proxy().await;
    let res = tokio::time::timeout(
        Duration::from_secs(10),
        navigate(addr, "/own-403-past-the-cap-and-still-going"),
    )
    .await
    .expect("the answer is not held back until the page ends");
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    let mut body = res.into_body();
    let mut read = 0;
    while read <= MAX_BODY {
        let frame = tokio::time::timeout(Duration::from_secs(10), body.frame())
            .await
            .expect("what was read is passed on")
            .expect("the page goes on")
            .unwrap();
        read += frame.data_ref().map_or(0, Bytes::len);
    }
    assert_eq!(read, MAX_BODY + 1);
}

#[tokio::test]
async fn a_page_that_stalls_is_handed_on_with_what_it_sent_and_the_rest_follows() {
    let (addr, proxy) = proxy().await;
    let res = tokio::time::timeout(Duration::from_secs(4), navigate(addr, "/own-403-that-stalls"))
        .await
        .expect("the answer is handed on before the dev server sends the rest");
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    let mut body = res.into_body();
    let mut read = 0;
    while read < 1024 {
        let frame = tokio::time::timeout(Duration::from_secs(1), body.frame())
            .await
            .expect("what was read is passed on at once")
            .expect("the page goes on")
            .unwrap();
        read += frame.data_ref().map_or(0, Bytes::len);
    }
    assert_eq!(read, 1024);
    let rest = body.collect().await.unwrap().to_bytes();
    assert_eq!(rest, Bytes::from_static(b"the rest"));
    assert!(proxy.rejections().get(HOST_NAME).is_none());
}

#[tokio::test]
async fn only_a_short_refusal_waits_for_the_rest_of_the_page() {
    let (addr, _proxy) = proxy().await;
    let stalled = navigate(addr, "/own-403-that-stalls");
    tokio::pin!(stalled);
    let started = tokio::time::timeout(Duration::from_millis(100), &mut stalled).await;
    assert!(started.is_err());

    for path in ["/own-403-past-the-cap-and-still-going", "/a-page-still-going"] {
        tokio::select! {
            biased;
            _ = &mut stalled => panic!("{path} was held back as long as a refusal that stalls"),
            _ = navigate(addr, path) => {}
        }
    }
}
