//! The proxy the browser `jiyu browser` starts sends its HTTPS through
//! (ADR 0013, ADR 0039).
//!
//! A `CONNECT` to a domain an approved project config declares is answered
//! with TLS under the browser's CA, and each request in it is carried to
//! the real domain over TLS checked against the OS's CAs. Every other
//! `CONNECT` is a tunnel jiyu does not look into.

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use http_body_util::BodyExt;
use hyper::body::Incoming;
use hyper::client::conn::http1::SendRequest;
use hyper::header::{self, HeaderMap, HeaderName};
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode, Uri, Version};
use hyper_util::rt::TokioIo;
use jiyu_core::proxy as decide;
use jiyu_core::unified::{Route, UnifiedOrigin};
use jiyu_pki::Authority;
use rustls::pki_types::ServerName;
use rustls::sign::CertifiedKey;
use rustls::{ClientConfig, ServerConfig};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::OnceCell;
use tokio_rustls::{TlsAcceptor, TlsConnector};

use crate::accept::Patience;
use crate::forward::{
    Body, Millis, Proxy, empty, header_text, path_and_query, reflect_origin, server_config, splice,
    strip_hop_by_hop, text, wants_upgrade,
};
use crate::limits::{Slots, accept, http1_builder};
use crate::owner::OwnerCheck;

/// An API on the internet is further away than a dev server on loopback.
pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const LEAF_LIMIT: usize = 256;
const CA_RECHECK: Duration = Duration::from_secs(3);

/// The CAs a server outside this machine is checked against, in PEM.
pub type Roots = Arc<dyn Fn() -> io::Result<String> + Send + Sync>;

pub struct Intercept {
    /// Whether an approved project config declares the host, asked at
    /// every `CONNECT` so that a config changed or approved since counts
    /// from the next connection on.
    pub is_target: Box<dyn Fn(&str) -> bool + Send + Sync>,
    pub ca_dir: PathBuf,
    /// The CAs the real domains are checked against, in PEM; read when
    /// the first target is asked for.
    pub upstream_roots: Roots,
    pub is_own_client: OwnerCheck,
}

struct State {
    proxy: Arc<Proxy>,
    parts: Intercept,
    leaves: Mutex<Option<Leaves>>,
    unreadable_ca_said: AtomicBool,
    upstream_tls: OnceCell<Arc<ClientConfig>>,
    announced: Mutex<HashSet<String>>,
}

struct Leaves {
    authority: Authority,
    issued: HashMap<String, jiyu_pki::ca::Leaf>,
    checked: Instant,
}

type Upstream = tokio::sync::Mutex<Option<SendRequest<Body>>>;

pub async fn serve_intercept(listener: TcpListener, proxy: Arc<Proxy>, intercept: Intercept) {
    let state = Arc::new(State {
        proxy,
        parts: intercept,
        leaves: Mutex::new(None),
        unreadable_ca_said: AtomicBool::new(false),
        upstream_tls: OnceCell::new(),
        announced: Mutex::new(HashSet::new()),
    });
    let limits = state.proxy.limits;
    let slots = Slots::new(&limits);
    let mut patience = Patience::default();
    loop {
        let (stream, peer) = accept(&listener, &slots, &mut patience).await;
        let state = state.clone();
        tokio::spawn(async move {
            if !state.comes_from_this_user(stream.local_addr(), peer).await {
                return;
            }
            let service = service_fn(move |req| {
                let state = state.clone();
                async move { Ok::<_, Infallible>(state.connect(req).await) }
            });
            if let Err(err) = http1_builder(&limits)
                .serve_connection(TokioIo::new(stream), service)
                .with_upgrades()
                .await
            {
                tracing::debug!(%err, %peer, "a connection from the browser ended with an error");
            }
        });
    }
}

impl State {
    async fn comes_from_this_user(&self, local: io::Result<SocketAddr>, peer: SocketAddr) -> bool {
        let check = self.parts.is_own_client.clone();
        let own = match local {
            Ok(local) => tokio::task::spawn_blocking(move || check(local, peer))
                .await
                .unwrap_or(false),
            Err(_) => false,
        };
        if !own {
            tracing::warn!(
                %peer,
                "a process of another user, or one whose owner cannot be read, connected to the port the browser `jiyu browser` starts sends its HTTPS to, so the connection is closed unread"
            );
        }
        own
    }

