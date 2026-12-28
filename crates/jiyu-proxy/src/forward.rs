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
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use jiyu_core::proxy as decide;
use jiyu_core::rewrite::{ApprovedByHost, Rewrites};
use jiyu_core::server::{Scheme, Upstream};
use rustls::ServerConfig;
use rustls::server::ResolvesServerCert;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio_rustls::TlsAcceptor;
use tokio_stream::StreamExt as _;

use crate::accept::Patience;
use crate::compat;
use crate::guide::{self, Situation};
use crate::limits::{
    DevConnections, IDLE_DEV_CONNECTIONS_PER_HOST, Idle, Limits, Preface, Slots, accept, http1_builder,
    http2_builder, until_idle,
};
use crate::routes::{Route, SharedRoutes};

mod observed;
mod outside;
mod unified;

pub type Body = BoxBody<Bytes, hyper::Error>;

const HOPS_HEADER: &str = "x-jiyu-hops";
const MAX_HOPS: u32 = 5;

const HOP_BY_HOP: &[&str] = &[
    "connection",
    "proxy-connection",
    "keep-alive",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "http2-settings",
];

/// How long to wait for a dev server to accept a connection. On loopback a
/// healthy server accepts at once; without a limit, a port that is bound but
/// not listening would hold the request for the OS default (75 s on macOS).
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

pub const RESTART_GRACE: Duration = Duration::from_secs(5);

const SUSPECT_FOR: Duration = Duration::from_secs(2);
const RETRY_AFTER_REFUSAL: Duration = Duration::from_millis(100);
const INSPECTION_PATIENCE: Duration = Duration::from_secs(2);

struct Suspect {
    addr: SocketAddr,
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
    http: Client<crate::owner::Checked, Body>,
    https: Client<HttpsConnector<crate::owner::Checked>, Body>,
    owners: crate::owner::Slot,
    connect_timeout: Duration,
    restart_grace: Duration,
    suspects: Mutex<HashMap<String, Suspect>>,
    rejections: Arc<compat::Rejections>,
    refusals: Arc<compat::Refusals>,
    cors: Arc<crate::cors::Refusals>,
    pub(crate) rewrites: arc_swap::ArcSwap<Rewrites>,
    /// What approved project configs set, by the name (ADR 0038).
    pub(crate) approved: arc_swap::ArcSwap<ApprovedByHost>,
    /// Each name's unified origin, from its project's approved config.
    pub(crate) unified: arc_swap::ArcSwap<HashMap<String, jiyu_core::unified::UnifiedOrigin>>,
    /// The logins started and the pages opened, for the auth answers the
    /// reserved ports receive (ADR 0020).
    logins: Mutex<jiyu_core::login::Logins>,
    /// Whether *every* request a rewrite changed is written to the log,
    /// rather than the first of each shape (requirements: 設定と可視化).
    log_rewrites: AtomicBool,
    /// Whether every request the proxy carried is written to the log,
    /// rather than only the ones that did not work (requirements: 観測性).
    pub(crate) log_requests: AtomicBool,
    announced: Mutex<HashSet<Shape>>,
    /// The host, the page and whether it was a preflight, for the CORS
    /// allowances already written to the log.
    announced_allowances: Mutex<HashSet<(String, String, bool)>>,
    /// The `Host` a dev server is sent in place of the name opened, for
    /// the names shared on the local network (ADR 0034).
    upstream_hosts: arc_swap::ArcSwap<HashMap<String, String>>,
    local_addresses: arc_swap::ArcSwapOption<Vec<std::net::IpAddr>>,
    /// The upstreams an approved project config forwards a path to
    /// (ADR 0041).
    outside: outside::Outside,
    tld: jiyu_core::tld::Tld,
    closed: watch::Sender<bool>,
    pub(crate) limits: Limits,
    plain_pages: Mutex<Vec<u16>>,
}

const MAX_SHAPES: usize = 256;

type DevClients = (
    Client<crate::owner::Checked, Body>,
    Client<HttpsConnector<crate::owner::Checked>, Body>,
);

fn dev_clients(connect: Duration, owners: &crate::owner::Slot, connections: DevConnections) -> DevClients {
    let mut connector = HttpConnector::new();
    connector.set_nodelay(true);
    connector.set_connect_timeout(Some(connect));
    connector.enforce_http(false);
    let connector = crate::owner::Checked::new(connector, Arc::clone(owners), connections, connect);
    let tls = hyper_rustls::HttpsConnectorBuilder::new()
        .with_tls_config(Arc::unwrap_or_clone(jiyu_pki::loopback::client_config()))
        .https_only()
        .enable_http1()
        .wrap_connector(connector.clone());
    let mut builder = Client::builder(TokioExecutor::new());
    builder
        .http1_max_headers(crate::limits::UPSTREAM_HEADER_COUNT)
        .pool_max_idle_per_host(IDLE_DEV_CONNECTIONS_PER_HOST)
        .pool_timer(TokioTimer::new());
    (builder.build(connector), builder.build(tls))
}

impl Proxy {
    pub fn new(routes: SharedRoutes) -> Self {
        Self::with_timeouts(routes, Timeouts::default())
    }

    pub fn with_timeouts(routes: SharedRoutes, timeouts: Timeouts) -> Self {
        let owners = crate::owner::Slot::default();
        let (http, https) = dev_clients(timeouts.connect, &owners, DevConnections::default());
        Self {
            routes,
            http,
            https,
            owners,
            connect_timeout: timeouts.connect,
            restart_grace: timeouts.restart_grace,
            suspects: Mutex::new(HashMap::new()),
            rejections: Arc::new(compat::Rejections::default()),
            refusals: Arc::new(compat::Refusals::default()),
            cors: Arc::new(crate::cors::Refusals::default()),
            rewrites: arc_swap::ArcSwap::from_pointee(Rewrites::default()),
            approved: arc_swap::ArcSwap::from_pointee(ApprovedByHost::default()),
            unified: arc_swap::ArcSwap::from_pointee(HashMap::new()),
            logins: Mutex::new(jiyu_core::login::Logins::default()),
            log_rewrites: AtomicBool::new(false),
            log_requests: AtomicBool::new(false),
            announced: Mutex::new(HashSet::new()),
            announced_allowances: Mutex::new(HashSet::new()),
            upstream_hosts: arc_swap::ArcSwap::from_pointee(HashMap::new()),
            local_addresses: arc_swap::ArcSwapOption::empty(),
            outside: outside::Outside::default(),
            tld: jiyu_core::tld::Tld::default(),
            closed: watch::Sender::new(false),
            limits: Limits::default(),
            plain_pages: Mutex::new(Vec::new()),
        }
    }

    #[must_use]
    pub fn under(mut self, tld: jiyu_core::tld::Tld) -> Self {
        self.tld = tld;
        self
    }

    fn answers_for(&self, host: &str) -> bool {
        self.tld.covers(host) || is_loopback(host)
    }

    pub fn answer_only_on(&self, addresses: Vec<std::net::IpAddr>) {
        self.local_addresses.store(Some(Arc::new(addresses)));
    }

    fn answers_on(&self, local: std::io::Result<SocketAddr>) -> bool {
        match &*self.local_addresses.load() {
            None => true,
            Some(addresses) => local.is_ok_and(|local| addresses.contains(&local.ip())),
        }
    }

    pub fn close_connections(&self) {
        self.closed.send_replace(true);
    }

    pub(crate) fn closed(&self) -> watch::Receiver<bool> {
        self.closed.subscribe()
    }

