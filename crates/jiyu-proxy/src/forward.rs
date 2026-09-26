//! Forwarding requests to dev servers.
//!
//! Bodies are streamed, so Server-Sent Events and chunked responses reach
//! the browser as the dev server writes them. The one exception is a small
//! 403 or 400 answering a page navigation, read whole to recognize a host
//! check rejection (see `compat`). Upgrades
//! (WebSocket for HMR) are relayed byte for byte after both sides switch
//! protocols; one that never switches is noted rather than read, because
//! its body reaches no one.

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full, StreamBody};

use hyper::body::{Body as _, Bytes, Frame, Incoming};
use hyper::header::{self, HeaderMap, HeaderName, HeaderValue};
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode, Uri, Version};
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto;
use jiyu_core::proxy as decide;
use jiyu_core::rewrite::Rewrites;
use jiyu_core::server::{Scheme, Upstream};
use rustls::ServerConfig;
use rustls::server::ResolvesServerCert;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_stream::StreamExt as _;

use crate::compat;
use crate::guide::{self, Situation};
use crate::routes::{Route, SharedRoutes};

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

/// How long a request waits for a dev server that stopped answering to come
/// back, before the browser gets the guide page. A dev server restarting
/// after a save is usually back well within this, so the browser never sees
/// the guide page; detection itself takes up to about 1.5 s to notice.
pub const RESTART_GRACE: Duration = Duration::from_secs(5);

/// How long a refusal stands for, and how often the address is tried again
/// while it does. A dev server that is restarting is usually back within
/// this, and trying a loopback port that nothing listens on costs a
/// refusal in well under a millisecond.
const SUSPECT_FOR: Duration = Duration::from_secs(2);
const RETRY_AFTER_REFUSAL: Duration = Duration::from_millis(100);

/// A dev server that refused a connection, and what jiyu knew at the time.
struct Suspect {
    /// The address that refused. Another address is another server.
    addr: SocketAddr,
    /// The routes as they stood, so that anything detection publishes
    /// afterwards is taken as the newer word.
    version: u64,
    at: std::time::Instant,
}

#[derive(Clone, Copy, Debug)]
pub struct Timeouts {
    pub connect: Duration,
    pub restart_grace: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            connect: CONNECT_TIMEOUT,
            restart_grace: RESTART_GRACE,
        }
    }
}

pub struct Proxy {
    routes: SharedRoutes,
    http: Client<HttpConnector, Body>,
    /// For dev servers that listen with HTTPS. Their certificates are not
    /// verified; see `jiyu_pki::loopback`.
    https: Client<HttpsConnector<HttpConnector>, Body>,
    restart_grace: Duration,
    /// Names whose dev server refused a connection just now.
    suspects: Mutex<HashMap<String, Suspect>>,
    /// Names whose dev server turned them away at its host check, for
    /// whoever asks the daemon rather than opening the URL (#104).
    rejections: Arc<compat::Rejections>,
    /// Names whose dev server refused a WebSocket handshake for them,
    /// which nobody learns of from the browser (#129).
    refusals: Arc<compat::Refusals>,
    /// What each project's requests present to their upstream. Replaced
    /// whole when the settings change, and read without locking.
    rewrites: arc_swap::ArcSwap<Rewrites>,
    /// Whether *every* request a rewrite changed is written to the log,
    /// rather than the first of each shape (requirements: 設定と可視化).
    /// Off until the settings turn it on.
    log_rewrites: AtomicBool,
    /// Whether every request the proxy carried is written to the log,
    /// rather than only the ones that did not work (requirements: 観測性).
    /// Off until the settings turn it on.
    log_requests: AtomicBool,
    /// The rewrites already written about, so that the line saying a
    /// rewrite is in effect costs one line and not one per stylesheet.
    announced: Mutex<HashSet<Shape>>,
}

/// How many shapes of rewrite are remembered as already written about.
///
/// The set holds one entry per name and pair of origins, so a project with
/// a rewrite contributes one or two and a machine running fifty dev servers
/// (requirements: 規模) cannot reach this. Past it the set is emptied
/// rather than grown: a few lines written twice is a better answer than a
/// set that keeps every name a browser ever asked for.
const MAX_SHAPES: usize = 256;

impl Proxy {
    pub fn new(routes: SharedRoutes) -> Self {
        Self::with_timeouts(routes, Timeouts::default())
    }

