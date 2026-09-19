//! The route snapshot: which host goes to which dev server.

use std::collections::HashMap;
use std::sync::Arc;

use arc_swap::ArcSwap;
use jiyu_core::server::Upstream;

/// An immutable table from host name to dev server. The core builds a new
/// one on every change and swaps it in whole; the proxy reads it without
/// locking on every request (docs/design/README.md).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Routes {
    hosts: HashMap<String, Upstream>,
}

pub type SharedRoutes = Arc<ArcSwap<Routes>>;

impl Routes {
    pub fn get(&self, host: &str) -> Option<Upstream> {
        self.hosts.get(host).copied()
    }

    pub fn len(&self) -> usize {
        self.hosts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.hosts.is_empty()
    }
}

impl FromIterator<(String, Upstream)> for Routes {
    fn from_iter<I: IntoIterator<Item = (String, Upstream)>>(iter: I) -> Self {
        Self {
            hosts: iter.into_iter().collect(),
        }
    }
}

pub fn shared(routes: Routes) -> SharedRoutes {
    Arc::new(ArcSwap::from_pointee(routes))
}
