//! The upstreams an approved project config sends a path of the worktree's
//! names to, in place of the dev server (ADR 0041). Where to send a request
//! is `jiyu_core::forward`'s to decide; this sends it.
//!
//! Unlike a dev server, which detection found listening on loopback, such
//! an upstream can be anywhere, so its certificate is checked against the
//! CAs the OS trusts, as the interception checks the real domains
//! ([`crate::intercept`]).

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::http::uri::Scheme;
use hyper::{Response, StatusCode, Uri};
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use jiyu_core::forward::Forward;
use tokio::sync::OnceCell;
use tower_service::Service;

use super::{Body, Proxy, path_and_query, text};
use crate::intercept::{self, Roots};

pub(super) type OutsideClient = Client<Bounded, Body>;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

const CONNECT_LIMIT: Duration = intercept::CONNECT_TIMEOUT.saturating_add(HANDSHAKE_TIMEOUT);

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
                .get_or_init(|| async { client(no_certificates(), CONNECT_LIMIT) })
                .await);
        }
        self.client
            .get_or_try_init(|| async {
                let roots = self.roots.clone().ok_or("there are no CAs to check it against")?;
                Ok(client(intercept::client_config(roots).await?, CONNECT_LIMIT))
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

fn client(config: std::sync::Arc<rustls::ClientConfig>, limit: Duration) -> OutsideClient {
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
        .build(Bounded {
            inner: connector,
            limit,
        })
}

type Error = Box<dyn std::error::Error + Send + Sync>;

#[derive(Clone)]
pub(super) struct Bounded {
    inner: HttpsConnector<HttpConnector>,
    limit: Duration,
}

impl Service<Uri> for Bounded {
    type Response = <HttpsConnector<HttpConnector> as Service<Uri>>::Response;
    type Error = Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, uri: Uri) -> Self::Future {
        let connecting = self.inner.call(uri);
        let limit = self.limit;
        Box::pin(async move {
            match tokio::time::timeout(limit, connecting).await {
                Ok(connected) => connected,
                Err(_) => Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "connecting to the upstream did not finish within {} s",
                        limit.as_secs_f32()
                    ),
                )
                .into()),
            }
        })
    }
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
            Some(Forward::NotAUrl(upstream)) => {
                return Way::Answer(not_a_url(host, &without_userinfo(upstream)));
            }
            Some(Forward::Climbs) => return Way::Answer(climbs(host)),
        };
        let Ok(uri) = Uri::try_from(url.as_str()) else {
            return Way::Answer(not_a_url(
                host,
                &without_userinfo(jiyu_core::forward::origin(&url)),
            ));
        };
        if uri
            .authority()
            .is_some_and(|authority| authority.as_str().contains('@'))
        {
            return Way::Answer(credentials_in_url(host, &named(&uri)));
        }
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

fn climbs(host: &str) -> Response<Body> {
    tracing::info!(%host, "a forwarded path names a segment above the upstream's path");
    text(
        StatusCode::BAD_REQUEST,
        "The path has a `.` or `..` segment, which jiyu does not forward.\n",
    )
}

fn credentials_in_url(host: &str, upstream: &str) -> Response<Body> {
    tracing::info!(%host, upstream, "the approved project config forwards this path to a URL with credentials in it");
    text(
        StatusCode::BAD_GATEWAY,
        &format!(
            "The approved project config forwards this path to {upstream} with a user name or password written into the URL, which jiyu does not send.\n"
        ),
    )
}

fn without_userinfo(url: &str) -> String {
    let start = url.find("://").map_or(0, |at| at + 3);
    let end = url[start..]
        .find(['/', '?', '#'])
        .map_or(url.len(), |at| start + at);
    match url[start..end].rfind('@') {
        Some(at) => format!("{}{}", &url[..start], &url[start + at + 1..]),
        None => url.to_owned(),
    }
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
    without_userinfo(jiyu_core::forward::origin(&uri.to_string()))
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use hyper::{Request, Uri};
    use rustls::ClientConfig;
    use tokio::net::TcpListener;

    use super::super::empty;
    use super::*;

    fn config() -> Arc<ClientConfig> {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        Arc::new(
            ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates(rustls::RootCertStore::empty())
                .with_no_client_auth(),
        )
    }

    #[tokio::test]
    async fn an_upstream_that_never_finishes_the_handshake_is_given_up_on() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let limit = Duration::from_millis(300);
        let client = client(config(), limit);
        let uri = Uri::try_from(format!("https://{addr}/")).unwrap();
        let request = Request::get(uri).body(empty()).unwrap();

        let started = Instant::now();
        let answer = tokio::time::timeout(Duration::from_secs(5), client.request(request))
            .await
            .expect("the connect gives up on its own, well before the test's deadline");
        let err = answer.expect_err("nothing answered the handshake");
        assert!(err.is_connect(), "{err:?}");
        let source = std::error::Error::source(&err)
            .expect("a connect that gave up says why")
            .to_string();
        assert!(
            source.contains("connecting to the upstream did not finish within"),
            "{source}"
        );
        assert!(started.elapsed() >= limit, "{:?}", started.elapsed());
        drop(listener);
    }

    #[test]
    fn userinfo_is_left_out_of_what_names_an_upstream() {
        for (url, shown) in [
            ("https://user:secret@api.example.com", "https://api.example.com"),
            (
                "https://user:secret@api.example.com/v1?key=1",
                "https://api.example.com/v1?key=1",
            ),
            (
                "https://a@b:c@api.example.com:8443/x",
                "https://api.example.com:8443/x",
            ),
            ("user:secret@api.example.com/v1", "api.example.com/v1"),
            ("https://api.example.com/@me", "https://api.example.com/@me"),
            ("https://api.example.com?to=a@b", "https://api.example.com?to=a@b"),
            ("dev-api.example.com", "dev-api.example.com"),
        ] {
            assert_eq!(without_userinfo(url), shown, "{url}");
        }
    }

    #[test]
    fn an_upstream_with_credentials_is_named_without_them() {
        let uri = Uri::try_from("https://user:secret@api.example.com/v1/cart").unwrap();
        assert_eq!(named(&uri), "https://api.example.com");
    }
}
