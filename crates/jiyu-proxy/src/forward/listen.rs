use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use hyper::body::Incoming;
use hyper::header::{self, HeaderValue};
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use rustls::ServerConfig;
use rustls::server::ResolvesServerCert;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio_rustls::TlsAcceptor;

use super::authority::request_authority;
use super::body::{empty, text};
use super::headers::path_and_query;
use super::request::{asterisk_form, handle};
use super::{Body, Proxy};
use crate::accept::Patience;
use crate::limits::{Idle, Limits, Preface, Slots, accept, http1_builder, http2_builder, until_idle};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

pub fn tls_config(resolver: Arc<dyn ResolvesServerCert>) -> Arc<ServerConfig> {
    server_config(resolver, &[b"h2", b"http/1.1"])
}

pub(crate) fn server_config(resolver: Arc<dyn ResolvesServerCert>, alpn: &[&[u8]]) -> Arc<ServerConfig> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("aws-lc-rs supports the default protocol versions")
        .with_no_client_auth()
        .with_cert_resolver(resolver);
    config.alpn_protocols = alpn.iter().map(|protocol| protocol.to_vec()).collect();
    Arc::new(config)
}

#[derive(Clone)]
pub(super) struct Conn {
    pub(super) peer: SocketAddr,
    pub(super) port: u16,
    pub(super) scheme: &'static str,
    pub(super) sni: Option<Arc<str>>,
}

fn local_port(local: std::io::Result<SocketAddr>) -> u16 {
    local.map_or(0, |local| local.port())
}

pub async fn serve(listener: TcpListener, proxy: Arc<Proxy>) {
    let _pages = listener
        .local_addr()
        .ok()
        .map(|addr| PlainPages::new(Arc::clone(&proxy), addr.port()));
    let slots = Slots::new(&proxy.limits);
    let mut patience = Patience::default();
    loop {
        let (stream, peer) = accept(&listener, &slots, &mut patience).await;
        let proxy = proxy.clone();
        let port = local_port(stream.local_addr());
        tokio::spawn(serve_connection(
            stream,
            Conn {
                peer,
                port,
                scheme: "http",
                sni: None,
            },
            proxy,
            false,
        ));
    }
}

struct PlainPages {
    proxy: Arc<Proxy>,
    port: u16,
}

impl PlainPages {
    fn new(proxy: Arc<Proxy>, port: u16) -> Self {
        proxy
            .plain_pages
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(port);
        Self { proxy, port }
    }
}

impl Drop for PlainPages {
    fn drop(&mut self) {
        let mut ports = self
            .proxy
            .plain_pages
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(at) = ports.iter().position(|port| *port == self.port) {
            ports.swap_remove(at);
        }
    }
}

pub async fn serve_redirect(listener: TcpListener, limits: Limits) {
    answer_each(
        listener,
        limits,
        watch::channel(false).1,
        |_| true,
        |req| std::future::ready(redirect_to_https(&req)),
    )
    .await;
}

pub async fn serve_redirect_for(listener: TcpListener, proxy: Arc<Proxy>) {
    let limits = proxy.limits;
    let closed = proxy.closed();
    answer_each(
        listener,
        limits,
        closed,
        move |local| proxy.answers_on(local),
        |req| std::future::ready(redirect_to_https(&req)),
    )
    .await;
}

pub(super) async fn answer_each<F, A>(
    listener: TcpListener,
    limits: Limits,
    closed: watch::Receiver<bool>,
    admits: impl Fn(std::io::Result<SocketAddr>) -> bool,
    answer: F,
) where
    F: Fn(Request<Incoming>) -> A + Clone + Send + Sync + 'static,
    A: Future<Output = Response<Body>> + Send + 'static,
{
    let slots = Slots::new(&limits);
    let mut patience = Patience::default();
    loop {
        let (stream, peer) = accept(&listener, &slots, &mut patience).await;
        if !admits(stream.local_addr()) {
            tracing::debug!(%peer, "closed a connection to an address the names are not served on");
            continue;
        }
        let answer = answer.clone();
        let closed = closed.clone();
        tokio::spawn(until_closed(
            async move {
                let service = service_fn(move |req: Request<Incoming>| {
                    let res = answer(req);
                    async move { Ok::<_, Infallible>(res.await) }
                });
                if let Err(err) = http1_builder(&limits)
                    .serve_connection(TokioIo::new(stream), service)
                    .await
                {
                    tracing::debug!(%err, %peer, "connection ended with an error");
                }
            },
            closed,
        ));
    }
}

fn redirect_to_https<B>(req: &Request<B>) -> Response<Body> {
    let host = match request_authority(req) {
        Ok(authority) => authority.host,
        Err(body) => return text(StatusCode::BAD_REQUEST, body),
    };
    if let Some(res) = asterisk_form(req) {
        return res;
    }
    let path = path_and_query(req.uri());
    let Ok(location) = HeaderValue::try_from(format!("https://{host}{path}")) else {
        return text(
            StatusCode::BAD_REQUEST,
            "The request has an invalid Host header.\n",
        );
    };
    let mut res = Response::new(empty());
    *res.status_mut() = StatusCode::TEMPORARY_REDIRECT;
    res.headers_mut().insert(header::LOCATION, location);
    res
}

