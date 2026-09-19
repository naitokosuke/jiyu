//! Forwarding requests to dev servers.
//!
//! Bodies are streamed, never buffered, so Server-Sent Events and chunked
//! responses reach the browser as the dev server writes them. Upgrades
//! (WebSocket for HMR) are relayed byte for byte after both sides switch
//! protocols.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode, Uri, Version};
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto;
use jiyu_core::server::Scheme;
use rustls::ServerConfig;
use rustls::server::ResolvesServerCert;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

use crate::routes::SharedRoutes;

pub type Body = BoxBody<Bytes, hyper::Error>;

/// Counts how many times a request passed through jiyu, to stop a dev
/// server whose own proxy sends requests back to jiyu (portless does the same).
const HOPS_HEADER: &str = "x-jiyu-hops";
const MAX_HOPS: u32 = 5;

/// Headers that describe one connection and must not be forwarded (RFC 9110).
const HOP_BY_HOP: &[&str] = &[
    "connection",
    "proxy-connection",
    "keep-alive",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// How long to wait for a dev server to accept a connection. On loopback a
/// healthy server accepts at once; without a limit, a port that is bound but
/// not listening would hold the request for the OS default (75 s on macOS).
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// How long a client may take to finish the TLS handshake.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

pub struct Proxy {
    routes: SharedRoutes,
    http: Client<HttpConnector, Incoming>,
    /// For dev servers that listen with HTTPS. Their certificates are not
    /// verified; see `jiyu_pki::loopback`.
    https: Client<HttpsConnector<HttpConnector>, Incoming>,
}

impl Proxy {
    pub fn new(routes: SharedRoutes) -> Self {
        Self::with_connect_timeout(routes, CONNECT_TIMEOUT)
    }

    pub fn with_connect_timeout(routes: SharedRoutes, timeout: Duration) -> Self {
        let mut connector = HttpConnector::new();
        connector.set_nodelay(true);
        connector.set_connect_timeout(Some(timeout));
        connector.enforce_http(false);
        let tls = hyper_rustls::HttpsConnectorBuilder::new()
            .with_tls_config(Arc::unwrap_or_clone(jiyu_pki::loopback::client_config()))
            .https_only()
            .enable_http1()
            .wrap_connector(connector.clone());
        let executor = TokioExecutor::new();
        Self {
            routes,
            http: Client::builder(executor.clone()).build(connector),
            https: Client::builder(executor).build(tls),
        }
    }
}

/// TLS settings for the proxy's HTTPS listeners: leaves from `resolver`,
/// HTTP/2 and HTTP/1.1 over ALPN.
///
/// Extended CONNECT (RFC 8441) is not offered, so browsers open WebSockets
/// on a separate HTTP/1.1 connection and one upgrade path is enough
/// (docs/design/README.md).
pub fn tls_config(resolver: Arc<dyn ResolvesServerCert>) -> Arc<ServerConfig> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("ring supports the default protocol versions")
        .with_no_client_auth()
        .with_cert_resolver(resolver);
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Arc::new(config)
}

/// What the handler knows about the connection a request came on.
#[derive(Clone)]
struct Conn {
    peer: SocketAddr,
    /// `http` or `https`, for `X-Forwarded-Proto`.
    scheme: &'static str,
    /// Server name from the TLS handshake.
    sni: Option<Arc<str>>,
}

/// Serves plain HTTP on `listener` until the task is dropped.
pub async fn serve(listener: TcpListener, proxy: Arc<Proxy>) {
    loop {
        let Some((stream, peer)) = accept(&listener).await else {
            continue;
        };
        let proxy = proxy.clone();
        tokio::spawn(serve_connection(
            stream,
            Conn {
                peer,
                scheme: "http",
                sni: None,
            },
            proxy,
        ));
    }
}

/// Serves HTTPS on `listener` until the task is dropped.
pub async fn serve_tls(listener: TcpListener, proxy: Arc<Proxy>, config: Arc<ServerConfig>) {
    let acceptor = TlsAcceptor::from(config);
    loop {
        let Some((stream, peer)) = accept(&listener).await else {
            continue;
        };
        let proxy = proxy.clone();
        let acceptor = acceptor.clone();
        tokio::spawn(async move {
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
            serve_connection(
                tls,
                Conn {
                    peer,
                    scheme: "https",
                    sni,
                },
                proxy,
            )
            .await;
        });
    }
}

async fn accept(listener: &TcpListener) -> Option<(tokio::net::TcpStream, SocketAddr)> {
    match listener.accept().await {
        Ok((stream, peer)) => {
            let _ = stream.set_nodelay(true);
            Some((stream, peer))
        }
        Err(err) => {
            tracing::warn!(%err, "accepting a connection failed");
            None
        }
    }
}