    pub fn with_timeouts(routes: SharedRoutes, timeouts: Timeouts) -> Self {
        let mut connector = HttpConnector::new();
        connector.set_nodelay(true);
        connector.set_connect_timeout(Some(timeouts.connect));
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
            restart_grace: timeouts.restart_grace,
            suspects: Mutex::new(HashMap::new()),
            rejections: Arc::new(compat::Rejections::default()),
            refusals: Arc::new(compat::Refusals::default()),
            rewrites: arc_swap::ArcSwap::from_pointee(Rewrites::default()),
            log_rewrites: AtomicBool::new(false),
            log_requests: AtomicBool::new(false),
            announced: Mutex::new(HashSet::new()),
        }
    }

    /// Takes the origins projects present to their upstream from the
    /// settings. Called again whenever the settings change.
    pub fn set_rewrites(&self, rewrites: Rewrites) {
        self.rewrites.store(Arc::new(rewrites));
        // What was written about the rewrites that stood before says
        // nothing about these, so the new ones announce themselves on the
        // first request each of them changes.
        self.announced
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    /// Turns the line-per-request log of rewritten requests on or off.
    /// Called again whenever the settings change, so the user sees the next
    /// request without restarting the daemon.
    pub fn set_log_rewrites(&self, on: bool) {
        self.log_rewrites.store(on, Ordering::Relaxed);
    }

    /// Turns the line-per-request log of everything the proxy carries on or
    /// off, the same way.
    pub fn set_log_requests(&self, on: bool) {
        self.log_requests.store(on, Ordering::Relaxed);
    }

    /// What dev servers have turned away, for the control API to put beside
    /// the servers it lists (#104).
    ///
    /// The proxy holds this rather than reporting it to the core, because
    /// it is the proxy that sees both halves: the rejection, and the
    /// request that ends it. Reporting would mean the same knowledge in two
    /// places, and a message for every request that got through.
    #[must_use]
    pub fn rejections(&self) -> Arc<compat::Rejections> {
        Arc::clone(&self.rejections)
    }

    /// What dev servers refused a WebSocket handshake for, for the control
    /// API to put beside the servers it lists (#129).
    #[must_use]
    pub fn refusals(&self) -> Arc<compat::Refusals> {
        Arc::clone(&self.refusals)
    }

    fn mark_rejected(&self, host: &str, rejection: compat::Rejection, pid: u32) {
        let turned = compat::Turned { rejection, pid };
        self.rejections
            .note(host, turned, self.routes.load().running_hosts());
    }

    /// An answer the host check would not have given says the name gets
    /// through now, whatever it did before.
    fn mark_accepted(&self, host: &str) {
        self.rejections.forget(host);
    }

    fn mark_upgrade_refused(&self, host: &str, status: StatusCode, pid: u32) {
        let refused = compat::RefusedUpgrade {
            status: status.as_u16(),
            pid,
        };
        self.refusals
            .note(host, refused, self.routes.load().running_hosts());
    }

    /// A handshake that became a `101` is the only answer that says the
    /// origin check lets this name through. An ordinary request getting an
    /// ordinary answer says nothing about it: the two checks are separate
    /// settings, and fixing the one in front of the pages leaves the
    /// WebSocket exactly as it was (#129).
    fn mark_upgrade_accepted(&self, host: &str) {
        self.refusals.forget(host);
    }

    fn current_server(&self, host: &str) -> Option<(Upstream, u32)> {
        self.routes.load().running(host)
    }

    /// Whether `origin` is a name jiyu itself serves, running or stopped.
    ///
    /// An origin jiyu does not serve belongs to someone else, however much
    /// it looks like a local name.
    fn serves(&self, origin: &str) -> bool {
        decide::origin_host(origin).is_some_and(|host| self.routes.load().get(&host).is_some())
    }

    /// Whether the address behind `host` refused a connection just now and
    /// nothing has happened since that would suggest otherwise.
    ///
    /// The suspicion ends by itself: on a route jiyu publishes afterwards,
    /// on a different address, or after [`SUSPECT_FOR`]. A dev server that
    /// closes its listener and opens it again keeps its process and its
    /// port, so tying this to the process would leave the name refused for
    /// as long as that server ran.
    fn is_suspect(&self, host: &str, addr: SocketAddr) -> bool {
        let mut suspects = self
            .suspects
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(suspect) = suspects.get(host) else {
            return false;
        };
        let stale = suspect.addr != addr
            || suspect.version != self.routes.version()
            || suspect.at.elapsed() >= SUSPECT_FOR;
        if stale {
            suspects.remove(host);
        }
        !stale
    }

    fn mark_suspect(&self, host: &str, addr: SocketAddr) {
        let suspect = Suspect {
            addr,
            version: self.routes.version(),
            at: std::time::Instant::now(),
        };
        let mut suspects = self
            .suspects
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // Names nobody asks about again would otherwise stay for the life
        // of the daemon.
        suspects.retain(|_, held| held.at.elapsed() < SUSPECT_FOR);
        suspects.insert(host.to_owned(), suspect);
    }

    /// A request that got through says more than the refusal before it.
    fn clear_suspect(&self, host: &str) {
        self.suspects
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(host);
    }

    /// Waits for the dev server on `host` to be worth trying again: a route
    /// to another address, or the end of the pause after a refusal.
    ///
    /// `None` only when the name has no running server at all. Waiting ends
    /// in trying: refusing without a connection is what kept a name down
    /// for as long as its server lived.
    async fn wait_for_server(&self, host: &str, refused: SocketAddr) -> Option<(Upstream, u32)> {
        let mut changes = self.routes.subscribe();
        let deadline = tokio::time::Instant::now() + self.restart_grace;
        loop {
            let current = self.current_server(host)?;
            if current.0.addr != refused || !self.is_suspect(host, refused) {
                return Some(current);
            }
            if tokio::time::Instant::now() >= deadline {
                return Some(current);
            }
            tokio::select! {
                changed = changes.changed() => if changed.is_err() { return Some(current) },
                () = tokio::time::sleep(RETRY_AFTER_REFUSAL) => {}
            }
        }
    }

    async fn send(
        &self,
        request: Request<Body>,
    ) -> Result<Response<Incoming>, hyper_util::client::legacy::Error> {
        if request.uri().scheme_str() == Some("https") {
            self.https.request(request).await
        } else {
            self.http.request(request).await
        }
    }

    /// What the browser gets when the dev server cannot be reached: the
    /// guide page for a page navigation, a short status for anything else.
    fn unavailable(&self, host: &str, situation: Situation, navigation: bool) -> Response<Body> {
        if navigation {
            return guide::page(host, situation, self.routes.load().running_hosts());
        }
        match situation {
            Situation::Unassigned => text(
                StatusCode::NOT_FOUND,
                &format!("No dev server has the name {host}.\n"),
            ),
            Situation::Stopped => text(
                StatusCode::SERVICE_UNAVAILABLE,
                &format!("The dev server for {host} is not running.\n"),
            ),
            Situation::NotAnswering => text(
                StatusCode::BAD_GATEWAY,
                &format!("The dev server for {host} is not answering.\n"),
            ),
        }
    }
}

