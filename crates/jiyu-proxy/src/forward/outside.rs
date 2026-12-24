//! The upstreams an approved project config sends a path of the worktree's
//! names to, in place of the dev server (ADR 0041). Where to send a request
//! is `jiyu_core::forward`'s to decide; this sends it.
//!
//! Unlike a dev server, which detection found listening on loopback, such
//! an upstream can be anywhere, so its certificate is checked against the
//! CAs the OS trusts, as the interception checks the real domains
//! ([`crate::intercept`]).

use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::http::uri::Scheme;
use hyper::{Response, StatusCode, Uri};
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use jiyu_core::forward::Forward;
use tokio::sync::OnceCell;

use super::{Body, Proxy, path_and_query, text};
use crate::intercept::{self, Roots};

pub(super) type OutsideClient = Client<HttpsConnector<HttpConnector>, Body>;

/// Made on the first forward rather than with the proxy: reading the CAs
/// asks the OS about each one, which nothing needs until a config forwards
/// a path. A failed read is tried again on the next forward.
#[derive(Default)]
pub(super) struct Outside {
    roots: Option<Roots>,
    client: OnceCell<OutsideClient>,
    plain: OnceCell<OutsideClient>,
}

impl Outside {
    pub(super) fn trusting(roots: Roots) -> Self {
        Self {
            roots: Some(roots),
            ..Self::default()
        }
    }

    async fn client_for(&self, uri: &Uri) -> Result<&OutsideClient, String> {
        if uri.scheme() == Some(&Scheme::HTTP) {
            return Ok(self
                .plain
                .get_or_init(|| async { client(no_certificates()) })
                .await);
        }
        self.client
            .get_or_try_init(|| async {
                let roots = self.roots.clone().ok_or("there are no CAs to check it against")?;
                Ok(client(intercept::client_config(roots).await?))
            })
            .await
    }
}

fn no_certificates() -> std::sync::Arc<rustls::ClientConfig> {
    let provider = std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("aws-lc-rs supports the default protocol versions")
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_no_client_auth();
    std::sync::Arc::new(config)
}

fn client(config: std::sync::Arc<rustls::ClientConfig>) -> OutsideClient {
    let mut config = std::sync::Arc::unwrap_or_clone(config);
    // The connector names HTTP/1.1 itself, and refuses a config that has.
    config.alpn_protocols.clear();
    let mut connector = HttpConnector::new();
    connector.set_nodelay(true);
    connector.set_connect_timeout(Some(intercept::CONNECT_TIMEOUT));
    connector.enforce_http(false);
    let connector = hyper_rustls::HttpsConnectorBuilder::new()
        .with_tls_config(config)
        .https_or_http()
        .enable_http1()
        .wrap_connector(connector);
    Client::builder(TokioExecutor::new())
        .http1_max_headers(crate::limits::UPSTREAM_HEADER_COUNT)
        .build(connector)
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
    pub(super) async fn way(&self, host: &str, uri: &Uri) -> Way<'_> {
        let url = match self.approved.load().forward(host, path_and_query(uri)) {
            None => return Way::DevServer,
            Some(Forward::To(url)) => url,
            Some(Forward::NotAUrl(upstream)) => return Way::Answer(not_a_url(host, upstream)),
        };
        let Ok(uri) = Uri::try_from(url.as_str()) else {
            return Way::Answer(not_a_url(host, jiyu_core::forward::origin(&url)));
        };
        match self.outside.client_for(&uri).await {
            Ok(client) => Way::Outside(uri, client),
            Err(err) => {
                let upstream = named(&uri);
                tracing::warn!(%host, %upstream, %err, "the certificates of the upstream a forward names cannot be checked");
                Way::Answer(text(
                    StatusCode::BAD_GATEWAY,
                    &format!("jiyu cannot check the certificate of {upstream}: {err}\n"),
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