async fn serve_connection(
    io: impl AsyncRead + AsyncWrite + Send + Unpin + 'static,
    conn: Conn,
    proxy: Arc<Proxy>,
) {
    let peer = conn.peer;
    let service = service_fn(move |req| handle(proxy.clone(), req, conn.clone()));
    let builder = auto::Builder::new(TokioExecutor::new());
    if let Err(err) = builder
        .serve_connection_with_upgrades(TokioIo::new(io), service)
        .await
    {
        tracing::debug!(%err, %peer, "connection ended with an error");
    }
}

async fn handle(
    proxy: Arc<Proxy>,
    mut req: Request<Incoming>,
    conn: Conn,
) -> Result<Response<Body>, Infallible> {
    let Some(host) = request_host(&req) else {
        return Ok(text(StatusCode::BAD_REQUEST, "The request has no Host header.\n"));
    };
    // A connection is for the name it was opened with. Browsers reuse HTTP/2
    // connections across names that share a certificate; jiyu's certificates
    // name exactly one host, so a mismatch means the client must reconnect.
    if let Some(sni) = &conn.sni
        && **sni != host
    {
        return Ok(text(
            StatusCode::MISDIRECTED_REQUEST,
            "This connection is for another name.\n",
        ));
    }

    let hops = hops(req.headers());
    if hops >= MAX_HOPS {
        let body = format!(
            "This request has passed through jiyu {hops} times.\n\
             A dev server is probably proxying requests back to jiyu without rewriting the Host header.\n"
        );
        return Ok(text(StatusCode::LOOP_DETECTED, &body));
    }

    let Some(upstream) = proxy.routes.load().get(&host) else {
        return Ok(text(
            StatusCode::NOT_FOUND,
            &format!("No dev server is assigned to {host}.\n"),
        ));
    };

    let upgrade = wants_upgrade(req.headers());
    let client_upgrade = upgrade.then(|| hyper::upgrade::on(&mut req));

    let (mut parts, body) = req.into_parts();
    // HTTP/2 carries the name in the URI rather than in Host.
    let authority = parts.headers.get(header::HOST).cloned().or_else(|| {
        parts
            .uri
            .authority()
            .and_then(|a| HeaderValue::try_from(a.as_str()).ok())
    });
    strip_hop_by_hop(&mut parts.headers, upgrade);
    let scheme = match upstream.scheme {
        Scheme::Http => "http",
        Scheme::Https => "https",
    };
    let path = parts.uri.path_and_query().map(|p| p.as_str()).unwrap_or("/");
    parts.uri = Uri::try_from(format!("{scheme}://{}{path}", upstream.addr))
        .expect("an address and a path form a URI");
    // Dev servers speak HTTP/1.1 to jiyu whatever the browser used.
    parts.version = Version::HTTP_11;
    if let Some(authority) = authority {
        // The dev server sees the name the browser used (ADR 0014).
        parts.headers.insert(header::HOST, authority.clone());
        parts.headers.insert("x-forwarded-host", authority);
    }
    parts
        .headers
        .insert("x-forwarded-proto", HeaderValue::from_static(conn.scheme));
    append_forwarded_for(&mut parts.headers, conn.peer);
    parts.headers.insert(HOPS_HEADER, HeaderValue::from(hops + 1));

    let request = Request::from_parts(parts, body);
    let result = match upstream.scheme {
        Scheme::Http => proxy.http.request(request).await,
        Scheme::Https => proxy.https.request(request).await,
    };
    let mut res = match result {
        Ok(res) => res,
        Err(err) => {
            tracing::debug!(%host, %err, "forwarding failed");
            let body = format!("The dev server for {host} is not answering.\n");
            return Ok(text(StatusCode::BAD_GATEWAY, &body));
        }
    };

    if res.status() == StatusCode::SWITCHING_PROTOCOLS
        && let Some(client_upgrade) = client_upgrade
    {
        let upstream_upgrade = hyper::upgrade::on(&mut res);
        tokio::spawn(async move {
            match tokio::try_join!(client_upgrade, upstream_upgrade) {
                Ok((client, upstream)) => {
                    let mut client = TokioIo::new(client);
                    let mut upstream = TokioIo::new(upstream);
                    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
                }
                Err(err) => tracing::debug!(%err, "upgrading the connection failed"),
            }
        });
        let (parts, _) = res.into_parts();
        return Ok(Response::from_parts(parts, empty()));
    }

    strip_hop_by_hop(res.headers_mut(), false);
    Ok(res.map(BodyExt::boxed))
}