/// Answers the paths jiyu reserves on every name.
fn reserved(proxy: &Proxy, req: &Request<Incoming>, host: String) -> Response<Body> {
    if guide::is_cross_site(req.headers()) {
        return text(
            StatusCode::FORBIDDEN,
            "Requests from other sites are not allowed here.\n",
        );
    }
    if req.uri().path() == guide::EVENTS_PATH && req.method() == Method::GET {
        return guide::events(proxy.routes.clone(), host);
    }
    text(StatusCode::NOT_FOUND, "Not found.\n")
}

/// The parts of a forwarded request that do not depend on which dev server
/// it goes to, so it can be sent again after a restart.
struct Template {
    method: Method,
    path: String,
    headers: HeaderMap,
}

impl Template {
    fn new(mut parts: hyper::http::request::Parts, upgrade: bool, conn: &Conn, hops: u32) -> Self {
        // HTTP/2 carries the name in the URI rather than in Host.
        let authority = parts.headers.get(header::HOST).cloned().or_else(|| {
            parts
                .uri
                .authority()
                .and_then(|a| HeaderValue::try_from(a.as_str()).ok())
        });
        strip_hop_by_hop(&mut parts.headers, upgrade);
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
        let path = parts
            .uri
            .path_and_query()
            .map_or("/", hyper::http::uri::PathAndQuery::as_str)
            .to_owned();
        Self {
            method: parts.method,
            path,
            headers: parts.headers,
        }
    }

    fn request(&self, upstream: Upstream, body: Body) -> Request<Body> {
        let scheme = match upstream.scheme {
            Scheme::Http => "http",
            Scheme::Https => "https",
        };
        let uri = Uri::try_from(format!("{scheme}://{}{}", upstream.addr, self.path))
            .expect("an address and a path form a URI");
        let mut request = Request::new(body);
        *request.method_mut() = self.method.clone();
        *request.uri_mut() = uri;
        // Dev servers speak HTTP/1.1 to jiyu whatever the browser used.
        *request.version_mut() = Version::HTTP_11;
        *request.headers_mut() = self.headers.clone();
        request
    }
}

/// TLS settings for the proxy's HTTPS listeners: leaves from `resolver`,
/// HTTP/2 and HTTP/1.1 over ALPN.
///
/// Extended CONNECT (RFC 8441) is not offered, so browsers open `WebSockets`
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

/// Answers every request on `listener` (port 80) with a redirect to the same
/// name and path over HTTPS, without a port (requirements: 使用ポート).
///
/// 307 keeps the method and is not cached, so nothing lingers in the
/// browser if jiyu is removed and something else takes port 80.
pub async fn serve_redirect(listener: TcpListener) {
    loop {
        let Some((stream, peer)) = accept(&listener).await else {
            continue;
        };
        tokio::spawn(async move {
            let service =
                service_fn(
                    |req: Request<Incoming>| async move { Ok::<_, Infallible>(redirect_to_https(&req)) },
                );
            let builder = auto::Builder::new(TokioExecutor::new());
            if let Err(err) = builder.serve_connection(TokioIo::new(stream), service).await {
                tracing::debug!(%err, %peer, "connection ended with an error");
            }
        });
    }
}

