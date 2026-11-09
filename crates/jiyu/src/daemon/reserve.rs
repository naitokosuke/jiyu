//! Holding the port a project's unified origin names (ADR 0008).
//!
//! The number is held so that no dev server takes it: one that did would
//! serve the browser directly, with no header of jiyu's on the path, and
//! the rewrite the project asked for would silently not apply. Both
//! loopbacks are taken, because a browser that resolved `localhost` the
//! other way would otherwise reach the dev server after all.
//!
//! Taken once, at the daemon's start, and held until it stops — as the
//! fallback ports are (`crate::config`). A declaration added to the config
//! later is taken at the next start.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};

use jiyu_core::reserve::{Declaration, declared};
use jiyu_core::view::{Holder, ReservedPort, Standing};
use tokio::net::TcpListener;

/// Takes every port the config declares, and says what became of each.
///
/// The ports it ends up holding come back as well, because that is what
/// detection has to know: a listener on one of them gets no URL, and
/// nothing but a port actually held may take a URL away (`jiyu_core::judge`).
pub async fn take(
    config: &crate::config::Config,
    routes: &jiyu_proxy::SharedRoutes,
) -> (Vec<ReservedPort>, BTreeMap<u16, String>) {
    let mut rows = Vec::new();
    let mut held = BTreeMap::new();
    for Declaration {
        port,
        project,
        lost_to,
    } in declared(&config.rewrites())
    {
        if let Some(to) = lost_to {
            tracing::warn!(
                port,
                %project,
                holder = %to,
                "two projects declare this unified origin; the first by name holds it"
            );
            rows.push(ReservedPort {
                port,
                project,
                standing: Standing::Lost { to },
            });
            continue;
        }
        let standing = match bind(port).await {
            Ok(listeners) => {
                for listener in listeners {
                    tokio::spawn(jiyu_proxy::serve_reserved(
                        listener,
                        routes.clone(),
                        port,
                        project.clone(),
                    ));
                }
                tracing::info!(port, %project, "holding the port of this project's unified origin");
                held.insert(port, project.clone());
                Standing::Held
            }
            Err(err) => {
                let by = holder(port);
                tracing::warn!(
                    port,
                    %project,
                    %err,
                    pid = by.as_ref().map(|h| h.pid),
                    "the port of this project's unified origin is taken; jiyu is not taking it"
                );
                Standing::Taken { by }
            }
        };
        rows.push(ReservedPort {
            port,
            project,
            standing,
        });
    }
    (rows, held)
}

/// Both loopbacks or neither: a reservation on one of them leaves the
/// other to a dev server, and then which of the two answers is the
/// browser's to decide (ADR 0008). The `?` drops whatever was bound first,
/// which releases it.
async fn bind(port: u16) -> std::io::Result<Vec<TcpListener>> {
    let mut listeners = Vec::new();
    for addr in [
        SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
    ] {
        listeners.push(TcpListener::bind(addr).await?);
    }
    Ok(listeners)
}

/// Who has it instead. `None` for a process of another user, whose
/// sockets macOS says nothing about without privilege, which is why the
/// report says "could not see" rather than "nobody".
fn holder(port: u16) -> Option<Holder> {
    jiyu_platform::listen::listening_tcp()
        .unwrap_or_default()
        .into_iter()
        .find(|socket| {
            socket.addr.port() == port
                && (socket.addr.ip().is_loopback() || socket.addr.ip().is_unspecified())
        })
        .map(|socket| Holder {
            pid: socket.pid,
            process_name: crate::doctor::ports::program(&socket),
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::IpAddr;

    #[tokio::test]
    async fn a_port_already_taken_is_left_where_it_is() {
        let other = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = other.local_addr().unwrap().port();
        let err = bind(port).await.expect_err("jiyu does not take it");
        assert_eq!(err.kind(), std::io::ErrorKind::AddrInUse);

        // Port 0 is free on both loopbacks without releasing anything
        // first, so what comes back is the shape of a reservation alone.
        let held = bind(0).await.expect("both loopbacks have a free port");
        let ips: Vec<_> = held.iter().map(|l| l.local_addr().unwrap().ip()).collect();
        assert_eq!(
            ips,
            [IpAddr::from(Ipv4Addr::LOCALHOST), Ipv6Addr::LOCALHOST.into()],
            "both loopbacks, or the other one is left open"
        );
    }

    #[tokio::test]
    async fn one_loopback_alone_is_not_a_reservation() {
        let six = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await.unwrap();
        let port = six.local_addr().unwrap().port();

        // An error, not the v4 half alone: the half this attempt had
        // already bound stays inside `bind` and is dropped there, so no
        // reservation that does not exist holds it.
        let err = bind(port).await.expect_err("one loopback is not enough");
        assert_eq!(err.kind(), std::io::ErrorKind::AddrInUse);
    }
}
