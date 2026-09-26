//! The route snapshot: which host goes to which dev server.
//!
//! This is state the core owns and the proxy reads, so it lives with the
//! rest of the state rather than in the crate that reads it. How the
//! snapshot is handed over — the swap and the waking of waiters — belongs
//! to the proxy, which does it on every request.

use std::collections::HashMap;

use crate::server::Upstream;

/// What a name leads to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// A running dev server, and the process detection saw listening.
    Running { upstream: Upstream, pid: u32 },
    /// A kept name whose dev server is not running.
    Stopped,
}

/// An immutable table from host name to route. The core builds a new one on
/// every change and publishes it whole; the proxy reads it without locking
/// on every request (docs/design/README.md).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Routes {
    hosts: HashMap<String, Route>,
    /// Hosts of running dev servers, sorted, for the guide page.
    running: Vec<String>,
}

impl Routes {
    pub fn get(&self, host: &str) -> Option<Route> {
        self.hosts.get(host).copied()
    }

    /// The running dev server for `host`, if there is one.
    pub fn running(&self, host: &str) -> Option<(Upstream, u32)> {
        match self.get(host)? {
            Route::Running { upstream, pid } => Some((upstream, pid)),
            Route::Stopped => None,
        }
    }

    pub fn running_hosts(&self) -> &[String] {
        &self.running
    }

    pub fn len(&self) -> usize {
        self.hosts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.hosts.is_empty()
    }
}

impl FromIterator<(String, Route)> for Routes {
    fn from_iter<I: IntoIterator<Item = (String, Route)>>(iter: I) -> Self {
        let hosts: HashMap<String, Route> = iter.into_iter().collect();
        let mut running: Vec<String> = hosts
            .iter()
            .filter(|(_, route)| matches!(route, Route::Running { .. }))
            .map(|(host, _)| host.clone())
            .collect();
        running.sort();
        Self { hosts, running }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::Scheme;

    fn running(port: u16) -> Route {
        Route::Running {
            upstream: Upstream {
                addr: ([127, 0, 0, 1], port).into(),
                scheme: Scheme::Http,
            },
            pid: 1,
        }
    }

    #[test]
    fn running_hosts_are_listed_in_order_and_stopped_ones_are_not() {
        let routes: Routes = [
            ("main.shop.localhost".to_owned(), running(5173)),
            ("api.main.shop.localhost".to_owned(), running(3000)),
            ("old.shop.localhost".to_owned(), Route::Stopped),
        ]
        .into_iter()
        .collect();

        assert_eq!(
            routes.running_hosts(),
            ["api.main.shop.localhost", "main.shop.localhost"]
        );
        assert!(routes.running("old.shop.localhost").is_none());
        assert!(routes.get("old.shop.localhost").is_some());
        assert_eq!(routes.len(), 3);
        assert!(!routes.is_empty());
    }

    /// The proxy asks the snapshot where to send a request and forwards
    /// only where it answers. A snapshot that answered nothing would send
    /// every name to the guide page; one that answered for a stopped name
    /// would send the request to whatever the answer named.
    #[test]
    fn a_running_name_answers_with_its_dev_server_and_the_process_behind_it() {
        let routes: Routes = [
            ("main.shop.localhost".to_owned(), running(5173)),
            ("old.shop.localhost".to_owned(), Route::Stopped),
        ]
        .into_iter()
        .collect();

        let (upstream, pid) = routes
            .running("main.shop.localhost")
            .expect("a running name leads to its dev server");
        assert_eq!(upstream.addr.port(), 5173);
        assert_eq!(pid, 1);

        assert_eq!(routes.running("old.shop.localhost"), None, "stopped");
        assert_eq!(routes.running("never.shop.localhost"), None, "unassigned");
    }

    /// The empty snapshot is what the proxy holds before the core has
    /// published anything.
    #[test]
    fn the_empty_snapshot_is_empty_and_one_with_a_row_is_not() {
        let empty = Routes::default();
        assert!(empty.is_empty());
        assert_eq!(empty.len(), 0);
        assert!(empty.running_hosts().is_empty());

        let one: Routes = [("main.shop.localhost".to_owned(), Route::Stopped)]
            .into_iter()
            .collect();
        assert!(!one.is_empty());
    }
}