    /// The CAs the upstreams of forwards are checked against (ADR 0041).
    /// Without them, nothing is forwarded.
    #[must_use]
    pub fn trusting(mut self, roots: crate::intercept::Roots) -> Self {
        self.outside = outside::Outside::trusting(roots);
        self
    }

    #[must_use]
    pub fn limited(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    #[must_use]
    pub fn sharing(mut self, connections: DevConnections) -> Self {
        (self.http, self.https) = dev_clients(self.connect_timeout, &self.owners, connections);
        self
    }

    #[must_use]
    pub fn checking_owners(self, check: crate::owner::OwnerCheck) -> Self {
        let _ = self.owners.set(check);
        self
    }

    pub fn set_rewrites(&self, rewrites: Rewrites) {
        self.rewrites.store(Arc::new(rewrites));
        self.announced
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    /// Only a change is taken, so that what was said once in the log about
    /// a rewrite still in effect is not said again every few seconds.
    pub fn set_approved(&self, approved: ApprovedByHost) {
        if **self.approved.load() == approved {
            return;
        }
        self.approved.store(Arc::new(approved));
        self.announced
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        self.announced_allowances
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    /// From each name to the unified origin its worktree's approved
    /// project config declares.
    pub fn set_unified(&self, by_host: HashMap<String, jiyu_core::unified::UnifiedOrigin>) {
        self.unified.store(Arc::new(by_host));
    }

    /// From each name opened to the `Host` its dev server is sent. The
    /// name opened stays in `X-Forwarded-Host`.
    pub fn set_upstream_hosts(&self, hosts: HashMap<String, String>) {
        self.upstream_hosts.store(Arc::new(hosts));
    }

    pub fn set_log_rewrites(&self, on: bool) {
        self.log_rewrites.store(on, Ordering::Relaxed);
    }

    pub fn set_log_requests(&self, on: bool) {
        self.log_requests.store(on, Ordering::Relaxed);
    }

    /// The proxy holds this rather than reporting it to the core, because
    /// it is the proxy that sees both halves: the rejection, and the
    /// request that ends it. Reporting would mean the same knowledge in two
    /// places, and a message for every request that got through.
    #[must_use]
    pub fn rejections(&self) -> Arc<compat::Rejections> {
        Arc::clone(&self.rejections)
    }

    #[must_use]
    pub fn refusals(&self) -> Arc<compat::Refusals> {
        Arc::clone(&self.refusals)
    }

    /// Held here for the reason [`Proxy::rejections`] gives.
    #[must_use]
    pub fn cors(&self) -> Arc<crate::cors::Refusals> {
        Arc::clone(&self.cors)
    }

    fn mark_rejected(&self, host: &str, rejection: compat::Rejection, pid: u32) {
        let turned = compat::Turned { rejection, pid };
        self.rejections
            .note(host, turned, self.routes.load().running_hosts());
    }

    /// The guide page in place of an answer that is a host check's
    /// rejection.
    fn turned_away(&self, host: &str, status: StatusCode, body: &[u8], pid: u32) -> Option<Response<Body>> {
        let rejection = compat::detect(status.as_u16(), body)?;
        tracing::info!(%host, framework = rejection.framework, "the dev server's host check turned the name away");
        self.mark_rejected(host, rejection, pid);
        Some(guide::rejected(host, rejection))
    }

    fn mark_accepted(&self, host: &str) {
        self.rejections.forget(host);
    }

    fn judging(
        &self,
        host: &str,
        status: StatusCode,
        plain: bool,
        pid: u32,
    ) -> impl FnOnce(&[u8], bool) + use<> {
        let host = host.to_owned();
        let rejections = Arc::clone(&self.rejections);
        let routes = self.routes.clone();
        move |body, whole| {
            if let Some(rejection) = compat::detect(status.as_u16(), body) {
                tracing::info!(%host, framework = rejection.framework, "the dev server's host check turned the name away");
                let turned = compat::Turned { rejection, pid };
                rejections.note(&host, turned, routes.load().running_hosts());
            } else if whole && plain && !body.is_empty() {
                rejections.forget(&host);
            }
        }
    }

    fn mark_upgrade_refused(&self, host: &str, status: StatusCode, pid: u32) {
        let refused = compat::RefusedUpgrade {
            status: status.as_u16(),
            pid,
        };
        self.refusals
            .note(host, refused, self.routes.load().running_hosts());
    }

    fn mark_upgrade_accepted(&self, host: &str) {
        self.refusals.forget(host);
    }

    fn current_server(&self, host: &str) -> Option<(Upstream, u32)> {
        self.routes.load().running(host)
    }

    pub(crate) fn serves(&self, origin: &str) -> bool {
        let plain_pages = self
            .plain_pages
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        decide::page_host(origin, |port| plain_pages.contains(&port))
            .is_some_and(|host| self.routes.load().get(&host).is_some())
    }

    pub(crate) fn serves_for(&self, page: &str, host: &str) -> bool {
        let project_of = jiyu_core::rewrite::project_of;
        self.serves(page)
            && decide::origin_host(page)
                .is_some_and(|page| project_of(&page).is_some() && project_of(&page) == project_of(host))
    }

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
        suspects.retain(|_, held| held.at.elapsed() < SUSPECT_FOR);
        suspects.insert(host.to_owned(), suspect);
    }

    fn clear_suspect(&self, host: &str) {
        self.suspects
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(host);
    }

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
        target: &Target<'_>,
        request: Request<Body>,
    ) -> Result<Response<Incoming>, hyper_util::client::legacy::Error> {
        match target {
            Target::Outside { client, .. } => client.request(request).await,
            Target::Dev { upstream, .. } => match upstream.scheme {
                Scheme::Https => self.https.request(request).await,
                Scheme::Http => self.http.request(request).await,
            },
        }
    }

    fn not_reached(
        &self,
        host: &str,
        addr: SocketAddr,
        err: &hyper_util::client::legacy::Error,
        navigation: bool,
    ) -> Response<Body> {
        tracing::debug!(%host, %err, "forwarding failed");
        if exhausted(err) {
            return text(
                StatusCode::SERVICE_UNAVAILABLE,
                "Every dev server connection jiyu may open is in use, so this request was not sent.\n",
            );
        }
        if err.is_connect() {
            self.mark_suspect(host, addr);
            return self.unavailable(host, Situation::NotAnswering, navigation);
        }
        self.unavailable(host, Situation::AnsweredBadly, navigation)
    }

    fn unavailable(&self, host: &str, situation: Situation, navigation: bool) -> Response<Body> {
        if navigation {
            let routes = self.routes.load();
            return guide::page(host, situation, routes.running_hosts(), self.routes.version());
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
            Situation::AnsweredBadly => text(
                StatusCode::BAD_GATEWAY,
                &format!("The dev server for {host} sent an answer jiyu could not read.\n"),
            ),
        }
    }
}

fn exhausted(err: &hyper_util::client::legacy::Error) -> bool {
    std::iter::successors(std::error::Error::source(err), |err| err.source())
        .any(<dyn std::error::Error>::is::<crate::owner::Busy>)
}

fn reserved(proxy: &Proxy, req: &Request<Incoming>, host: String) -> Response<Body> {
    if guide::is_cross_site(req.headers()) {
        return text(
            StatusCode::FORBIDDEN,
            "Requests from other sites are not allowed here.\n",
        );
    }
    if req.uri().path() == guide::EVENTS_PATH && req.method() == Method::GET {
        return guide::events(
            proxy.routes.clone(),
            host,
            guide::Waiting::from_query(req.uri().query()),
        );
    }
    text(StatusCode::NOT_FOUND, "Not found.\n")
}

/// Where a request is carried: the name's dev server, or the upstream an
/// approved project config forwards its path to (ADR 0041).
enum Target<'a> {
    Dev {
        upstream: Upstream,
        pid: u32,
    },
    Outside {
        uri: Uri,
        client: &'a outside::OutsideClient,
    },
}