fn redirect_to_https<B>(req: &Request<B>) -> Response<Body> {
    let Some(host) = request_host(req) else {
        return text(StatusCode::BAD_REQUEST, "The request has no Host header.\n");
    };
    let path = req
        .uri()
        .path_and_query()
        .map_or("/", hyper::http::uri::PathAndQuery::as_str);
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

/// Carries one request and writes the line that says what became of it
/// (requirements: 観測性).
///
/// The line is written here rather than at each of the dozen places a
/// request can end, so that none of them can be the one that says nothing.
/// What it costs every request, whether or not anything is written, is one
/// `Instant::now`, the method, and the path: see
/// `carrying_a_request_and_logging_it_stays_within_the_budget`.
async fn handle(proxy: Arc<Proxy>, req: Request<Incoming>, conn: Conn) -> Result<Response<Body>, Infallible> {
    let started = Instant::now();
    let asked = Asked::of(&req);
    let Some(host) = request_host(&req) else {
        // Written whatever the settings say, and with no name to file it
        // under: a request that names no host is one nothing else in jiyu
        // will ever mention.
        let res = text(StatusCode::BAD_REQUEST, "The request has no Host header.\n");
        tracing::info!(host = "(none)", ms = %Millis(started.elapsed()), "{asked} -> 400 from jiyu");
        return Ok(res);
    };
    let mut carried = None;
    let res = forward(&proxy, req, conn, &host, &mut carried).await;
    let outcome = Outcome {
        carried,
        answered: res.status(),
    };
    if outcome.notable() || proxy.log_requests.load(Ordering::Relaxed) {
        // An upgraded connection is timed to its `101` and not to the
        // minutes of HMR traffic that follow it, and a streamed answer to
        // its headers: what is measured is the same thing the requirement
        // is about, the round trip the browser waited for (応答性).
        tracing::info!(%host, ms = %Millis(started.elapsed()), "{asked} -> {outcome}");
    }
    Ok(res)
}

/// Answers one request, and reports through `carried` what the dev server
/// itself answered, when the request reached one at all. Everything the
/// caller needs for its line is that and the answer, so none of the ways
/// out of here has to remember to say anything.
async fn forward(
    proxy: &Proxy,
    mut req: Request<Incoming>,
    conn: Conn,
    host: &str,
    carried: &mut Option<Carried>,
) -> Response<Body> {
    // A connection is for the name it was opened with. Browsers reuse HTTP/2
    // connections across names that share a certificate; jiyu's certificates
    // name exactly one host, so a mismatch means the client must reconnect.
    if let Some(sni) = &conn.sni
        && **sni != *host
    {
        return text(
            StatusCode::MISDIRECTED_REQUEST,
            "This connection is for another name.\n",
        );
    }

    let hops = hops(req.headers());
    if hops >= MAX_HOPS {
        let body = format!(
            "This request has passed through jiyu {hops} times.\n\
             A dev server is probably proxying requests back to jiyu without rewriting the Host header.\n"
        );
        return text(StatusCode::LOOP_DETECTED, &body);
    }

    if req.uri().path().starts_with(guide::RESERVED_PREFIX) {
        return reserved(proxy, &req, host.to_owned());
    }

    let navigation = guide::is_navigation(req.headers());
    let Some((mut upstream, mut pid)) = proxy.current_server(host) else {
        let situation = match proxy.routes.load().get(host) {
            Some(Route::Stopped) => Situation::Stopped,
            _ => Situation::Unassigned,
        };
        return proxy.unavailable(host, situation, navigation);
    };
    // Just after a refusal, wait a moment rather than pile more requests on
    // an address that is not answering: a page asks for dozens of things at
    // once, and a dev server restarting after a save is back in a moment.
    if proxy.is_suspect(host, upstream.addr) {
        match proxy.wait_for_server(host, upstream.addr).await {
            Some((server, server_pid)) => {
                upstream = server;
                pid = server_pid;
            }
            None => return proxy.unavailable(host, Situation::NotAnswering, navigation),
        }
    }

    let upgrade = wants_upgrade(req.headers());
    let origin = req.headers().get(header::ORIGIN).cloned();
    // What the browser really sent, to put back in the answer. Only a real
    // `Origin`: there is nothing to reflect to a browser that sent none.
    // The WebSocket upgrade that carries a dev server's own reload channel
    // is left alone entirely.
    let browser_origin = (!upgrade).then(|| origin.clone()).flatten();
    // Which rewrite this request gets, if any. Held against the `Origin`
    // when the request carries one and the `Referer` when it does not: a
    // stylesheet, a font, an image, a plain script or an ordinary
    // navigation sends only the latter, and those are exactly the requests
    // an API that allow-lists by `Referer` sees. A request carrying
    // neither — curl, server-to-server — passes through as it is.
    let rewrite = (!upgrade)
        .then(|| {
            let rewrites = proxy.rewrites.load();
            let rewrite = rewrites.for_host(host)?;
            let provenance = decide::provenance(
                browser_origin.as_ref().and_then(|v| v.to_str().ok()),
                req.headers().get(header::REFERER).and_then(|v| v.to_str().ok()),
            )?;
            // Only for a page jiyu itself serves. Any site on the web can
            // reach these names — they resolve to loopback and their
            // certificates are trusted — so presenting the origin an API
            // expects, for a request from somewhere else, would hand that
            // site the answer with the user's cookies in it. A whole
            // `Referer` goes to `serves` as it stands: it trims the path
            // off what it is given.
            proxy.serves(provenance).then(|| rewrite.clone())
        })
        .flatten();
    let client_upgrade = upgrade.then(|| hyper::upgrade::on(&mut req));
    // Only a request without a body can be sent again after a failed
    // connection; a body is consumed by the first attempt.
    let retryable = req.body().is_end_stream();
    let (mut parts, body) = req.into_parts();
    if let Some(rewrite) = &rewrite {
        // What the browser sent, as text: the core decides what to present
        // from that and hands back the values with the record of what
        // changed, which is the only way to get at them
        // (`jiyu_core::proxy::Presented`). Every request no rewrite
        // applies to — which is most of them — does not get this far.
        let text = |name: HeaderName| parts.headers.get(name).and_then(|v| v.to_str().ok());
        let presented = decide::present(rewrite, text(header::ORIGIN), text(header::REFERER));
        if let Some(presented) = presented {
            let record = presented.apply(|which, value| {
                let name = match which {
                    decide::Header::Origin => header::ORIGIN,
                    decide::Header::Referer => header::REFERER,
                };
                if let Ok(value) = HeaderValue::from_str(value) {
                    parts.headers.insert(name, value);
                }
            });
            proxy.note_rewrite(host, &record);
        }
    }
    let template = Template::new(parts, upgrade, &conn, hops);

    let mut result = proxy.send(template.request(upstream, body.boxed())).await;
    if retryable && matches!(&result, Err(err) if err.is_connect()) {
        // Most often the dev server is restarting after a file was saved.
        // It may come back where it was, with the same process, so the
        // same address is tried again rather than only another one.
        proxy.mark_suspect(host, upstream.addr);
        if let Some((next, next_pid)) = proxy.wait_for_server(host, upstream.addr).await {
            upstream = next;
            pid = next_pid;

            result = proxy.send(template.request(upstream, empty())).await;
        }
    }
    let mut res = match result {
        Ok(res) => res,
        Err(err) => {
            // Why it failed, beside the line `handle` writes for the
            // request itself: that one says the request was not carried,
            // this one says what hyper made of the attempt.
            tracing::debug!(%host, %err, "forwarding failed");
            if err.is_connect() {
                proxy.mark_suspect(host, upstream.addr);
            }
            return proxy.unavailable(host, Situation::NotAnswering, navigation);
        }
    };
    // What the dev server itself answered, which is what the request log
    // reports even where jiyu replaces the answer below: the guide page a
    // rejection becomes is jiyu's, the 403 behind it is the exchange.
    *carried = Some(Carried {
        port: upstream.addr.port(),
        status: res.status(),
    });
    // Whatever was thought of this address, it answers.
    proxy.clear_suspect(host);
    // And whatever it answers with, a status no host check rejects with is
    // proof that the name reaches it. That is the event a held rejection
    // ends on, and it arrives on the very next request the dev server
    // handles after the user adds the line the guide page shows (#104).
    if !might_be_rejection(&res) {
        proxy.mark_accepted(host);
    }

    // A WebSocket that is turned away leaves nothing behind: there is no
    // page to replace, and the browser is told only that the socket
    // closed. So the proxy notes the shape of it — which name, and what
    // came back instead of a `101` — and that is all `jiyu doctor` has to
    // go on (ADR 0014, #129).
    //
    // Only for a handshake a page jiyu serves opened. An `Origin` from
    // somewhere else is another site's socket, and one that is missing
    // altogether is a client no origin check would have been reading, so
    // neither says anything about jiyu's names.
    if upgrade {
        if res.status() == StatusCode::SWITCHING_PROTOCOLS {
            proxy.mark_upgrade_accepted(host);
        } else if compat::refuses_upgrade(res.status())
            && origin
                .as_ref()
                .and_then(|origin| origin.to_str().ok())
                .is_some_and(|origin| proxy.serves(origin))
        {
            tracing::info!(
                %host,
                status = res.status().as_u16(),
                "the dev server refused a WebSocket handshake for this name"
            );
            proxy.mark_upgrade_refused(host, res.status(), pid);
        }
    }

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
        return Response::from_parts(parts, empty());
    }

    strip_hop_by_hop(res.headers_mut(), false);
    // Only where the rewrite fired, and only to a browser that sent an
    // origin of its own: a `Referer`-only request has no origin waiting for
    // an answer.
    if rewrite.is_some()
        && let Some(origin) = &browser_origin
    {
        reflect_origin(res.headers_mut(), origin);
    }
    if navigation && might_be_rejection(&res) {
        let (parts, body) = res.into_parts();
        let bytes = match read_capped(body, compat::MAX_BODY).await {
            Ok(Read::Whole(bytes)) => bytes,
            // Longer than the cap, so the body is sent on as it comes —
            // but what was read of it is still looked at, because a
            // rejection names itself near the top of a page that can be
            // much longer than the message. Django's is the one that made
            // this necessary: with `DEBUG` on, which is the only setting
            // under which it mentions `ALLOWED_HOSTS` at all, the page it
            // answers with is its technical error page, and that came to
            // 74,501 bytes for the smallest project there is.
            Ok(Read::Streaming { prefix, body }) => {
                if let Some(rejection) = compat::detect(parts.status.as_u16(), &prefix) {
                    tracing::info!(%host, framework = rejection.framework, "the dev server's host check turned the name away");
                    proxy.mark_rejected(host, rejection, pid);
                    return guide::rejected(host, rejection);
                }
                return Response::from_parts(parts, body);
            }
            Err(err) => {
                tracing::debug!(%host, %err, "reading the response failed");
                return proxy.unavailable(host, Situation::NotAnswering, navigation);
            }
        };
        if let Some(rejection) = compat::detect(parts.status.as_u16(), &bytes) {
            tracing::info!(%host, framework = rejection.framework, "the dev server's host check turned the name away");
            proxy.mark_rejected(host, rejection, pid);
            return guide::rejected(host, rejection);
        }
        // A 403 or 400 the app answered itself, which means the request
        // reached the app rather than the host check in front of it.
        proxy.mark_accepted(host);
        return Response::from_parts(parts, Full::new(bytes).map_err(|never| match never {}).boxed());
    }
    res.map(BodyExt::boxed)
}

