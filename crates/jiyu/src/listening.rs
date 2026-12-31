use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use jiyu_core::view::{Holder, Standing};
use jiyu_platform::listen::ListeningSocket;

const CONNECT_TIMEOUT: Duration = Duration::from_millis(500);

pub async fn held_now(port: u16, addrs: &[SocketAddr]) -> Standing {
    standing(&listed(&system()).await, port, addrs).await
}

pub(crate) async fn standing(listed: &Listed, port: u16, addrs: &[SocketAddr]) -> Standing {
    let sockets = match listed {
        Ok(sockets) => sockets,
        Err(err) => {
            tracing::warn!(port, %err, "the listeners could not be listed; whoever has this port is not known");
            return Standing::Taken { by: None };
        }
    };
    match holder(port, sockets) {
        Some(by) => Standing::Taken { by: Some(by) },
        None if nothing_listens(addrs).await => Standing::Free,
        None => Standing::Taken { by: None },
    }
}

pub(crate) fn holder(port: u16, sockets: &[ListeningSocket]) -> Option<Holder> {
    listening(port, sockets).next().map(|socket| Holder {
        pid: socket.pid,
        process_name: crate::standard_ports::program(socket),
    })
}

pub(crate) fn listens(port: u16, pid: u32, sockets: &[ListeningSocket]) -> bool {
    listening(port, sockets).any(|socket| socket.pid == pid)
}

fn listening(port: u16, sockets: &[ListeningSocket]) -> impl Iterator<Item = &ListeningSocket> {
    sockets.iter().filter(move |socket| {
        socket.addr.port() == port && (socket.addr.ip().is_loopback() || socket.addr.ip().is_unspecified())
    })
}

pub(crate) type Listed = Result<Vec<ListeningSocket>, String>;

pub(crate) type List = Arc<dyn Fn() -> Listed + Send + Sync>;

pub(crate) fn system() -> List {
    Arc::new(|| jiyu_platform::listen::listening_tcp().map_err(|err| err.to_string()))
}

pub(crate) async fn listed(list: &List) -> Listed {
    let list = Arc::clone(list);
    tokio::task::spawn_blocking(move || list())
        .await
        .unwrap_or_else(|err| Err(err.to_string()))
}

pub(crate) async fn nothing_listens(addrs: &[SocketAddr]) -> bool {
    for addr in addrs {
        match tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::TcpStream::connect(addr)).await {
            Ok(Ok(_)) => {
                tracing::trace!(%addr, "something still holds a standard port");
                return false;
            }
            Ok(Err(_)) => {}
            Err(_) => {
                tracing::debug!(%addr, "a standard port did not answer or refuse; counting it held");
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    const ATTEMPTS: u32 = 10;

    #[tokio::test]
    async fn a_failed_listing_is_never_a_free_port() {
        assert_eq!(
            standing(&Err("no listing".to_owned()), 1, &[]).await,
            Standing::Taken { by: None }
        );
        assert_eq!(standing(&Ok(Vec::new()), 1, &[]).await, Standing::Free);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn the_listing_runs_off_the_runtime() {
        let runtime = std::thread::current().id();
        let list: List = Arc::new(move || {
            assert_ne!(std::thread::current().id(), runtime);
            Ok(Vec::new())
        });
        assert_eq!(listed(&list).await, Ok(Vec::new()));
    }

    #[tokio::test]
    async fn a_port_is_held_while_something_listens_on_it_and_free_after() {
        for _ in 0..ATTEMPTS {
            let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
                .await
                .expect("a port to stand in for 443");
            let addr = listener.local_addr().unwrap();
            assert!(
                !nothing_listens(&[addr]).await,
                "something is listening on {addr}"
            );

            drop(listener);
            if nothing_listens(&[addr]).await {
                return;
            }
        }
        panic!(
            "each of {ATTEMPTS} ports this test let go of was still answering when it asked; \
             either jiyu never finds a port free, or this machine hands every released port \
             straight to something else"
        );
    }
}
