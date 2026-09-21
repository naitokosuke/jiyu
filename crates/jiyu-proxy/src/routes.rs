//! The route snapshot: which host goes to which dev server.

use std::collections::HashMap;
use std::sync::Arc;

use arc_swap::ArcSwap;
use jiyu_core::server::Upstream;
use tokio::sync::watch;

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

/// Holds the current snapshot and tells waiters when a new one is published,
/// so the guide page and requests waiting for a restart react at once
/// instead of polling.
pub struct RouteHub {
    current: ArcSwap<Routes>,
    version: watch::Sender<u64>,
}

pub type SharedRoutes = Arc<RouteHub>;

impl RouteHub {
    pub fn load(&self) -> Arc<Routes> {
        self.current.load_full()
    }

    pub fn publish(&self, routes: Routes) {
        self.current.store(Arc::new(routes));
        self.version.send_modify(|v| *v += 1);
    }

    /// A receiver that wakes when the next snapshot is published.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.version.subscribe()
    }

    /// How many snapshots have been published. A reader that kept this can
    /// tell whether what it knows has been overtaken.
    pub fn version(&self) -> u64 {
        *self.version.borrow()
    }
}

pub fn shared(routes: Routes) -> SharedRoutes {
    let (version, _) = watch::channel(0);
    Arc::new(RouteHub {
        current: ArcSwap::from_pointee(routes),
        version,
    })
}