/// What a request asked for, as the log says it: the method and the path,
/// and no more.
///
/// The query is left out. It is where a login sends its `code` and `state`
/// back, where an API takes its key, and where a dev server puts a session
/// it has no cookie for — and this line lands in a file on disk that stays
/// there until it is rotated past. The path and the status are what say
/// which request went wrong, which is what the log is read for; the
/// browser's network panel still has the rest of the request that is on
/// screen. That a query was there is said, because a path logged without
/// one would otherwise read as the whole of what was asked for.
struct Asked {
    method: Method,
    path: String,
    query: bool,
}

impl Asked {
    fn of<B>(req: &Request<B>) -> Self {
        Self {
            method: req.method().clone(),
            path: req.uri().path().to_owned(),
            query: req.uri().query().is_some(),
        }
    }
}

impl std::fmt::Display for Asked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.method, self.path)?;
        if self.query {
            f.write_str("?…")?;
        }
        Ok(())
    }
}

/// What a dev server answered, and where from.
#[derive(Clone, Copy)]
struct Carried {
    port: u16,
    status: StatusCode,
}

/// What became of a request: the dev server's own answer, or the one jiyu
/// wrote in its place because the request reached no dev server.
struct Outcome {
    carried: Option<Carried>,
    answered: StatusCode,
}