struct Template {
    method: Method,
    path: String,
    headers: HeaderMap,
}

impl Template {
    fn new(
        mut parts: hyper::http::request::Parts,
        authority: &Authority,
        upgrade: bool,
        conn: &Conn,
        hops: u32,
    ) -> Self {
        strip_hop_by_hop(&mut parts.headers, upgrade);
        append_forwarded_for(&mut parts.headers, conn.peer);
        join_cookie_crumbs(&mut parts.headers);
        if let Ok(authority) = HeaderValue::try_from(authority.to_string()) {
            // The dev server sees the name the browser used (ADR 0014).
            parts.headers.insert(header::HOST, authority.clone());
            parts.headers.insert("x-forwarded-host", authority);
        }
        parts
            .headers
            .insert("x-forwarded-proto", HeaderValue::from_static(conn.scheme));
        parts.headers.insert(HOPS_HEADER, HeaderValue::from(hops + 1));
        let path = path_and_query(&parts.uri).to_owned();
        Self {
            method: parts.method,
            path,
            headers: parts.headers,
        }
    }

    fn request(&self, target: &Target<'_>, body: Body) -> Request<Body> {
        let uri = match target {
            Target::Outside { uri, .. } => uri.clone(),
            Target::Dev { upstream, .. } => {
                let scheme = match upstream.scheme {
                    Scheme::Http => "http",
                    Scheme::Https => "https",
                };
                Uri::try_from(format!("{scheme}://{}{}", upstream.addr, self.path))
                    .expect("an address and a path form a URI")
            }
        };
        let mut request = Request::new(body);
        *request.method_mut() = self.method.clone();
        *request.uri_mut() = uri;
        *request.version_mut() = Version::HTTP_11;
        *request.headers_mut() = self.headers.clone();
        request
    }
}