/// The host name the request was sent to, lowercased, without a port or a
/// trailing dot. HTTP/1.1 carries it in `Host`, HTTP/2 in the URI.
fn request_host<B>(req: &Request<B>) -> Option<String> {
    let raw = match req.headers().get(header::HOST) {
        Some(value) => value.to_str().ok()?.to_owned(),
        None => req.uri().host()?.to_owned(),
    };
    let without_port = if raw.starts_with('[') {
        raw.split_inclusive(']').next().unwrap_or(&raw)
    } else {
        raw.split(':').next().unwrap_or(&raw)
    };
    let host = without_port.trim_end_matches('.').to_ascii_lowercase();
    (!host.is_empty()).then_some(host)
}

fn hops(headers: &HeaderMap) -> u32 {
    headers
        .get(HOPS_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

fn wants_upgrade(headers: &HeaderMap) -> bool {
    headers.contains_key(header::UPGRADE)
        && connection_tokens(headers).any(|t| t.eq_ignore_ascii_case("upgrade"))
}

fn connection_tokens(headers: &HeaderMap) -> impl Iterator<Item = &str> {
    headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
}

/// Removes hop-by-hop headers, including any named in `Connection`. For an
/// upgrade, `Connection: upgrade` and `Upgrade` are kept, since they are
/// what asks the dev server to switch protocols.
fn strip_hop_by_hop(headers: &mut HeaderMap, keep_upgrade: bool) {
    let named: Vec<HeaderName> = connection_tokens(headers)
        .filter_map(|t| HeaderName::try_from(t).ok())
        .collect();
    let upgrade = headers.get(header::UPGRADE).cloned();
    for name in named {
        headers.remove(name);
    }
    for name in HOP_BY_HOP {
        headers.remove(*name);
    }
    if keep_upgrade && let Some(upgrade) = upgrade {
        headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
        headers.insert(header::UPGRADE, upgrade);
    }
}

fn append_forwarded_for(headers: &mut HeaderMap, peer: SocketAddr) {
    let ip = peer.ip().to_string();
    let value = match headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
        Some(prior) => format!("{prior}, {ip}"),
        None => ip,
    };
    if let Ok(value) = HeaderValue::try_from(value) {
        headers.insert("x-forwarded-for", value);
    }
}

fn text(status: StatusCode, body: &str) -> Response<Body> {
    let mut res = Response::new(
        Full::new(Bytes::from(body.to_owned()))
            .map_err(|never| match never {})
            .boxed(),
    );
    *res.status_mut() = status;
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    res
}

fn empty() -> Body {
    Full::new(Bytes::new()).map_err(|never| match never {}).boxed()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_host(host: &str) -> Request<()> {
        Request::builder().header(header::HOST, host).body(()).unwrap()
    }

    #[test]
    fn host_is_lowercased_without_port_or_trailing_dot() {
        assert_eq!(
            request_host(&with_host("Main.Shop.localhost:8480")).as_deref(),
            Some("main.shop.localhost")
        );
        assert_eq!(
            request_host(&with_host("main.shop.localhost.")).as_deref(),
            Some("main.shop.localhost")
        );
        assert_eq!(request_host(&with_host("[::1]:8480")).as_deref(), Some("[::1]"));
    }

    #[test]
    fn http2_requests_carry_the_host_in_the_uri() {
        let req = Request::builder()
            .uri("https://main.shop.localhost/x")
            .body(())
            .unwrap();
        assert_eq!(request_host(&req).as_deref(), Some("main.shop.localhost"));
    }

    #[test]
    fn hop_by_hop_headers_are_removed_including_those_named_in_connection() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONNECTION,
            HeaderValue::from_static("keep-alive, x-secret"),
        );
        headers.insert("x-secret", HeaderValue::from_static("1"));
        headers.insert("keep-alive", HeaderValue::from_static("timeout=5"));
        headers.insert(header::ACCEPT, HeaderValue::from_static("*/*"));
        strip_hop_by_hop(&mut headers, false);
        assert_eq!(headers.len(), 1);
        assert!(headers.contains_key(header::ACCEPT));
    }

    #[test]
    fn upgrade_headers_survive_for_an_upgrade() {
        let mut headers = HeaderMap::new();
        headers.insert(header::CONNECTION, HeaderValue::from_static("Upgrade"));
        headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
        assert!(wants_upgrade(&headers));
        strip_hop_by_hop(&mut headers, true);
        assert_eq!(headers[header::UPGRADE], "websocket");
        assert_eq!(headers[header::CONNECTION], "upgrade");
    }
}