impl Outcome {
    /// Whether this request is written whatever the settings say.
    ///
    /// The ones that did not work, which is every question the log is
    /// opened with: an API call refused after its `Origin` was replaced, a
    /// 404 the framework returned to jiyu's name, a request that reached no
    /// dev server at all. They are also rare enough to leave the file's
    /// size to the daemon's own lines — a page load that works writes
    /// nothing here — which is what lets the log still answer for a
    /// problem that started days ago (requirements: 観測性).
    fn notable(&self) -> bool {
        match self.carried {
            Some(carried) => carried.status.is_client_error() || carried.status.is_server_error(),
            None => true,
        }
    }
}

impl std::fmt::Display for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.carried {
            // The port, because the question behind a wrong answer is often
            // which dev server gave it: two worktrees of one project answer
            // for names that differ by a label, and `jiyu ls` says which
            // port each of them is.
            Some(carried) => write!(f, "{} from port {}", carried.status.as_u16(), carried.port),
            None => write!(f, "{} from jiyu", self.answered.as_u16()),
        }
    }
}

/// How long a request took, in milliseconds to a tenth: the proxy is
/// allowed 5 ms on top of the round trip (requirements: 応答性), so tenths
/// are the scale a reader is judging against, and a float printed in full
/// would bury the line's own numbers.
struct Millis(Duration);

impl std::fmt::Display for Millis {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:.1}", self.0.as_secs_f64() * 1000.0)
    }
}

/// Whether a response could be a host check rejection worth reading: a 403
/// or 400 small enough to hold. A streamed body is passed through untouched.
/// What came of reading an answer that may be a host check rejection.
enum Read {
    /// The whole body, which was within the cap.
    Whole(Bytes),
    /// More than the cap.
    Streaming {
        /// What was read before the cap was passed, so the caller can look
        /// for a rejection in it without holding the rest.
        prefix: Bytes,
        /// The same bytes again, followed by the rest as it comes, so
        /// nothing is lost if this turns out not to be a rejection.
        body: Body,
    },
}

/// Reads a body while it stays under `cap`, without holding a larger one
/// in memory or losing what was already read.
///
/// A body longer than the cap is handed on rather than buffered — the bytes
/// already read go first, then the rest of the stream — and the caller gets
/// those bytes as well, because a framework that turns a name away says so
/// at the top of a page whose length says nothing about the message.
async fn read_capped(body: Incoming, cap: usize) -> Result<Read, hyper::Error> {
    let mut stream = http_body_util::BodyStream::new(body);
    let mut frames: Vec<Frame<Bytes>> = Vec::new();
    let mut read = 0;
    while let Some(frame) = stream.next().await {
        let frame = frame?;
        read += frame.data_ref().map_or(0, Bytes::len);
        frames.push(frame);
        if read > cap {
            let mut prefix = Vec::with_capacity(read);
            for frame in &frames {
                if let Some(data) = frame.data_ref() {
                    prefix.extend_from_slice(data);
                }
            }
            let buffered = tokio_stream::iter(frames.into_iter().map(Ok));
            let body = StreamBody::new(buffered.chain(stream)).boxed();
            return Ok(Read::Streaming {
                prefix: Bytes::from(prefix),
                body,
            });
        }
    }
    let mut whole = Vec::with_capacity(read);
    for frame in frames {
        if let Some(data) = frame.data_ref() {
            whole.extend_from_slice(data);
        }
    }
    Ok(Read::Whole(Bytes::from(whole)))
}

