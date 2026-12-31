use std::net::SocketAddr;
use std::time::Duration;

use jiyu_core::server::Upstream;

use super::Proxy;

const SUSPECT_FOR: Duration = Duration::from_secs(2);
const RETRY_AFTER_REFUSAL: Duration = Duration::from_millis(100);

pub(super) struct Suspect {
    addr: SocketAddr,
    version: u64,
    at: std::time::Instant,
}

impl Proxy {
    pub(super) fn is_suspect(&self, host: &str, addr: SocketAddr) -> bool {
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

    pub(super) fn mark_suspect(&self, host: &str, addr: SocketAddr) {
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

    pub(super) fn clear_suspect(&self, host: &str) {
        self.suspects
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(host);
    }

    pub(super) async fn wait_for_server(&self, host: &str, refused: SocketAddr) -> Option<(Upstream, u32)> {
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forward::{Timeouts, hub};

    #[test]
    fn a_refusal_is_held_against_one_address_under_one_snapshot() {
        let host = "main.shop.localhost";
        let (routes, addr) = hub(host, 5173);
        let proxy = Proxy::new(routes.clone());

        assert!(!proxy.is_suspect(host, addr), "nothing refused yet");
        proxy.mark_suspect(host, addr);
        assert!(proxy.is_suspect(host, addr));

        let elsewhere = SocketAddr::from(([127, 0, 0, 1], 5174));
        assert!(!proxy.is_suspect(host, elsewhere));

        proxy.mark_suspect(host, addr);
        assert!(proxy.is_suspect(host, addr));
        routes.publish(routes.load().as_ref().clone());
        assert!(!proxy.is_suspect(host, addr));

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

        proxy.mark_suspect(host, addr);
        let started = tokio::time::Instant::now();
        let found = proxy.wait_for_server(host, addr).await;
        assert_eq!(found.map(|(upstream, _)| upstream.addr), Some(addr));
        assert!(started.elapsed() >= Duration::from_secs(5));
    }
}
