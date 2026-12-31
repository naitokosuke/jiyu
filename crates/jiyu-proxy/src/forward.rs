use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use http_body_util::combinators::BoxBody;
use hyper::body::Bytes;
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioTimer};
use jiyu_core::proxy as decide;
use jiyu_core::rewrite::{ApprovedByHost, Rewrites};
use jiyu_core::server::Upstream;
use tokio::sync::watch;

use crate::compat;
use crate::limits::{DevConnections, IDLE_DEV_CONNECTIONS_PER_HOST, Limits};
use crate::routes::SharedRoutes;

mod authority;
mod body;
mod headers;
mod listen;
mod log;
mod observed;
mod origins;
mod outside;
mod rejections;
mod request;
mod reserved;
mod rewrites;
mod suspects;
mod unified;
mod upgrade;

pub use listen::{serve, serve_redirect, serve_redirect_for, serve_tls, tls_config};
pub use reserved::serve_reserved;

pub(crate) use body::{empty, full, text};
pub(crate) use headers::{header_text, path_and_query, strip_hop_by_hop, wants_upgrade};
pub(crate) use listen::server_config;
pub(crate) use log::Millis;
pub(crate) use rewrites::reflect_origin;
pub(crate) use upgrade::splice;

use authority::{Authority, is_loopback};
use rewrites::Shape;
use suspects::Suspect;

pub type Body = BoxBody<Bytes, hyper::Error>;

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

pub const RESTART_GRACE: Duration = Duration::from_secs(5);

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
    pub(crate) approved: arc_swap::ArcSwap<ApprovedByHost>,
    pub(crate) unified: arc_swap::ArcSwap<HashMap<String, jiyu_core::unified::UnifiedOrigin>>,
    logins: Mutex<jiyu_core::login::Logins>,
    log_rewrites: AtomicBool,
    pub(crate) log_requests: AtomicBool,
    announced: Mutex<HashSet<Shape>>,
    announced_allowances: Mutex<HashSet<(String, String, bool)>>,
    upstream_hosts: arc_swap::ArcSwap<HashMap<String, String>>,
    local_addresses: arc_swap::ArcSwapOption<Vec<std::net::IpAddr>>,
    outside: outside::Outside,
    tld: jiyu_core::tld::Tld,
    closed: watch::Sender<bool>,
    pub(crate) limits: Limits,
    plain_pages: Mutex<Vec<u16>>,
}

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

    #[must_use]
    pub fn trusting(mut self, roots: crate::intercept::Roots) -> Self {
        self.outside = outside::Outside::trusting(roots);
        self
    }

    #[must_use]
    pub fn limits(&self) -> Limits {
        self.limits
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

    pub fn set_unified(&self, by_host: HashMap<String, jiyu_core::unified::UnifiedOrigin>) {
        self.unified.store(Arc::new(by_host));
    }

    pub fn set_upstream_hosts(&self, hosts: HashMap<String, String>) {
        self.upstream_hosts.store(Arc::new(hosts));
    }

    pub fn set_log_rewrites(&self, on: bool) {
        self.log_rewrites.store(on, Ordering::Relaxed);
    }

    pub fn set_log_requests(&self, on: bool) {
        self.log_requests.store(on, Ordering::Relaxed);
    }

    #[must_use]
    pub fn cors(&self) -> Arc<crate::cors::Refusals> {
        Arc::clone(&self.cors)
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
}

#[cfg(test)]
pub(crate) fn hub(host: &str, port: u16) -> (SharedRoutes, SocketAddr) {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let routes: jiyu_core::routes::Routes = [(
        host.to_owned(),
        jiyu_core::routes::Route::Running {
            upstream: Upstream {
                addr,
                scheme: jiyu_core::server::Scheme::Http,
            },
            pid: 1,
        },
    )]
    .into_iter()
    .collect();
    (crate::routes::shared(routes), addr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_proxy_told_its_addresses_answers_only_on_those() {
        let proxy = Proxy::new(crate::routes::shared(crate::Routes::default()));
        let on = |local: &str| proxy.answers_on(Ok(local.parse().unwrap()));
        assert!(on("192.0.2.7:443"));

        proxy.answer_only_on(vec!["192.0.2.7".parse().unwrap()]);
        assert!(on("192.0.2.7:443"));
        assert!(!on("198.51.100.7:443"));
        assert!(!proxy.answers_on(Err(std::io::ErrorKind::NotConnected.into())));
    }
}
