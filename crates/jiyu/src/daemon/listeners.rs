//! Where the proxy listens: the sockets launchd hands over, or jiyu's own
//! on the unprivileged ports (ADR 0006), and the TLS settings for them.

use std::path::Path;
use std::sync::Arc;

use tokio::net::TcpListener;

/// The unprivileged `port` on both loopbacks, since an assigned name may
/// resolve to either (ADR 0003).
pub fn fallback_addrs(port: u16) -> [String; 2] {
    [format!("127.0.0.1:{port}"), format!("[::1]:{port}")]
}

/// The standard-port sockets launchd bound for the `name` entry of the
/// `LaunchAgent`, or, when the daemon was not started that way, its own
/// listeners on the unprivileged `fallback` addresses (ADR 0006). The flag
/// tells whether they are the standard ports.
///
/// Each address that cannot be bound is logged: a proxy that cannot listen
/// on one address must not stop the rest of the daemon.
pub async fn take(name: &str, fallback: &[String]) -> (Vec<TcpListener>, bool) {
    let from_launchd = match jiyu_platform::launchd::activate_sockets(name) {
        Ok(sockets) => sockets,
        Err(err) => {
            tracing::error!(%name, %err, "taking the sockets from launchd failed");
            Vec::new()
        }
    };
    if from_launchd.is_empty() {
        return (bind_all(fallback).await, false);
    }
    let listeners = from_launchd
        .into_iter()
        .filter_map(|socket| match TcpListener::from_std(socket) {
            Ok(listener) => {
                if let Ok(addr) = listener.local_addr() {
                    tracing::info!(%addr, "proxy listening on a socket from launchd");
                }
                Some(listener)
            }
            Err(err) => {
                tracing::error!(%err, "using a socket from launchd failed");
                None
            }
        })
        .collect();
    (listeners, true)
}

async fn bind_all(addrs: &[String]) -> Vec<TcpListener> {
    let mut listeners = Vec::new();
    for addr in addrs {
        match TcpListener::bind(addr).await {
            Ok(listener) => {
                tracing::info!(%addr, "proxy listening");
                listeners.push(listener);
            }
            Err(err) => tracing::error!(%addr, %err, "the proxy could not listen"),
        }
    }
    listeners
}

/// Loads the CA from `dir`, creating it first if there is none, and builds
/// the TLS settings that issue leaves for jiyu's names.
///
/// Creating the CA needs no privileges; trusting it is `jiyu trust`'s job.
///
/// The resolver comes back alongside the settings rustls was given, because
/// it is the one part of them that can still be changed afterwards: the CA
/// it signs with is replaced when the one on disk is (see `follow_ca`).
pub fn tls_config(
    dir: &Path,
    routes: jiyu_proxy::SharedRoutes,
    tld: crate::tld::Tld,
) -> anyhow::Result<(Arc<rustls::ServerConfig>, Arc<jiyu_pki::Resolver>)> {
    crate::ca::ensure(dir, tld)?;
    let authority = jiyu_pki::Authority::load(dir)?;
    let resolver = Arc::new(jiyu_pki::Resolver::new(authority, tld.as_str(), move |host| {
        routes.load().get(host).is_some()
    }));
    Ok((jiyu_proxy::tls_config(resolver.clone()), resolver))
}
