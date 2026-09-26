//! Handing the route snapshot from the core to the proxy.
//!
//! The snapshot itself belongs to the core ([`jiyu_core::routes`]), which
//! builds it. What is here is how a request reads it: a swap the proxy
//! loads without locking, and a version every reader can wait on.

use std::sync::Arc;

use arc_swap::ArcSwap;
use tokio::sync::watch;

pub use jiyu_core::routes::{Route, Routes};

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

#[cfg(test)]
mod tests {
    use super::*;

    /// The version is how a reader tells that what it knows has been
    /// overtaken: the proxy holds a refusal against a name only until the
    /// core publishes again (`Proxy::is_suspect`). One that did not move,
    /// or moved by anything but one at a time, would hold the refusal for
    /// the life of the daemon or drop it at once.
    #[test]
    fn every_snapshot_published_moves_the_version_by_one() {
        let hub = shared(Routes::default());
        assert_eq!(hub.version(), 0);

        let mut waiting = hub.subscribe();
        for expected in 1..=3 {
            hub.publish(Routes::default());
            assert_eq!(hub.version(), expected);
        }
        assert!(waiting.has_changed().unwrap(), "a waiter is woken");
        assert_eq!(*waiting.borrow_and_update(), 3);
    }
}