/// Extended CONNECT (RFC 8441) is not offered, so browsers open `WebSockets`
/// on a separate HTTP/1.1 connection and one upgrade path is enough
/// (docs/design/README.md).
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
struct Conn {
    peer: SocketAddr,
    scheme: &'static str,
    sni: Option<Arc<str>>,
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
        tokio::spawn(serve_connection(
            stream,
            Conn {
                peer,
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

/// 307 keeps the method and is not cached, so nothing lingers in the
/// browser if jiyu is removed and something else takes port 80.
pub async fn serve_redirect(listener: TcpListener) {
    answer_each(
        listener,
        Limits::default(),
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

/// Answers a request on a port held for a unified origin (ADR 0008). An
/// auth provider's answer goes to the worktree that started the login
/// (ADR 0020); anything else gets the page naming the worktrees. Nothing is
/// forwarded from here: the number is held so that no dev server has it,
/// and the page is what makes that visible to whoever opens it.
pub async fn serve_reserved(listener: TcpListener, proxy: Arc<Proxy>, port: u16, project: String) {
    let limits = proxy.limits;
    let closed = proxy.closed();
    answer_each(
        listener,
        limits,
        closed,
        |_| true,
        move |req| {
            let proxy = proxy.clone();
            let project = project.clone();
            async move { answer_reserved(req, &proxy, port, &project).await }
        },
    )
    .await;
}

const FORM_LIMIT: usize = 64 * 1024;
const FORM_DEADLINE: Duration = Duration::from_secs(10);

async fn answer_reserved(req: Request<Incoming>, proxy: &Proxy, port: u16, project: &str) -> Response<Body> {
    if !request_authority(&req).is_ok_and(|authority| is_loopback(&authority.host)) {
        return text(
            StatusCode::MISDIRECTED_REQUEST,
            "This port answers only localhost.\n",
        );
    }
    let method = req.method().clone();
    let path_and_query = path_and_query(req.uri()).to_owned();
    let form = posted_form(req).await;
    match proxy.deliver(port, &path_and_query, form.as_deref()) {
        jiyu_core::login::Delivery::To(url) => login_redirect(port, &url, &method),
        jiyu_core::login::Delivery::Choose(urls) => {
            let fields = form
                .as_deref()
                .filter(|_| method == Method::POST)
                .map(jiyu_core::login::form_fields);
            guide::choose_worktree(port, &urls, fields.as_deref())
        }
        jiyu_core::login::Delivery::Guide => {
            guide::reserved_port(port, project, proxy.routes.load().running_hosts())
        }
    }
}

async fn posted_form(req: Request<Incoming>) -> Option<String> {
    if matches!(*req.method(), Method::GET | Method::HEAD) {
        return None;
    }
    let is_form = header_text(req.headers(), header::CONTENT_TYPE).is_some_and(|value| {
        value.split(';').next().is_some_and(|kind| {
            kind.trim()
                .eq_ignore_ascii_case("application/x-www-form-urlencoded")
        })
    });
    if !is_form {
        return None;
    }
    let body = http_body_util::Limited::new(req.into_body(), FORM_LIMIT);
    let collected = tokio::time::timeout(FORM_DEADLINE, body.collect())
        .await
        .ok()?
        .ok()?;
    String::from_utf8(collected.to_bytes().to_vec()).ok()
}

async fn answer_each<F, A>(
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

/// The URL carries the provider's `code`, so the log names only where it
/// went.
fn login_redirect(port: u16, url: &str, method: &Method) -> Response<Body> {
    let Ok(location) = HeaderValue::try_from(url) else {
        return text(StatusCode::BAD_REQUEST, "The request cannot be sent on.\n");
    };
    tracing::info!(
        port,
        to = %decide::origin_host(url).unwrap_or_default(),
        "an auth answer to the unified origin went to the worktree that started the login"
    );
    let mut res = Response::new(empty());
    *res.status_mut() = if matches!(*method, Method::GET | Method::HEAD) {
        StatusCode::FOUND
    } else {
        StatusCode::TEMPORARY_REDIRECT
    };
    res.headers_mut().insert(header::LOCATION, location);
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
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

fn asterisk_form<B>(req: &Request<B>) -> Option<Response<Body>> {
    if req
        .uri()
        .path_and_query()
        .is_none_or(|target| target.as_str() != "*")
    {
        return None;
    }
    Some(if req.method() == Method::OPTIONS {
        let mut res = Response::new(empty());
        res.headers_mut()
            .insert(header::CONTENT_LENGTH, HeaderValue::from_static("0"));
        res
    } else {
        text(StatusCode::BAD_REQUEST, "The target * is only for OPTIONS.\n")
    })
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

async fn until_closed(work: impl Future<Output = ()>, mut closed: watch::Receiver<bool>) {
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

/// The line is written here rather than at each of the dozen places a
/// request can end, so that none of them can be the one that says nothing.
async fn handle(proxy: Arc<Proxy>, req: Request<Incoming>, conn: Conn) -> Result<Response<Body>, Infallible> {
    let started = Instant::now();
    let asked = Asked::of(&req);
    let authority = match request_authority(&req) {
        Ok(authority) => authority,
        Err(body) => {
            let res = text(StatusCode::BAD_REQUEST, body);
            let host = if body == NO_HOST { "(none)" } else { "(invalid)" };
            tracing::info!(host, ms = %Millis(started.elapsed()), "{asked} -> 400 from jiyu");
            return Ok(res);
        }
    };
    let host = authority.host.clone();
    let mut carried = None;
    let res = forward(&proxy, req, conn, &authority, &mut carried).await;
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

async fn forward(
    proxy: &Proxy,
    mut req: Request<Incoming>,
    conn: Conn,
    authority: &Authority,
    carried: &mut Option<Carried>,
) -> Response<Body> {
    let host = authority.host.as_str();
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

    if conn.scheme == "http" && !proxy.answers_for(host) {
        return text(
            StatusCode::MISDIRECTED_REQUEST,
            &format!("This port answers only names under .{}.\n", proxy.tld),
        );
    }

    if let Some(res) = asterisk_form(&req) {
        return res;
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
    let page = proxy.page_of(host, authority, conn.scheme);
    if navigation && let Some(page) = &page {
        proxy.note_navigation(host, page);
    }
    let mut target = match proxy.way(host, req.uri()).await {
        outside::Way::Answer(res) => return res,
        outside::Way::Outside(uri, client) => Target::Outside { uri, client },
        outside::Way::DevServer => {
            let Some((mut upstream, mut pid)) = proxy.current_server(host) else {
                let situation = match proxy.routes.load().get(host) {
                    Some(Route::Stopped) => Situation::Stopped,
                    _ => Situation::Unassigned,
                };
                return proxy.unavailable(host, situation, navigation);
            };
            if proxy.is_suspect(host, upstream.addr) {
                match proxy.wait_for_server(host, upstream.addr).await {
                    Some((server, server_pid)) => {
                        upstream = server;
                        pid = server_pid;
                    }
                    None => return proxy.unavailable(host, Situation::NotAnswering, navigation),
                }
            }
            Target::Dev { upstream, pid }
        }
    };

    let upgrade = wants_upgrade(req.headers());
    let origin = req.headers().get(header::ORIGIN).cloned();
    let browser_origin = (!upgrade).then(|| origin.clone()).flatten();
    let cors = browser_origin
        .as_ref()
        .and_then(|origin| crate::cors::Asked::of(&req, origin, |origin| proxy.serves(origin)));
    let allow_cors = cors
        .as_ref()
        .filter(|asked| proxy.approved.load().allows_cors(host, &asked.api(host)));
    let rewrite = (!upgrade)
        .then(|| {
            let provenance = decide::provenance(
                browser_origin.as_ref().and_then(|v| v.to_str().ok()),
                header_text(req.headers(), header::REFERER),
            )?;
            // Only for a page jiyu itself serves. Any site on the web can
            // reach these names — they resolve to loopback and their
            // certificates are trusted — so presenting the origin an API
            // expects, for a request from somewhere else, would hand that
            // site the answer with the user's cookies in it. A whole
            // `Referer` goes to `serves` as it stands: it trims the path
            // off what it is given.
            if !proxy.serves_for(provenance, host) {
                return None;
            }
            // The user's own settings first: they are what the user wrote
            // over whatever the project's file says.
            if let Some(rewrite) = proxy.rewrites.load().for_host(host) {
                return Some(rewrite.clone());
            }
            let api = jiyu_core::cors::api_of(&decide::origin_host(provenance)?, host, req.uri().path());
            proxy.approved.load().rewrite_for(host, &api).cloned()
        })
        .flatten();
    let client_upgrade = upgrade.then(|| hyper::upgrade::on(&mut req));
    // Only a request without a body can be sent again after a failed
    // connection; a body is consumed by the first attempt.
    let retryable = req.body().is_end_stream();
    let (mut parts, body) = req.into_parts();
    let converted = proxy.convert_request(host, &mut parts);
    let mut origin_presented = false;
    if converted.is_none()
        && let Some(rewrite) = &rewrite
    {
        let presented = decide::present(
            rewrite,
            header_text(&parts.headers, header::ORIGIN),
            header_text(&parts.headers, header::REFERER),
        );
        if let Some(presented) = presented {
            origin_presented = proxy.present(host, &mut parts.headers, presented);
        }
    }
    let mut template = Template::new(parts, authority, upgrade, &conn, hops);
    if let Target::Outside { uri, .. } = &target {
        outside::address(&mut template.headers, uri);
    } else if let Some(upstream_host) = proxy.upstream_hosts.load().get(host)
        && let Ok(value) = HeaderValue::from_str(upstream_host)
    {
        template.headers.insert(header::HOST, value);
    }

    let mut result = proxy.send(&target, template.request(&target, body.boxed())).await;
    if retryable
        && let Target::Dev { upstream, pid } = &mut target
        && matches!(&result, Err(err) if err.is_connect() && !exhausted(err))
    {
        proxy.mark_suspect(host, upstream.addr);
        if let Some((next, next_pid)) = proxy.wait_for_server(host, upstream.addr).await {
            *upstream = next;
            *pid = next_pid;

            result = proxy.send(&target, template.request(&target, empty())).await;
        }
    }
    let mut res = match (result, &target) {
        (Ok(res), _) => res,
        (Err(err), Target::Outside { uri, .. }) => return outside::not_reached(host, uri, &err),
        (Err(err), Target::Dev { upstream, .. }) => {
            return proxy.not_reached(host, upstream.addr, &err, navigation);
        }
    };
    // What the dev server itself answered, which is what the request log
    // reports even where jiyu replaces the answer below: the guide page a
    // rejection becomes is jiyu's, the 403 behind it is the exchange.
    *carried = Some(Carried {
        from: match &target {
            Target::Dev { upstream, .. } => Answerer::Port(upstream.addr.port()),
            Target::Outside { uri, .. } => Answerer::Upstream(outside::named(uri)),
        },
        status: res.status(),
    });
    if let Some(page) = &page {
        proxy.note_login(host, page, &res);
    }
    // What follows is about the name's dev server, which an upstream the
    // config forwards to says nothing of.
    let dev_pid = match target {
        Target::Dev { pid, .. } => Some(pid),
        Target::Outside { .. } => None,
    };
    if dev_pid.is_some() {
        proxy.clear_suspect(host);
        // And whatever it answers with, a status no host check rejects
        // with is proof that the name reaches it. That is the event a held
        // rejection ends on, and it arrives on the very next request the
        // dev server handles after the user adds the line the guide page
        // shows (#104).
        if !might_be_rejection(&res) {
            proxy.mark_accepted(host);
        }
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
    if upgrade && let Some(pid) = dev_pid {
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
        return splice(client_upgrade, res, proxy.closed(), |err| {
            tracing::debug!(%err, "upgrading the connection failed");
        });
    }

    strip_hop_by_hop(res.headers_mut(), false);
    // So that a page opened again after its dev server stopped is the
    // waiting page and not the browser's copy (#271).
    if dev_pid.is_some()
        && let Some(value) = decide::revalidation(navigation, res.headers().keys().map(HeaderName::as_str))
    {
        res.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static(value));
    }
    // A unified origin's conversion answers for itself (ADR 0035).
    if converted.is_none()
        && let Some(asked) = allow_cors
    {
        // A preflight the API does not answer is answered for it: the
        // browser sends the request only after a 2xx.
        if asked.preflight().is_some() && !res.status().is_success() {
            *res.status_mut() = StatusCode::OK;
        }
        let granted = decide::allow(asked.origin(), asked.preflight()).apply(|name, value| {
            if let Ok(value) = HeaderValue::from_str(value) {
                res.headers_mut().insert(name, value);
            }
        });
        proxy.note_allowance(host, &granted);
    }
    if let Some(converted) = &converted {
        converted.answer(res.headers_mut());
    } else if (origin_presented || allow_cors.is_some())
        && let Some(origin) = &browser_origin
    {
        reflect_origin(res.headers_mut(), origin);
    }
    if let Some(asked) = &cors {
        proxy.cors.judge(host, asked, res.status(), res.headers());
    }
    if let Some(pid) = dev_pid
        && might_be_rejection(&res)
    {
        if !navigation {
            let plain = !res.headers().contains_key(header::CONTENT_ENCODING);
            let judge = proxy.judging(host, res.status(), plain, pid);
            return res.map(|body| observed::Observed::new(body, compat::MAX_BODY, judge).boxed());
        }
        let (parts, body) = res.into_parts();
        let bytes = match read_capped(body, compat::MAX_BODY, INSPECTION_PATIENCE).await {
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
                return proxy
                    .turned_away(host, parts.status, &prefix, pid)
                    .unwrap_or_else(|| Response::from_parts(parts, body));
            }
            Err(err) => {
                tracing::debug!(%host, %err, "reading the response failed");
                return proxy.unavailable(host, Situation::AnsweredBadly, navigation);
            }
        };
        if let Some(page) = proxy.turned_away(host, parts.status, &bytes, pid) {
            return page;
        }
        // A 403 or 400 the app answered itself, which means the request
        // reached the app rather than the host check in front of it.
        proxy.mark_accepted(host);
        return Response::from_parts(parts, full(bytes));
    }
    res.map(BodyExt::boxed)
}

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

struct Carried {
    from: Answerer,
    status: StatusCode,
}

enum Answerer {
    Port(u16),
    /// An upstream the approved project config forwards a path to, by its
    /// scheme and authority.
    Upstream(String),
}

struct Outcome {
    carried: Option<Carried>,
    answered: StatusCode,
}

impl Outcome {
    /// The ones that did not work, which is every question the log is
    /// opened with: an API call refused after its `Origin` was replaced, a
    /// 404 the framework returned to jiyu's name, a request that reached no
    /// dev server at all. They are also rare enough to leave the file's
    /// size to the daemon's own lines — a page load that works writes
    /// nothing here — which is what lets the log still answer for a
    /// problem that started days ago (requirements: 観測性).
    fn notable(&self) -> bool {
        match &self.carried {
            Some(carried) => carried.status.is_client_error() || carried.status.is_server_error(),
            None => true,
        }
    }
}

impl std::fmt::Display for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.carried {
            // The port, because the question behind a wrong answer is often
            // which dev server gave it: two worktrees of one project answer
            // for names that differ by a label, and `jiyu ls` says which
            // port each of them is.
            Some(Carried {
                from: Answerer::Port(port),
                status,
            }) => write!(f, "{} from port {port}", status.as_u16()),
            Some(Carried {
                from: Answerer::Upstream(upstream),
                status,
            }) => write!(f, "{} from {upstream}", status.as_u16()),
            None => write!(f, "{} from jiyu", self.answered.as_u16()),
        }
    }
}

pub(crate) struct Millis(pub(crate) Duration);

impl std::fmt::Display for Millis {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:.1}", self.0.as_secs_f64() * 1000.0)
    }
}

enum Read {
    Whole(Bytes),
    Streaming { prefix: Bytes, body: Body },
}

async fn read_capped(body: Incoming, cap: usize, patience: Duration) -> Result<Read, hyper::Error> {
    let deadline = tokio::time::Instant::now() + patience;
    let mut stream = http_body_util::BodyStream::new(body);
    let mut frames: Vec<Frame<Bytes>> = Vec::new();
    let mut read = 0;
    loop {
        let next = tokio::time::timeout_at(deadline, stream.next()).await;
        let frame = match next {
            Ok(Some(frame)) => frame?,
            Ok(None) => break,
            Err(_) => return Ok(streaming(frames, read, stream)),
        };
        read += frame.data_ref().map_or(0, Bytes::len);
        frames.push(frame);
        if read > cap {
            return Ok(streaming(frames, read, stream));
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

fn streaming(frames: Vec<Frame<Bytes>>, read: usize, rest: http_body_util::BodyStream<Incoming>) -> Read {
    let mut prefix = Vec::with_capacity(read);
    for frame in &frames {
        if let Some(data) = frame.data_ref() {
            prefix.extend_from_slice(data);
        }
    }
    let buffered = tokio_stream::iter(frames.into_iter().map(Ok));
    Read::Streaming {
        prefix: Bytes::from(prefix),
        body: StreamBody::new(buffered.chain(rest)).boxed(),
    }
}

/// The status is the whole of it. A `Content-Length` is not required: Node
/// sends `res.end(body)` as chunked unless the length is set by hand, which
/// is how the frameworks this is for answer. Requiring one meant the guide
/// page never appeared for them, while the tests — whose fake server always
/// sets a length — stayed green.
fn might_be_rejection<B>(res: &Response<B>) -> bool {
    compat::could_be_a_rejection(res.status().as_u16())
}

fn is_loopback(host: &str) -> bool {
    jiyu_core::reserve::is_loopback(host.trim_start_matches('[').trim_end_matches(']'))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Authority {
    host: String,
    port: Option<u16>,
}

impl Authority {
    fn parse(raw: &str) -> Option<Self> {
        let (name, rest) = if let Some(inside) = raw.strip_prefix('[') {
            let (literal, rest) = inside.split_once(']')?;
            literal.parse::<std::net::Ipv6Addr>().ok()?;
            (&raw[..literal.len() + 2], rest)
        } else {
            let end = raw.find(':').unwrap_or(raw.len());
            let name = raw[..end].strip_suffix('.').unwrap_or(&raw[..end]);
            let name_ok = name.split('.').all(|label| {
                !label.is_empty()
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            });
            if !name_ok {
                return None;
            }
            (name, &raw[end..])
        };
        let port = match rest.strip_prefix(':') {
            None if rest.is_empty() => None,
            Some(digits) if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) => {
                Some(digits.parse().ok()?)
            }
            _ => return None,
        };
        Some(Self {
            host: name.to_ascii_lowercase(),
            port,
        })
    }
}

impl std::fmt::Display for Authority {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.host)?;
        match self.port {
            Some(port) => write!(f, ":{port}"),
            None => Ok(()),
        }
    }
}

const NO_HOST: &str = "The request has no Host header.\n";

fn request_authority<B>(req: &Request<B>) -> Result<Authority, &'static str> {
    let raw = match req.headers().get(header::HOST) {
        Some(value) => value.to_str().ok(),
        None => match req.uri().authority() {
            Some(authority) => Some(authority.as_str()),
            None => return Err(NO_HOST),
        },
    };
    raw.and_then(Authority::parse)
        .ok_or("The request has an invalid Host header.\n")
}

impl Proxy {
    pub(crate) fn present(&self, host: &str, headers: &mut HeaderMap, presented: decide::Presented) -> bool {
        let record = presented.apply(|which, value| {
            let name = match which {
                decide::Header::Origin => header::ORIGIN,
                decide::Header::Referer => header::REFERER,
            };
            if let Ok(value) = HeaderValue::from_str(value) {
                headers.insert(name, value);
            }
        });
        self.note_rewrite(host, &record);
        record.origin.presented().is_some()
    }

    fn note_rewrite(&self, host: &str, record: &decide::Record) {
        let origin = Shown(&record.origin);
        let referer = Shown(&record.referer);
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

    fn note_allowance(&self, host: &str, granted: &decide::Granted) {
        let first = {
            let mut announced = self
                .announced_allowances
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if announced.len() >= MAX_SHAPES {
                announced.clear();
            }
            announced.insert((host.to_owned(), granted.origin.clone(), granted.preflight))
        };
        if !first && !self.log_rewrites.load(Ordering::Relaxed) {
            return;
        }
        tracing::info!(
            %host,
            origin = %granted.origin,
            preflight = granted.preflight,
            "the approved project config had jiyu allow this page by CORS in the answer"
        );
    }

    fn first_of_its_shape(&self, host: &str, record: &decide::Record) -> bool {
        let origin = |url: &str| jiyu_core::forward::origin(url).to_owned();
        let origins = |outcome: &decide::Outcome| match outcome {
            decide::Outcome::NotSent => None,
            decide::Outcome::Kept(sent) => Some((origin(sent), origin(sent))),
            decide::Outcome::Changed { sent, presented } => Some((origin(sent), origin(presented))),
            decide::Outcome::Added { presented } => Some((String::new(), origin(presented))),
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

struct Shown<'a>(&'a decide::Outcome);

impl std::fmt::Display for Shown<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            decide::Outcome::NotSent => f.write_str("(not sent)"),
            decide::Outcome::Kept(sent) => write!(f, "{} (kept)", Unqueried(sent)),
            decide::Outcome::Changed { sent, presented } => {
                write!(f, "{} -> {}", Unqueried(sent), Unqueried(presented))
            }
            decide::Outcome::Added { presented } => write!(f, "(not sent) -> {}", Unqueried(presented)),
        }
    }
}

struct Unqueried<'a>(&'a str);

impl std::fmt::Display for Unqueried<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0.split_once('?') {
            Some((before, _)) => write!(f, "{before}?…"),
            None => f.write_str(self.0),
        }
    }
}

pub(crate) fn reflect_origin(headers: &mut HeaderMap, origin: &HeaderValue) {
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
    header_text(headers, HOPS_HEADER)
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

pub(crate) fn wants_upgrade(headers: &HeaderMap) -> bool {
    upgrade_protocols(headers).is_some()
        && connection_tokens(headers).any(|t| t.eq_ignore_ascii_case("upgrade"))
}

fn upgrade_protocols(headers: &HeaderMap) -> Option<HeaderValue> {
    let kept: Vec<&str> = headers
        .get_all(header::UPGRADE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .filter(|t| {
            !t.is_empty()
                && !t
                    .split('/')
                    .next()
                    .is_some_and(|name| name.trim().eq_ignore_ascii_case("h2c"))
        })
        .collect();
    if kept.is_empty() {
        return None;
    }
    HeaderValue::from_str(&kept.join(", ")).ok()
}

fn connection_tokens(headers: &HeaderMap) -> impl Iterator<Item = &str> {
    headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
}

pub(crate) fn strip_hop_by_hop(headers: &mut HeaderMap, keep_upgrade: bool) {
    let named: Vec<HeaderName> = connection_tokens(headers)
        .filter_map(|t| HeaderName::try_from(t).ok())
        .collect();
    let upgrade = keep_upgrade.then(|| upgrade_protocols(headers)).flatten();
    for name in named {
        headers.remove(name);
    }
    for name in HOP_BY_HOP {
        headers.remove(*name);
    }
    if let Some(upgrade) = upgrade {
        headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
        headers.insert(header::UPGRADE, upgrade);
    }
}

fn join_cookie_crumbs(headers: &mut HeaderMap) {
    let mut crumbs = headers.get_all(header::COOKIE).iter();
    let (Some(first), Some(_)) = (crumbs.next(), crumbs.next()) else {
        return;
    };
    let mut joined = first.as_bytes().to_vec();
    for crumb in headers.get_all(header::COOKIE).iter().skip(1) {
        joined.extend_from_slice(b"; ");
        joined.extend_from_slice(crumb.as_bytes());
    }
    if let Ok(value) = HeaderValue::from_bytes(&joined) {
        headers.insert(header::COOKIE, value);
    }
}

const CLIENT_FORWARDING: &[&str] = &[
    "x-forwarded-for",
    "forwarded",
    "x-real-ip",
    "client-ip",
    "x-client-ip",
    "true-client-ip",
    "cf-connecting-ip",
    "fastly-client-ip",
    "x-cluster-client-ip",
    "x-forwarded",
    "forwarded-for",
    "x-forwarded-port",
    "x-forwarded-prefix",
    "x-forwarded-server",
    "x-forwarded-scheme",
    "x-forwarded-ssl",
    "x-forwarded-host",
    "x-forwarded-proto",
    "x-original-forwarded-for",
    "x-remote-addr",
    "x-originating-ip",
    "x-proxyuser-ip",
    "x-forwarded-user",
    "x-forwarded-client-cert",
];

fn claims_client_identity(name: &HeaderName) -> bool {
    let name = name.as_str().replace(['_', '.'], "-");
    CLIENT_FORWARDING.contains(&name.as_str())
}

fn append_forwarded_for(headers: &mut HeaderMap, peer: SocketAddr) {
    if !peer.ip().to_canonical().is_loopback() {
        let claimed: Vec<HeaderName> = headers
            .keys()
            .filter(|name| claims_client_identity(name))
            .cloned()
            .collect();
        for name in claimed {
            headers.remove(name);
        }
    }
    let mut chain: Vec<&str> = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect();
    let ip = peer.ip().to_canonical().to_string();
    chain.push(&ip);
    let value = chain.join(", ");
    if let Ok(value) = HeaderValue::try_from(value) {
        headers.insert("x-forwarded-for", value);
    }
}

pub(crate) fn text(status: StatusCode, body: &str) -> Response<Body> {
    guide::text(status, body)
}

pub(crate) fn empty() -> Body {
    full(Bytes::new())
}

pub(crate) fn full(body: impl Into<Bytes>) -> Body {
    Full::new(body.into()).map_err(|never| match never {}).boxed()
}

pub(crate) fn header_text(headers: &HeaderMap, name: impl header::AsHeaderName) -> Option<&str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

pub(crate) fn path_and_query(uri: &Uri) -> &str {
    uri.path_and_query()
        .map_or("/", hyper::http::uri::PathAndQuery::as_str)
}

/// Joins the browser's connection to the upstream's once both are
/// upgraded, and hands the browser the `101`.
pub(crate) fn splice(
    client: hyper::upgrade::OnUpgrade,
    mut res: Response<Incoming>,
    closed: watch::Receiver<bool>,
    failed: impl FnOnce(hyper::Error) + Send + 'static,
) -> Response<Body> {
    let upstream = hyper::upgrade::on(&mut res);
    tokio::spawn(until_closed(
        async move {
            match tokio::try_join!(client, upstream) {
                Ok((client, upstream)) => {
                    let mut client = TokioIo::new(client);
                    let mut upstream = TokioIo::new(upstream);
                    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
                }
                Err(err) => failed(err),
            }
        },
        closed,
    ));
    strip_hop_by_hop(res.headers_mut(), true);
    let (parts, _) = res.into_parts();
    Response::from_parts(parts, empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_host(host: &str) -> Request<()> {
        Request::builder().header(header::HOST, host).body(()).unwrap()
    }

    fn host_of<B>(req: &Request<B>) -> Option<String> {
        request_authority(req).ok().map(|authority| authority.host)
    }

    fn forwarded_as(host: &str) -> Result<String, &'static str> {
        request_authority(&with_host(host)).map(|authority| authority.to_string())
    }

    #[test]
    fn a_host_with_anything_but_a_name_and_a_port_is_refused() {
        for host in [
            "main.shop.localhost:1@evil.example",
            "user@main.shop.localhost",
            "main.shop.localhost:x",
            "main.shop.localhost:443\"<",
            "main.shop.localhost:",
            "main.shop.localhost:65536",
            "main.shop.localhost:1:2",
            "main.shop.localhost/x",
            "",
            ".",
            ":443",
            "[::1",
            "[]:443",
            "[::1]x",
            "[::1]:",
            "[evil.example]",
            ".foo",
            "a..b",
            "foo..",
            "[:]",
            "[1.2.3.4]",
            "[...]",
        ] {
            assert_eq!(
                forwarded_as(host),
                Err("The request has an invalid Host header.\n"),
                "{host}"
            );
        }
    }

    #[test]
    fn a_host_is_forwarded_as_its_lowercase_name_and_port() {
        assert_eq!(
            forwarded_as("Main.Shop.Localhost.:443").as_deref(),
            Ok("main.shop.localhost:443")
        );
        assert_eq!(
            forwarded_as("main.shop.localhost:08480").as_deref(),
            Ok("main.shop.localhost:8480")
        );
        assert_eq!(
            forwarded_as("Main.Shop.localhost").as_deref(),
            Ok("main.shop.localhost")
        );
        assert_eq!(forwarded_as("[::1]:8480").as_deref(), Ok("[::1]:8480"));
        assert_eq!(forwarded_as("[::1]").as_deref(), Ok("[::1]"));
        assert_eq!(forwarded_as("[::ABCD]:8080").as_deref(), Ok("[::abcd]:8080"));
    }

    #[test]
    fn a_uri_authority_with_userinfo_is_refused() {
        let req = Request::builder()
            .uri("https://x@main.shop.localhost/x")
            .body(())
            .unwrap();
        assert_eq!(
            request_authority(&req),
            Err("The request has an invalid Host header.\n")
        );
    }

    #[test]
    fn a_request_naming_no_host_is_told_so() {
        let req = Request::builder().uri("/x").body(()).unwrap();
        assert_eq!(request_authority(&req), Err("The request has no Host header.\n"));
    }

    #[test]
    fn a_host_that_is_not_ascii_is_invalid_rather_than_missing() {
        let host = HeaderValue::from_bytes(b"caf\xc3\xa9.localhost").unwrap();
        let req = Request::builder().header(header::HOST, host).body(()).unwrap();
        assert_eq!(
            request_authority(&req),
            Err("The request has an invalid Host header.\n")
        );
    }

    #[test]
    fn plain_http_with_a_bad_host_is_refused_rather_than_redirected() {
        let res = redirect_to_https(&with_host("main.shop.localhost:1@evil.example"));
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
        assert!(!res.headers().contains_key(header::LOCATION));
    }

    #[test]
    fn host_is_lowercased_without_port_or_trailing_dot() {
        assert_eq!(
            host_of(&with_host("Main.Shop.localhost:8480")).as_deref(),
            Some("main.shop.localhost")
        );
        assert_eq!(
            host_of(&with_host("main.shop.localhost.")).as_deref(),
            Some("main.shop.localhost")
        );
        assert_eq!(host_of(&with_host("[::1]:8480")).as_deref(), Some("[::1]"));
    }

    #[test]
    fn http2_requests_carry_the_host_in_the_uri() {
        let req = Request::builder()
            .uri("https://main.shop.localhost/x")
            .body(())
            .unwrap();
        assert_eq!(host_of(&req).as_deref(), Some("main.shop.localhost"));
    }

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
    fn the_log_names_what_answered() {
        let outcome = |from| Outcome {
            carried: Some(Carried {
                from,
                status: StatusCode::NOT_FOUND,
            }),
            answered: StatusCode::NOT_FOUND,
        };
        assert_eq!(outcome(Answerer::Port(5173)).to_string(), "404 from port 5173");
        assert_eq!(
            outcome(Answerer::Upstream("https://dev-api.example.com".into())).to_string(),
            "404 from https://dev-api.example.com"
        );
    }

    #[test]
    fn the_log_times_a_request_in_milliseconds_to_a_tenth() {
        assert_eq!(Millis(Duration::from_micros(1_500)).to_string(), "1.5");
        assert_eq!(Millis(Duration::from_millis(250)).to_string(), "250.0");
    }

    #[test]
    fn an_allowance_is_logged_once_unless_every_one_is_asked_for() {
        let (routes, _) = hub("main.shop.localhost", 5173);
        let proxy = Proxy::new(routes);
        let granted = decide::Granted {
            origin: "https://main.shop.localhost".to_owned(),
            preflight: false,
        };
        let logged = |proxy: &Proxy| {
            crate::logged::lines_about("allow this page by CORS", || {
                proxy.note_allowance("api.main.shop.localhost", &granted);
            })
        };

        assert_eq!(logged(&proxy), 1, "the first is logged");
        assert_eq!(logged(&proxy), 0, "the same again is not");
        proxy.set_log_rewrites(true);
        assert_eq!(logged(&proxy), 1, "every one is, when asked for");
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
    fn cookie_crumbs_are_joined_into_one_header_in_their_order() {
        let mut headers = HeaderMap::new();
        for crumb in ["a=1", "sessionid=2", "theme=dark"] {
            headers.append(header::COOKIE, HeaderValue::from_static(crumb));
        }
        headers.insert(header::ACCEPT, HeaderValue::from_static("*/*"));
        join_cookie_crumbs(&mut headers);
        let cookies: Vec<_> = headers.get_all(header::COOKIE).iter().collect();
        assert_eq!(cookies, ["a=1; sessionid=2; theme=dark"]);
        assert_eq!(headers[header::ACCEPT], "*/*");

        let mut one = HeaderMap::new();
        one.insert(header::COOKIE, HeaderValue::from_static("a=1; b=2"));
        join_cookie_crumbs(&mut one);
        assert_eq!(
            one.get_all(header::COOKIE).iter().collect::<Vec<_>>(),
            ["a=1; b=2"]
        );

        let mut none = HeaderMap::new();
        join_cookie_crumbs(&mut none);
        assert!(none.is_empty());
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

    fn sent_by_client() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.append("x-forwarded-for", HeaderValue::from_static("127.0.0.1"));
        headers.append("x-forwarded-for", HeaderValue::from_static("10.0.0.9"));
        headers.insert("forwarded", HeaderValue::from_static("for=127.0.0.1;proto=https"));
        headers.insert("x-real-ip", HeaderValue::from_static("127.0.0.1"));
        headers.insert("client-ip", HeaderValue::from_static("127.0.0.1"));
        headers.insert("x-client-ip", HeaderValue::from_static("127.0.0.1"));
        headers.insert("true-client-ip", HeaderValue::from_static("127.0.0.1"));
        headers.insert("cf-connecting-ip", HeaderValue::from_static("127.0.0.1"));
        headers.insert("fastly-client-ip", HeaderValue::from_static("127.0.0.1"));
        headers.insert("x-cluster-client-ip", HeaderValue::from_static("127.0.0.1"));
        headers.insert("x-forwarded", HeaderValue::from_static("for=127.0.0.1"));
        headers.insert("forwarded-for", HeaderValue::from_static("127.0.0.1"));
        headers.insert("x-forwarded-port", HeaderValue::from_static("443"));
        headers.insert("x-forwarded-prefix", HeaderValue::from_static("//evil.example"));
        headers.insert("x-forwarded-server", HeaderValue::from_static("evil.example"));
        headers.insert("x-forwarded-scheme", HeaderValue::from_static("https"));
        headers.insert("x-forwarded-ssl", HeaderValue::from_static("on"));
        headers.insert("x-forwarded-host", HeaderValue::from_static("evil.example"));
        headers.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        headers
    }

    #[test]
    fn a_lan_peer_reaches_the_dev_server_as_itself_and_nothing_it_claims_about_proxies() {
        let mut headers = sent_by_client();
        append_forwarded_for(&mut headers, SocketAddr::from(([192, 168, 1, 23], 50000)));
        let names: Vec<&str> = headers.keys().map(HeaderName::as_str).collect();
        assert_eq!(names, ["x-forwarded-for"]);
        assert_eq!(header_text(&headers, "x-forwarded-for"), Some("192.168.1.23"));
    }

    #[test]
    fn a_lan_peer_cannot_slip_identity_headers_past_under_other_spellings() {
        let mut headers = HeaderMap::new();
        for name in [
            "X_Forwarded_For",
            "X.Forwarded.For",
            "X-Forwarded_For",
            "X_Real_IP",
            "True.Client.IP",
            "X-Original-Forwarded-For",
            "X-Remote-Addr",
            "X-Originating-IP",
            "X-ProxyUser-IP",
            "X-Forwarded-User",
            "X-Forwarded-Client-Cert",
            "X_Forwarded_Client_Cert",
        ] {
            headers.insert(
                HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_static("127.0.0.1"),
            );
        }
        headers.insert("accept", HeaderValue::from_static("text/html"));
        append_forwarded_for(&mut headers, SocketAddr::from(([192, 168, 1, 23], 50000)));
        let mut names: Vec<&str> = headers.keys().map(HeaderName::as_str).collect();
        names.sort_unstable();
        assert_eq!(names, ["accept", "x-forwarded-for"]);
        assert_eq!(header_text(&headers, "x-forwarded-for"), Some("192.168.1.23"));
    }

    #[test]
    fn a_loopback_peer_keeps_identity_headers_under_other_spellings() {
        let mut headers = HeaderMap::new();
        headers.insert("x_real_ip", HeaderValue::from_static("10.0.0.9"));
        headers.insert("x-originating-ip", HeaderValue::from_static("10.0.0.9"));
        append_forwarded_for(&mut headers, SocketAddr::from(([127, 0, 0, 1], 50000)));
        assert_eq!(header_text(&headers, "x_real_ip"), Some("10.0.0.9"));
        assert_eq!(header_text(&headers, "x-originating-ip"), Some("10.0.0.9"));
    }

    #[test]
    fn a_lan_peer_seen_as_a_mapped_ipv6_address_is_still_not_loopback() {
        let mut headers = sent_by_client();
        let peer: SocketAddr = "[::ffff:192.168.1.23]:50000".parse().unwrap();
        append_forwarded_for(&mut headers, peer);
        assert_eq!(headers.len(), 1);
        assert_eq!(header_text(&headers, "x-forwarded-for"), Some("192.168.1.23"));
    }

    #[test]
    fn a_loopback_peer_keeps_its_forwarding_headers_and_the_chain_grows() {
        for peer in ["127.0.0.1:50000", "[::1]:50000", "[::ffff:127.0.0.1]:50000"] {
            let mut headers = sent_by_client();
            let peer: SocketAddr = peer.parse().unwrap();
            append_forwarded_for(&mut headers, peer);
            let chain = format!("127.0.0.1, 10.0.0.9, {}", peer.ip().to_canonical());
            assert_eq!(header_text(&headers, "x-forwarded-for"), Some(chain.as_str()));
            assert_eq!(header_text(&headers, "x-real-ip"), Some("127.0.0.1"));
            assert_eq!(
                header_text(&headers, "x-forwarded-prefix"),
                Some("//evil.example")
            );
            assert_eq!(headers.keys_len(), sent_by_client().keys_len());
        }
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

    #[test]
    fn the_rewrite_log_leaves_a_referers_query_out() {
        let proxy = Proxy::new(crate::routes::shared(crate::Routes::default()));
        let presented = jiyu_core::unified::present(
            "http://localhost:3000",
            None,
            Some("https://main.shop.localhost/callback?code=SECRET&state=S"),
        )
        .unwrap();
        let leaked = crate::logged::lines_about("SECRET", || {
            let mut headers = HeaderMap::new();
            proxy.present("main.shop.localhost", &mut headers, presented);
        });
        assert_eq!(leaked, 0, "a login's code stays out of daemon.log");
    }

    #[tokio::test(start_paused = true)]
    async fn a_full_pool_of_dev_server_connections_answers_503_and_holds_nothing_against_the_server() {
        let host = "main.shop.localhost";
        let free = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let (routes, addr) = hub(host, free.port());
        let connections = DevConnections::new(1);
        let held = connections.take().await;
        let proxy = Proxy::with_timeouts(
            routes,
            Timeouts {
                connect: Duration::from_millis(200),
                restart_grace: Duration::from_secs(5),
            },
        )
        .sharing(connections);
        let target = Target::Dev {
            upstream: Upstream {
                addr,
                scheme: Scheme::Http,
            },
            pid: 1,
        };
        let request = || Request::get(format!("http://{addr}/")).body(empty()).unwrap();

        let Err(err) = proxy.send(&target, request()).await else {
            panic!("a connection was opened past the limit");
        };
        assert!(exhausted(&err));
        let answer = proxy.not_reached(host, addr, &err, true);
        assert_eq!(answer.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(!proxy.is_suspect(host, addr));

        drop(held);
        let Err(err) = proxy.send(&target, request()).await else {
            panic!("nothing listens at {addr}");
        };
        assert!(
            err.is_connect() && !exhausted(&err),
            "a refusal is not a full pool"
        );
        proxy.not_reached(host, addr, &err, true);
        assert!(proxy.is_suspect(host, addr));
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

        #[test]
        fn a_name_and_a_port_are_forwarded_lowercased(
            name in "[A-Za-z0-9][A-Za-z0-9_-]{0,9}(\\.[A-Za-z0-9_-]{1,10}){0,3}",
            dot in any::<bool>(),
            port in proptest::option::of(any::<u16>()),
        ) {
            let raw = format!(
                "{name}{}{}",
                if dot { "." } else { "" },
                port.map_or_else(String::new, |port| format!(":{port}"))
            );
            let authority = Authority::parse(&raw).unwrap();
            prop_assert_eq!(&authority.host, &name.to_ascii_lowercase());
            prop_assert_eq!(authority.port, port);
        }

        #[test]
        fn whatever_is_accepted_is_a_bare_name_and_port_that_reads_back_the_same(raw in "[ -~]{0,30}") {
            if let Some(authority) = Authority::parse(&raw) {
                let shown = authority.to_string();
                prop_assert!(
                    shown.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._:[]".contains(&b)),
                    "{shown}"
                );
                prop_assert!(!shown.bytes().any(|b| b.is_ascii_uppercase()), "{shown}");
                prop_assert_eq!(Authority::parse(&shown), Some(authority));
            }
        }
    }
}
