use std::sync::Arc;

use arc_swap::ArcSwap;
use tokio::sync::watch;

pub use jiyu_core::routes::{Route, Routes};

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

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.version.subscribe()
    }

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