    async fn connect(self: Arc<Self>, mut req: Request<Incoming>) -> Response<Body> {
        if req.method() != Method::CONNECT {
            return text(
                StatusCode::METHOD_NOT_ALLOWED,
                "This port carries the HTTPS of the browser `jiyu browser` started, and nothing else.\n",
            );
        }
        let Some((host, port)) = target_of(req.uri()) else {
            return text(StatusCode::BAD_REQUEST, "CONNECT names no host and port.\n");
        };
        let upgrade = hyper::upgrade::on(&mut req);
        if (self.parts.is_target)(&host)
            && let Some(leaf) = self.leaf_for(&host)
        {
            self.announce(&host);
            tokio::spawn(async move {
                match upgrade.await {
                    Ok(upgraded) => self.intercept(TokioIo::new(upgraded), host, port, leaf).await,
                    Err(err) => tracing::debug!(%err, "the browser's CONNECT was not upgraded"),
                }
            });
            return Response::new(empty());
        }
        let mut upstream =
            match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect((host.as_str(), port))).await {
                Ok(Ok(stream)) => stream,
                Ok(Err(err)) => {
                    return text(
                        StatusCode::BAD_GATEWAY,
                        &format!("{host}:{port} could not be reached: {err}\n"),
                    );
                }
                Err(_) => {
                    return text(
                        StatusCode::GATEWAY_TIMEOUT,
                        &format!("{host}:{port} did not answer.\n"),
                    );
                }
            };
        tokio::spawn(async move {
            if let Ok(upgraded) = upgrade.await {
                let _ = tokio::io::copy_bidirectional(&mut TokioIo::new(upgraded), &mut upstream).await;
            }
        });
        Response::new(empty())
    }

    /// `None` while the browser's CA cannot be read, which leaves the
    /// domain to a plain tunnel: the browser still works, without the
    /// interception, and the log says why once.
    fn leaf_for(&self, host: &str) -> Option<Arc<CertifiedKey>> {
        self.leaf_for_at(host, Instant::now())
    }

    fn leaf_for_at(&self, host: &str, now: Instant) -> Option<Arc<CertifiedKey>> {
        let mut leaves = self
            .leaves
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let due = leaves
            .as_ref()
            .is_none_or(|leaves| now.saturating_duration_since(leaves.checked) >= CA_RECHECK);
        if due {
            match Authority::load(&self.parts.ca_dir) {
                Ok(authority) => match leaves.as_mut() {
                    Some(kept)
                        if kept.authority.root() == authority.root()
                            && kept.authority.intermediate() == authority.intermediate() =>
                    {
                        kept.checked = now;
                    }
                    kept => {
                        if kept.is_some() {
                            tracing::info!(
                                "the browser's CA was made again, so intercepted domains now get certificates under the new one"
                            );
                        }
                        *leaves = Some(Leaves {
                            authority,
                            issued: HashMap::new(),
                            checked: now,
                        });
                    }
                },
                Err(err) => {
                    let Some(kept) = leaves.as_mut() else {
                        if !self.unreadable_ca_said.swap(true, Ordering::Relaxed) {
                            tracing::warn!(%err, %host, "the browser's CA cannot be read, so nothing is intercepted; `jiyu browser` makes it");
                        }
                        return None;
                    };
                    kept.checked = now;
                }
            }
        }
        let leaves = leaves.as_mut()?;
        if let Some(leaf) = leaves.issued.get(host)
            && leaf.still_good()
        {
            return Some(leaf.key.clone());
        }
        let leaf = match leaves.authority.issue(host) {
            Ok(leaf) => leaf,
            Err(err) => {
                tracing::warn!(%err, %host, "issuing a certificate for an intercepted domain failed");
                return None;
            }
        };
        if leaves.issued.len() >= LEAF_LIMIT {
            leaves.issued.clear();
        }
        let key = leaf.key.clone();
        leaves.issued.insert(host.to_owned(), leaf);
        Some(key)
    }

    /// Once per domain and daemon: a request that went through interception
    /// differs from what production sees, and the log is where that is
    /// always to be found (requirements: 設定と可視化).
    fn announce(&self, host: &str) {
        let mut announced = self
            .announced
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if announced.insert(host.to_owned()) {
            tracing::info!(%host, "intercepting this domain in the browser `jiyu browser` started, as an approved project config declares");
        }
    }

    async fn intercept(
        self: Arc<Self>,
        io: TokioIo<hyper::upgrade::Upgraded>,
        host: String,
        port: u16,
        leaf: Arc<CertifiedKey>,
    ) {
        let acceptor = TlsAcceptor::from(leaf_config(leaf));
        let tls = match tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(io)).await {
            Ok(Ok(tls)) => tls,
            Ok(Err(err)) => return tracing::debug!(%err, %host, "the browser's TLS handshake failed"),
            Err(_) => return tracing::debug!(%host, "the browser's TLS handshake timed out"),
        };
        let upstream: Arc<Upstream> = Arc::new(tokio::sync::Mutex::new(None));
        let builder = http1_builder(&self.proxy.limits);
        let service = service_fn(move |req| {
            let state = self.clone();
            let host = host.clone();
            let upstream = upstream.clone();
            async move { Ok::<_, Infallible>(state.carry(req, &host, port, &upstream).await) }
        });
        if let Err(err) = builder
            .serve_connection(TokioIo::new(tls), service)
            .with_upgrades()
            .await
        {
            tracing::debug!(%err, "an intercepted connection ended with an error");
        }
    }

    async fn carry(
        &self,
        mut req: Request<Incoming>,
        host: &str,
        port: u16,
        upstream: &Upstream,
    ) -> Response<Body> {
        let started = Instant::now();
        let asked = format!("{} {}", req.method(), req.uri().path());
        let upgrade = wants_upgrade(req.headers());
        let client_upgrade = upgrade.then(|| hyper::upgrade::on(&mut req));
        let cors = (!upgrade)
            .then(|| req.headers().get(header::ORIGIN))
            .flatten()
            .and_then(|origin| crate::cors::Asked::of(&req, origin, |origin| self.proxy.serves(origin)));
        let (mut parts, body) = req.into_parts();
        let browser_origin = parts.headers.get(header::ORIGIN).cloned();
        let rewrote = !upgrade && self.present_unified_origin(host, parts.uri.path(), &mut parts.headers);
        strip_hop_by_hop(&mut parts.headers, upgrade);
        parts.uri = Uri::try_from(path_and_query(&parts.uri)).unwrap_or_else(|_| Uri::from_static("/"));
        parts.version = Version::HTTP_11;
        let request = Request::from_parts(parts, body.boxed());

        let mut res = match self.send(upstream, host, port, request).await {
            Ok(res) => res,
            Err(err) => {
                tracing::info!(%host, ms = %Millis(started.elapsed()), %err, "{asked} -> 502 from jiyu");
                return text(
                    StatusCode::BAD_GATEWAY,
                    &format!("jiyu could not carry this to {host}: {err}\n"),
                );
            }
        };
        if self.proxy.log_requests.load(Ordering::Relaxed) {
            tracing::info!(%host, ms = %Millis(started.elapsed()), "{asked} -> {} from {host}", res.status().as_u16());
        }
        if res.status() == StatusCode::SWITCHING_PROTOCOLS
            && let Some(client_upgrade) = client_upgrade
        {
            return splice(client_upgrade, res, self.proxy.closed(), drop);
        }
        strip_hop_by_hop(res.headers_mut(), false);
        if rewrote && let Some(origin) = &browser_origin {
            reflect_origin(res.headers_mut(), origin);
        }
        if let Some(asked) = &cors {
            self.proxy
                .cors()
                .judge_intercepted(host, asked, res.status(), res.headers());
        }
        res.map(BodyExt::boxed)
    }

    /// A page jiyu serves calling the API's own domain: the API is shown
    /// the unified origin of the page's project when it takes the domain
    /// route (ADR 0008, ADR 0035), or else the origin a rewrite pins for
    /// this API, as it is on the route through the dev server. Whether it
    /// changed anything.
    fn present_unified_origin(&self, host: &str, path: &str, headers: &mut HeaderMap) -> bool {
        let read = |name: HeaderName| header_text(headers, name).map(str::to_owned);
        let (origin, referer) = (read(header::ORIGIN), read(header::REFERER));
        let Some(provenance) = decide::provenance(origin.as_deref(), referer.as_deref()) else {
            return false;
        };
        // Only for a page jiyu itself serves: another site's request to the
        // API must not be shown the origin the API trusts.
        if !self.proxy.serves(provenance) {
            return false;
        }
        let Some(page) = decide::origin_host(provenance) else {
            return false;
        };
        let unified = self
            .proxy
            .unified
            .load()
            .get(&page)
            .filter(|unified| unified.route == Route::Domain)
            .and_then(UnifiedOrigin::origin)
            .map(str::to_owned);
        let presented = if let Some(unified) = unified {
            jiyu_core::unified::present(&unified, origin.as_deref(), referer.as_deref())
        } else {
            let rewrite = self.proxy.rewrites.load().for_host(&page).cloned().or_else(|| {
                let api = jiyu_core::cors::api_of(&page, host, path);
                self.proxy.approved.load().rewrite_for(&page, &api).cloned()
            });
            let Some(rewrite) = rewrite else {
                return false;
            };
            decide::present(&rewrite, origin.as_deref(), referer.as_deref())
        };
        let Some(presented) = presented else {
            return false;
        };
        self.proxy.present(host, headers, presented)
    }

    async fn send(
        &self,
        upstream: &Upstream,
        host: &str,
        port: u16,
        request: Request<Body>,
    ) -> Result<Response<Incoming>, String> {
        let mut sender = upstream.lock().await;
        if sender.as_ref().is_none_or(SendRequest::is_closed) {
            *sender = Some(self.open(host, port).await?);
        }
        let sender = sender.as_mut().expect("opened above");
        sender.ready().await.map_err(|err| err.to_string())?;
        sender.send_request(request).await.map_err(|err| err.to_string())
    }

    async fn open(&self, host: &str, port: u16) -> Result<SendRequest<Body>, String> {
        let config = self
            .upstream_tls
            .get_or_try_init(|| client_config(self.parts.upstream_roots.clone()))
            .await?
            .clone();
        let tcp = match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect((host, port))).await {
            Ok(Ok(tcp)) => tcp,
            Ok(Err(err)) => return Err(err.to_string()),
            Err(_) => return Err("it did not answer".to_owned()),
        };
        let name = ServerName::try_from(host.to_owned()).map_err(|err| err.to_string())?;
        let tls = shake_hands(config, name, tcp).await?;
        let (sender, conn) = hyper::client::conn::http1::Builder::new()
            .max_headers(crate::limits::UPSTREAM_HEADER_COUNT)
            .handshake(TokioIo::new(tls))
            .await
            .map_err(|err| err.to_string())?;
        tokio::spawn(async move {
            if let Err(err) = conn.with_upgrades().await {
                tracing::debug!(%err, "a connection to an intercepted domain ended with an error");
            }
        });
        Ok(sender)
    }
}