pub async fn serve_tls(listener: TcpListener, proxy: Arc<Proxy>, config: Arc<ServerConfig>) {
    let acceptor = TlsAcceptor::from(config);
    let slots = Slots::new(&proxy.limits);
    let mut patience = Patience::default();
    loop {
        let (stream, peer) = accept(&listener, &slots, &mut patience).await;
        if !proxy.answers_on(stream.local_addr()) {
            tracing::debug!(%peer, "closed a connection to an address the names are not served on");
            continue;
        }
        let proxy = proxy.clone();
        let acceptor = acceptor.clone();
        let port = local_port(stream.local_addr());
        let closed = proxy.closed();
        tokio::spawn(until_closed(
            async move {
                let tls = match tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
                    Ok(Ok(tls)) => tls,
                    Ok(Err(err)) => return tracing::debug!(%err, %peer, "TLS handshake failed"),
                    Err(_) => return tracing::debug!(%peer, "TLS handshake timed out"),
                };
                let sni = tls
                    .get_ref()
                    .1
                    .server_name()
                    .map(|name| Arc::from(name.to_ascii_lowercase()));
                let h2 = tls.get_ref().1.alpn_protocol() == Some(&b"h2"[..]);
                serve_connection(
                    tls,
                    Conn {
                        peer,
                        port,
                        scheme: "https",
                        sni,
                    },
                    proxy,
                    h2,
                )
                .await;
            },
            closed,
        ));
    }
}

pub(super) async fn until_closed(work: impl Future<Output = ()>, mut closed: watch::Receiver<bool>) {
    let closing = async move {
        if closed.wait_for(|closed| *closed).await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    tokio::select! {
        () = work => {}
        () = closing => {}
    }
}

async fn serve_connection(
    io: impl AsyncRead + AsyncWrite + Send + Unpin + 'static,
    conn: Conn,
    proxy: Arc<Proxy>,
    h2: bool,
) {
    let peer = conn.peer;
    let limits = proxy.limits;
    let served = if h2 {
        let idle = Idle::new();
        let tracker = idle.clone();
        let service = service_fn(move |req| {
            let busy = tracker.busy();
            let answer = handle(proxy.clone(), req, conn.clone());
            async move { answer.await.map(|res| busy.until_answered(res)) }
        });
        let connection =
            http2_builder(&limits).serve_connection(TokioIo::new(Preface::within(io, &limits)), service);
        until_idle(connection, &idle, limits.header_read).await
    } else {
        let service = service_fn(move |req| handle(proxy.clone(), req, conn.clone()));
        http1_builder(&limits)
            .serve_connection(TokioIo::new(io), service)
            .with_upgrades()
            .await
    };
    if let Err(err) = served {
        tracing::debug!(%err, %peer, "connection ended with an error");
    }
}

#[cfg(test)]
mod tests {
    use hyper::Method;

    use super::*;
    use crate::forward::hub;

    fn with_host(host: &str) -> Request<()> {
        Request::builder().header(header::HOST, host).body(()).unwrap()
    }

    #[test]
    fn plain_http_with_a_bad_host_is_refused_rather_than_redirected() {
        let res = redirect_to_https(&with_host("main.shop.localhost:1@evil.example"));
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
        assert!(!res.headers().contains_key(header::LOCATION));
    }

    #[test]
    fn the_asterisk_form_is_answered_without_a_redirect() {
        let asking = |method: Method| {
            Request::builder()
                .method(method)
                .uri("*")
                .header(header::HOST, "main.shop.localhost")
                .body(())
                .unwrap()
        };
        let res = redirect_to_https(&asking(Method::OPTIONS));
        assert_eq!(res.status(), StatusCode::OK);
        assert!(res.headers().get(header::LOCATION).is_none());
        assert_eq!(
            redirect_to_https(&asking(Method::GET)).status(),
            StatusCode::BAD_REQUEST
        );
        assert!(asterisk_form(&Request::get("/").body(()).unwrap()).is_none());
    }

    #[test]
    fn plain_http_is_sent_to_https_without_a_port() {
        let req = Request::builder()
            .uri("/cart?item=1")
            .header(header::HOST, "Main.Shop.localhost:80")
            .body(())
            .unwrap();
        let res = redirect_to_https(&req);
        assert_eq!(res.status(), StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(
            res.headers()[header::LOCATION],
            "https://main.shop.localhost/cart?item=1"
        );
    }

    #[test]
    fn a_plain_http_page_is_jiyus_only_while_jiyu_serves_pages_on_its_port() {
        let (routes, _) = hub("main.shop.localhost", 5173);
        let proxy = Arc::new(Proxy::new(routes));
        assert!(proxy.serves("https://main.shop.localhost"));
        assert!(proxy.serves("https://main.shop.localhost:8443"));
        assert!(!proxy.serves("https://other.shop.localhost"));
        assert!(!proxy.serves("http://main.shop.localhost:8480"));

        let first = PlainPages::new(Arc::clone(&proxy), 8480);
        let second = PlainPages::new(Arc::clone(&proxy), 8480);
        assert!(proxy.serves("http://main.shop.localhost:8480"));
        assert!(!proxy.serves("http://main.shop.localhost:9999"));
        assert!(!proxy.serves("http://main.shop.localhost"));
        drop(first);
        assert!(
            proxy.serves("http://main.shop.localhost:8480"),
            "the other listener on the port still serves"
        );
        drop(second);
        assert!(!proxy.serves("http://main.shop.localhost:8480"));
    }
}