/// Whether this answer is worth reading to see if it is a host check
/// turning the name away (ADR 0014).
///
/// The status is the whole of it. A `Content-Length` is not required: Node
/// sends `res.end(body)` as chunked unless the length is set by hand, which
/// is how the frameworks this is for answer. Requiring one meant the guide
/// page never appeared for them, while the tests — whose fake server always
/// sets a length — stayed green.
///
/// Nor is a length a reason to pass an answer over. A long one used to be,
/// which quietly ruled Django out: the page it turns a name away with is
/// its technical error page, tens of kilobytes of stylesheet, traceback and
/// settings around one line that names `ALLOWED_HOSTS`. Reading stops at
/// the cap either way, so length costs nothing to allow.
fn might_be_rejection<B>(res: &Response<B>) -> bool {
    compat::could_be_a_rejection(res.status().as_u16())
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

impl Proxy {
    /// Writes the one line that says this request was changed, with what
    /// the browser sent beside what the upstream was given (requirements:
    /// 設定と可視化, 観測性).
    ///
    /// The first request of each shape is written whatever the settings
    /// say, and `logs.rewrites` turns it into a line for every request.
    /// 設定と可視化 asks that a feature which makes a dev server behave
    /// unlike production be confirmable in `jiyu logs` 常に, and a setting
    /// nobody has heard of does not meet that. What made the line a
    /// setting was its volume — the rewrite fires for every stylesheet,
    /// font, image and navigation of a project that has one, and a line
    /// each fills the log in minutes — and a shape written once costs a
    /// line or two for as long as the rewrite stands. The setting is then
    /// for the other question: not whether the rewrite is in effect, but
    /// whether it reached one particular request.
    ///
    /// `info`, because the daemon runs under launchd with the default
    /// filter and no shell environment of the user's: `RUST_LOG` is not
    /// something they can set for it, so a `debug` line would be
    /// unreachable without editing the `LaunchAgent` by hand.
    ///
    /// Nothing is written when the rewrite left both headers as they were:
    /// a project may pin only the `Referer`, and then a request carrying
    /// only an `Origin` goes to the upstream exactly as the browser sent
    /// it. The line is about requests that were changed.
    ///
    /// The `Referer` is written whole, unlike the headers the request log
    /// never writes at all: it is the page the request came from, which is
    /// the answer the reader is here for, and the rewrite only fires for a
    /// page jiyu itself serves, so it is one of the user's own names.
    fn note_rewrite(&self, host: &str, record: &decide::Record) {
        let origin = Shown(&record.origin);
        let referer = Shown(&record.referer);
        // The cheap question first: with the setting on there is no shape
        // to work out, and with it off the work is a handful of short
        // strings for a request that was already having its headers
        // rewritten.
        if !self.log_rewrites.load(Ordering::Relaxed) && !self.first_of_its_shape(host, record) {
            return;
        }
        tracing::info!(
            %host,
            origin = %origin,
            referer = %referer,
            "a rewrite changed what this request shows the upstream"
        );
    }

    /// Whether this is the first request of its shape since the rewrites
    /// were last set, and records it as written about.
    fn first_of_its_shape(&self, host: &str, record: &decide::Record) -> bool {
        let origins = |outcome: &decide::Outcome| match outcome {
            decide::Outcome::NotSent => None,
            decide::Outcome::Kept(sent) => Some((origin_of(sent), origin_of(sent))),
            decide::Outcome::Changed { sent, presented } => Some((origin_of(sent), origin_of(presented))),
        };
        let shape = Shape {
            host: host.to_owned(),
            origin: origins(&record.origin),
            referer: origins(&record.referer),
        };
        let mut announced = self
            .announced
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if announced.len() >= MAX_SHAPES {
            announced.clear();
        }
        announced.insert(shape)
    }
}

/// One kind of change a rewrite makes, so that the line saying it is in
/// effect is written once rather than for every request of that kind.
///
/// The `Referer` counts by its origin and not by its whole value: it
/// carries the page the request came from, so a whole one would be a
/// different shape for every page of the site, and what differs between
/// them is not the rewrite.
#[derive(PartialEq, Eq, Hash)]
struct Shape {
    host: String,
    origin: Option<(String, String)>,
    referer: Option<(String, String)>,
}

/// Everything in a URL before its path, which is the part a rewrite is
/// about. What is not a URL — anything a browser would not have sent — is
/// its own shape, as it stands.
fn origin_of(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let authority = rest.split('/').next().unwrap_or(rest);
            format!("{scheme}://{authority}")
        }
        None => url.to_owned(),
    }
}

/// One header's outcome in the line that says a rewrite fired, so that a
/// request where only one of the two changed reads as such, and a header
/// the browser never sent reads as that rather than as one left alone.
struct Shown<'a>(&'a decide::Outcome);

impl std::fmt::Display for Shown<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            decide::Outcome::NotSent => f.write_str("(not sent)"),
            decide::Outcome::Kept(sent) => write!(f, "{sent} (kept)"),
            decide::Outcome::Changed { sent, presented } => write!(f, "{sent} -> {presented}"),
        }
    }
}