async fn shake_hands(
    config: Arc<ClientConfig>,
    name: ServerName<'static>,
    tcp: TcpStream,
) -> Result<tokio_rustls::client::TlsStream<TcpStream>, String> {
    tokio::time::timeout(HANDSHAKE_TIMEOUT, TlsConnector::from(config).connect(name, tcp))
        .await
        .map_err(|_| "its TLS handshake did not finish".to_owned())?
        .map_err(|err| err.to_string())
}

/// The host and port of a `CONNECT`, with an IPv6 literal unbracketed.
fn target_of(uri: &Uri) -> Option<(String, u16)> {
    let authority = uri.authority()?;
    let host = authority
        .host()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    Some((host, authority.port_u16()?))
}

/// HTTP/1.1 only, so that each request arrives on a connection of its own
/// domain and goes out on one.
fn leaf_config(leaf: Arc<CertifiedKey>) -> Arc<ServerConfig> {
    server_config(
        Arc::new(rustls::sign::SingleCertAndKey::from(leaf)),
        &[b"http/1.1"],
    )
}

/// Read off the runtime's threads: the OS is asked about each CA, which
/// can take a while.
pub async fn client_config(roots: Roots) -> Result<Arc<ClientConfig>, String> {
    let pem = tokio::task::spawn_blocking(move || roots())
        .await
        .map_err(|err| err.to_string())?
        .map_err(|err| format!("the OS's CAs could not be read: {err}"))?;
    let mut config = jiyu_pki::outbound::client_config(&pem)?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_connect_names_its_host_and_port() {
        let uri = |text: &str| Uri::try_from(text).unwrap();
        assert_eq!(
            target_of(&uri("API.Example.com.:443")),
            Some(("api.example.com".to_owned(), 443))
        );
        assert_eq!(target_of(&uri("[::1]:8443")), Some(("::1".to_owned(), 8443)));
        assert_eq!(target_of(&uri("/path")), None);
    }

    fn state(ca_dir: &std::path::Path) -> State {
        State {
            proxy: Arc::new(Proxy::new(crate::routes::shared(crate::Routes::default()))),
            parts: Intercept {
                is_target: Box::new(|_| true),
                ca_dir: ca_dir.to_owned(),
                upstream_roots: Arc::new(|| Ok(String::new())),
                is_own_client: Arc::new(|_, _| true),
            },
            leaves: Mutex::new(None),
            unreadable_ca_said: AtomicBool::new(false),
            upstream_tls: OnceCell::new(),
            announced: Mutex::new(HashSet::new()),
        }
    }

    #[test]
    fn an_unreadable_ca_leaves_the_domain_to_a_tunnel_and_is_said_once() {
        let dir = tempfile::tempdir().unwrap();
        let state = state(dir.path());
        let said = |state: &State| {
            crate::logged::lines_about("the browser's CA cannot be read", || {
                assert!(state.leaf_for("api.example.com").is_none());
            })
        };

        assert_eq!(said(&state), 1);
        assert_eq!(said(&state), 0);
    }

    #[test]
    fn each_domain_keeps_its_certificate_while_others_are_issued() {
        let dir = tempfile::tempdir().unwrap();
        jiyu_pki::ca::generate_browser(dir.path()).unwrap();
        let state = state(dir.path());

        let api = state.leaf_for("api.example.com").expect("a certificate");
        let auth = state.leaf_for("auth.example.com").expect("a certificate");
        assert!(!Arc::ptr_eq(&api, &auth));
        let again = state.leaf_for("api.example.com").expect("a certificate");
        assert!(Arc::ptr_eq(&api, &again), "the one issued before is kept");
    }

    #[test]
    fn a_browser_ca_made_again_is_followed_and_one_that_cannot_be_read_keeps_the_last() {
        let dir = tempfile::tempdir().unwrap();
        let ca = dir.path().join("browser-ca");
        jiyu_pki::ca::generate_browser(&ca).unwrap();
        let state = state(&ca);
        let start = Instant::now();
        let issued_under = |leaf: &Arc<CertifiedKey>| leaf.cert[1].clone();

        let first = state
            .leaf_for_at("api.example.com", start)
            .expect("a certificate");
        let old = Authority::load(&ca).unwrap().intermediate().clone();
        assert_eq!(issued_under(&first), old);

        std::fs::remove_dir_all(&ca).unwrap();
        jiyu_pki::ca::generate_browser(&ca).unwrap();
        let new = Authority::load(&ca).unwrap().intermediate().clone();
        assert_ne!(new, old);

        let soon = state
            .leaf_for_at("api.example.com", start)
            .expect("a certificate");
        assert!(
            Arc::ptr_eq(&first, &soon),
            "the CA is looked at again only now and then"
        );

        let said = crate::logged::lines_about("the browser's CA was made again", || {
            let later = state
                .leaf_for_at("api.example.com", start + CA_RECHECK)
                .expect("a certificate");
            assert_eq!(
                issued_under(&later),
                new,
                "the leaf is issued again under the new CA"
            );
        });
        assert_eq!(said, 1);

        std::fs::remove_dir_all(&ca).unwrap();
        let kept = state
            .leaf_for_at("auth.example.com", start + CA_RECHECK * 2)
            .expect("the CA already loaded keeps being used");
        assert_eq!(issued_under(&kept), new);
    }

    #[test]
    fn past_the_limit_the_kept_certificates_are_dropped_and_each_domain_still_gets_one() {
        let dir = tempfile::tempdir().unwrap();
        jiyu_pki::ca::generate_browser(dir.path()).unwrap();
        let state = state(dir.path());
        let kept = |state: &State| {
            state
                .leaves
                .lock()
                .unwrap()
                .as_ref()
                .map_or_default(|leaves| leaves.issued.len())
        };

        let first = state.leaf_for("d0.example.com").expect("a certificate");
        {
            let mut leaves = state.leaves.lock().unwrap();
            let leaves = leaves.as_mut().unwrap();
            let not_after = leaves.issued["d0.example.com"].not_after;
            let not_before = leaves.issued["d0.example.com"].not_before;
            for n in 1..LEAF_LIMIT - 1 {
                leaves.issued.insert(
                    format!("d{n}.example.com"),
                    jiyu_pki::ca::Leaf {
                        key: first.clone(),
                        not_before,
                        not_after,
                    },
                );
            }
        }
        let last = format!("d{}.example.com", LEAF_LIMIT - 1);
        state.leaf_for(&last).expect("a certificate");
        assert_eq!(kept(&state), LEAF_LIMIT);

        state
            .leaf_for("over.example.com")
            .expect("a certificate past the limit");
        assert_eq!(kept(&state), 1);
        let again = state.leaf_for("d0.example.com").expect("a certificate");
        assert!(!Arc::ptr_eq(&first, &again), "a dropped domain is issued afresh");
        assert_eq!(kept(&state), 2);
    }

    #[test]
    fn a_domain_is_announced_once() {
        let dir = tempfile::tempdir().unwrap();
        let state = state(dir.path());
        let announced = crate::logged::lines_about("intercepting this domain", || {
            state.announce("api.example.com");
            state.announce("api.example.com");
            state.announce("auth.example.com");
        });
        assert_eq!(announced, 2);
    }

    #[tokio::test]
    async fn the_oss_cas_that_cannot_be_read_are_said_to_be_unreadable() {
        let err = client_config(Arc::new(|| Err(io::Error::other("no keychain"))))
            .await
            .unwrap_err();
        assert_eq!(err, "the OS's CAs could not be read: no keychain");
    }

    #[tokio::test]
    async fn a_bundle_with_no_certificate_in_it_leaves_nothing_to_check_against() {
        let err = client_config(Arc::new(|| Ok("not a certificate".to_owned())))
            .await
            .unwrap_err();
        assert_eq!(err, "there are no CAs to check it against");
    }

    #[tokio::test]
    async fn the_real_domains_are_spoken_to_in_http_1_1() {
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let pem = cert.cert.pem();
        let config = client_config(Arc::new(move || Ok(pem.clone()))).await.unwrap();
        assert_eq!(config.alpn_protocols, [b"http/1.1".to_vec()]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_real_domain_that_takes_the_connection_and_never_answers_the_handshake_is_given_up_on() {
        let pem = rcgen::generate_simple_self_signed(vec!["localhost".into()])
            .unwrap()
            .cert
            .pem();
        let config = client_config(Arc::new(move || Ok(pem.clone()))).await.unwrap();
        let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tcp = TcpStream::connect(silent.local_addr().unwrap()).await.unwrap();

        let started = tokio::time::Instant::now();
        let shaken = tokio::time::timeout(
            HANDSHAKE_TIMEOUT * 2,
            shake_hands(config, ServerName::try_from("localhost").unwrap(), tcp),
        )
        .await
        .expect("a handshake nobody answers is given up on, not waited for forever");
        let Err(err) = shaken else {
            panic!("a handshake nobody answers opened a connection");
        };
        assert_eq!(err, "its TLS handshake did not finish");
        assert!(started.elapsed() >= HANDSHAKE_TIMEOUT);
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

        #[test]
        fn a_connect_names_its_host_lowercased_and_its_port(
            host in prop_oneof![
                "[A-Za-z][A-Za-z0-9-]{0,9}(\\.[A-Za-z0-9-]{1,10}){0,3}",
                Just("[::1]".to_owned()),
                Just("127.0.0.1".to_owned()),
            ],
            port in any::<u16>(),
        ) {
            let uri: Uri = format!("{host}:{port}").parse().unwrap();
            let expected = host.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
            prop_assert_eq!(target_of(&uri), Some((expected, port)));
        }

        #[test]
        fn any_connect_target_is_read_without_panicking(target in "[ -~]{0,30}") {
            if let Ok(uri) = target.parse::<Uri>() {
                let _ = target_of(&uri);
            }
        }
    }
}
