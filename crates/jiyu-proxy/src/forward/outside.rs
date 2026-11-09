//! The upstreams an approved project config sends a path of the worktree's
//! names to, in place of the dev server (ADR 0041). Where to send a request
//! is `jiyu_core::forward`'s to decide; this sends it.
//!
//! Unlike a dev server, which detection found listening on loopback, such
//! an upstream can be anywhere, so its certificate is checked against the
//! system's trust.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::{Response, StatusCode, Uri};
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use jiyu_core::forward::Forward;
use rustls::pki_types::CertificateDer;
use rustls_platform_verifier::Verifier;

use super::{Body, Proxy, text};

/// Longer than a dev server's: the name is looked up, and the server is
/// across a network.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

pub(super) type OutsideClient = Client<HttpsConnector<HttpConnector>, Body>;

/// Made on the first forward rather than with the proxy, because on Linux
/// the verifier reads every certificate the system trusts, which nothing
/// needs until a config forwards a path.
#[derive(Default)]
pub(super) struct Outside {
    roots: Vec<CertificateDer<'static>>,
    client: OnceLock<Result<OutsideClient, String>>,
}

impl Outside {
    pub(super) fn trusting(roots: Vec<CertificateDer<'static>>) -> Self {
        Self {
            roots,
            client: OnceLock::new(),
        }
    }

    fn client(&self) -> Result<&OutsideClient, &str> {
        self.client
            .get_or_init(|| client(&self.roots))
            .as_ref()
            .map_err(String::as_str)
    }
}

fn client(roots: &[CertificateDer<'static>]) -> Result<OutsideClient, String> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = if roots.is_empty() {
        Verifier::new(provider.clone())
    } else {
        Verifier::new_with_extra_roots(roots.iter().cloned(), provider.clone())
    }
    .map_err(|err| err.to_string())?;
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("ring supports the default protocol versions")
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    let mut connector = HttpConnector::new();
    connector.set_nodelay(true);
    connector.set_connect_timeout(Some(CONNECT_TIMEOUT));
    connector.enforce_http(false);
    let connector = hyper_rustls::HttpsConnectorBuilder::new()
        .with_tls_config(config)
        .https_or_http()
        .enable_http1()
        .wrap_connector(connector);
    Ok(Client::builder(TokioExecutor::new()).build(connector))
}

/// Where a request goes, as far as the forwards say.
pub(super) enum Way<'a> {
    DevServer,
    Outside(Uri, &'a OutsideClient),
    /// The config forwards the path, and this is answered in place of the
    /// request.
    Answer(Response<Body>),
}

impl Proxy {
    pub(super) fn way(&self, host: &str, uri: &Uri) -> Way<'_> {
        let asked = uri
            .path_and_query()
            .map_or("/", hyper::http::uri::PathAndQuery::as_str);
        let approved = self.approved.load();
        let url = match approved.forward(host, asked) {
            None => return Way::DevServer,
            Some(Forward::To(url)) => url,
            Some(Forward::NotAUrl(upstream)) => return Way::Answer(not_a_url(host, upstream)),
        };
        let Ok(uri) = Uri::try_from(url.as_str()) else {
            return Way::Answer(not_a_url(host, jiyu_core::forward::origin(&url)));
        };
        match self.outside.client() {
            Ok(client) => Way::Outside(uri, client),
            Err(err) => {
                tracing::warn!(%host, %err, "the system's trust could not be read for a forward");
                Way::Answer(text(
                    StatusCode::BAD_GATEWAY,
                    &format!("jiyu could not read the certificates the system trusts: {err}\n"),
                ))
            }
        }
    }
}

fn not_a_url(host: &str, upstream: &str) -> Response<Body> {
    tracing::info!(%host, upstream, "the approved project config forwards this path to something that is not a URL");
    text(
        StatusCode::BAD_GATEWAY,
        &format!(
            "The approved project config forwards this path to `{upstream}`, which is not an http or https URL.\n"
        ),
    )
}

/// The upstream is told who it is, as a dev server's proxy tells it with
/// `changeOrigin`. The `X-Forwarded-*` jiyu adds for a dev server are not
/// sent: a deployed server can read `X-Forwarded-For: 127.0.0.1` as a
/// request from its own machine.
pub(super) fn address(headers: &mut HeaderMap, uri: &Uri) {
    for name in ["x-forwarded-for", "x-forwarded-host", "x-forwarded-proto"] {
        headers.remove(name);
    }
    if let Some(authority) = uri.authority()
        && let Ok(value) = HeaderValue::from_str(authority.as_str())
    {
        headers.insert(header::HOST, value);
    }
}

/// What the log and the answer name the upstream by: no path, which can be
/// as private as a query.
pub(super) fn named(uri: &Uri) -> String {
    jiyu_core::forward::origin(&uri.to_string()).to_owned()
}

pub(super) fn not_reached(host: &str, uri: &Uri, err: &hyper_util::client::legacy::Error) -> Response<Body> {
    let mut reason = err.to_string();
    let mut source = std::error::Error::source(err);
    while let Some(cause) = source {
        reason = format!("{reason}: {cause}");
        source = cause.source();
    }
    let upstream = named(uri);
    tracing::info!(%host, %upstream, %reason, "the upstream the approved project config forwards this path to did not answer");
    text(
        StatusCode::BAD_GATEWAY,
        &format!(
            "jiyu could not reach {upstream}, which the approved project config forwards this path to: {reason}\n"
        ),
    )
}