/// Puts the browser's own origin back into the answer, so that the browser
/// accepts it although the upstream replied to another origin
/// (`jiyu_core::proxy::reflect`).
fn reflect_origin(headers: &mut HeaderMap, origin: &HeaderValue) {
    const ALLOW_ORIGIN: HeaderName = header::ACCESS_CONTROL_ALLOW_ORIGIN;
    let Ok(browser) = origin.to_str() else {
        return;
    };
    let vary: Vec<String> = headers
        .get_all(header::VARY)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::to_owned)
        .collect();
    let allows = headers.contains_key(ALLOW_ORIGIN);
    let Some(reflection) = decide::reflect(browser, allows, vary.iter().map(String::as_str)) else {
        return;
    };
    headers.insert(ALLOW_ORIGIN, origin.clone());
    if reflection.add_vary {
        headers.append(header::VARY, HeaderValue::from_static("Origin"));
    }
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
    guide::text(status, body)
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

    /// The line has to say which of the two headers was changed, and to
    /// what, for a reader who is asking why the upstream saw what it saw.
    #[test]
    fn a_changed_header_reads_as_before_and_after_and_an_unchanged_one_says_so() {
        let changed = decide::Outcome::Changed {
            sent: "https://main.shop.localhost".into(),
            presented: "http://localhost:1111".into(),
        };
        assert_eq!(
            Shown(&changed).to_string(),
            "https://main.shop.localhost -> http://localhost:1111"
        );
        // A rewrite that pins only one of the two leaves the other alone,
        // and the line says so rather than leaving a gap.
        let kept = decide::Outcome::Kept("https://main.shop.localhost".into());
        assert_eq!(Shown(&kept).to_string(), "https://main.shop.localhost (kept)");
        assert_eq!(Shown(&decide::Outcome::NotSent).to_string(), "(not sent)");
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
    fn upgrade_headers_survive_for_an_upgrade() {
        let mut headers = HeaderMap::new();
        headers.insert(header::CONNECTION, HeaderValue::from_static("Upgrade"));
        headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
        assert!(wants_upgrade(&headers));
        strip_hop_by_hop(&mut headers, true);
        assert_eq!(headers[header::UPGRADE], "websocket");
        assert_eq!(headers[header::CONNECTION], "upgrade");
    }

    /// What a rewrite presents to the upstream, and what the log line
    /// shows: everything before the path, and anything that is not a URL
    /// as it stands.
    #[test]
    fn an_origin_is_the_url_up_to_its_path() {
        assert_eq!(
            origin_of("https://main.shop.localhost/cart?x=1"),
            "https://main.shop.localhost"
        );
        assert_eq!(origin_of("http://localhost:1111"), "http://localhost:1111");
        assert_eq!(origin_of("http://localhost:1111/"), "http://localhost:1111");
        // `Origin: null`, and anything else a browser may send that is not
        // a URL, is carried as it is rather than turned into an empty one.
        assert_eq!(origin_of("null"), "null");
        assert_eq!(origin_of(""), "");
    }

    /// Both halves are required: a `Connection` naming something else, or
    /// an `Upgrade` nothing points at, is an ordinary request. Forwarding
    /// one as an upgrade would hand the connection over and never answer.
    #[test]
    fn an_upgrade_needs_both_headers_to_agree() {
        let headers = |pairs: &[(HeaderName, &str)]| {
            let mut headers = HeaderMap::new();
            for (name, value) in pairs {
                headers.append(name.clone(), HeaderValue::from_str(value).unwrap());
            }
            headers
        };

        assert!(wants_upgrade(&headers(&[
            (header::UPGRADE, "websocket"),
            (header::CONNECTION, "Upgrade"),
        ])));
        assert!(wants_upgrade(&headers(&[
            (header::UPGRADE, "websocket"),
            (header::CONNECTION, "keep-alive, Upgrade"),
        ])));
        assert!(!wants_upgrade(&headers(&[(header::UPGRADE, "websocket")])));
        assert!(!wants_upgrade(&headers(&[(header::CONNECTION, "Upgrade")])));
        assert!(!wants_upgrade(&headers(&[
            (header::UPGRADE, "websocket"),
            (header::CONNECTION, "keep-alive"),
        ])));
        assert!(!wants_upgrade(&HeaderMap::new()));
    }

    fn hub(host: &str, port: u16) -> (SharedRoutes, SocketAddr) {
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let routes: jiyu_core::routes::Routes = [(
            host.to_owned(),
            jiyu_core::routes::Route::Running {
                upstream: Upstream {
                    addr,
                    scheme: Scheme::Http,
                },
                pid: 1,
            },
        )]
        .into_iter()
        .collect();
        (crate::routes::shared(routes), addr)
    }

    /// A refused address is held against the name only while nothing has
    /// happened to suggest otherwise. Each of the three things that says
    /// otherwise ends it on its own, and a suspicion that outlived them
    /// would leave the name refused for as long as its server ran.
    #[test]
    fn a_refusal_is_held_against_one_address_under_one_snapshot() {
        let host = "main.shop.localhost";
        let (routes, addr) = hub(host, 5173);
        let proxy = Proxy::new(routes.clone());

        assert!(!proxy.is_suspect(host, addr), "nothing refused yet");
        proxy.mark_suspect(host, addr);
        assert!(proxy.is_suspect(host, addr));

        // Another address is another dev server, whatever this one did.
        let elsewhere = SocketAddr::from(([127, 0, 0, 1], 5174));
        assert!(!proxy.is_suspect(host, elsewhere));

        // A snapshot published since is news: the core has looked again.
        proxy.mark_suspect(host, addr);
        assert!(proxy.is_suspect(host, addr));
        routes.publish(routes.load().as_ref().clone());
        assert!(!proxy.is_suspect(host, addr));

        // A request that got through says more than the refusal before it.
        proxy.mark_suspect(host, addr);
        assert!(proxy.is_suspect(host, addr));
        proxy.clear_suspect(host);
        assert!(!proxy.is_suspect(host, addr));
    }

    /// Marking one name must not drop what is held against another: the
    /// sweep is there to bound the map, not to keep one entry at a time.
    #[test]
    fn marking_one_name_keeps_what_is_held_against_another() {
        let (routes, addr) = hub("main.shop.localhost", 5173);
        let proxy = Proxy::new(routes);
        let other = SocketAddr::from(([127, 0, 0, 1], 5174));

        proxy.mark_suspect("main.shop.localhost", addr);
        proxy.mark_suspect("api.shop.localhost", other);

        assert!(proxy.is_suspect("main.shop.localhost", addr));
        assert!(proxy.is_suspect("api.shop.localhost", other));
    }

    /// Waiting is for a name whose address refused just now. A name with
    /// nothing held against it is tried at once — waiting out the grace
    /// first would put it on every request to a healthy dev server.
    ///
    /// The clock is paused, so what is asserted is the time the wait asked
    /// for and not how long the test took.
    #[tokio::test(start_paused = true)]
    async fn a_name_with_no_refusal_against_it_is_tried_at_once() {
        let host = "main.shop.localhost";
        let (routes, addr) = hub(host, 5173);
        let proxy = Proxy::with_timeouts(
            routes,
            Timeouts {
                connect: Duration::from_millis(200),
                restart_grace: Duration::from_secs(5),
            },
        );

        let started = tokio::time::Instant::now();
        let found = proxy.wait_for_server(host, addr).await;
        assert_eq!(found.map(|(upstream, _)| upstream.addr), Some(addr));
        assert_eq!(started.elapsed(), Duration::ZERO, "nothing to wait for");

        // With the address held against it, the wait runs to the grace and
        // then tries anyway: refusing without a connection is what kept a
        // name down for as long as its server lived.
        proxy.mark_suspect(host, addr);
        let started = tokio::time::Instant::now();
        let found = proxy.wait_for_server(host, addr).await;
        assert_eq!(found.map(|(upstream, _)| upstream.addr), Some(addr));
        assert!(started.elapsed() >= Duration::from_secs(5));
    }
}
