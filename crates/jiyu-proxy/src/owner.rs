use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};

use hyper::Uri;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;
use tower_service::Service;

pub type OwnerCheck = Arc<dyn Fn(SocketAddr, SocketAddr) -> bool + Send + Sync>;

pub(crate) type Slot = Arc<OnceLock<OwnerCheck>>;

type Error = Box<dyn std::error::Error + Send + Sync>;

#[derive(Clone)]
pub(crate) struct Checked {
    inner: HttpConnector,
    check: Slot,
}

impl Checked {
    pub(crate) fn new(inner: HttpConnector, check: Slot) -> Self {
        Self { inner, check }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("a process of another user holds {0}, so nothing is sent to it")]
pub struct Foreign(pub SocketAddr);

impl Service<Uri> for Checked {
    type Response = TokioIo<TcpStream>;
    type Error = Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        self.inner.poll_ready(cx).map_err(Into::into)
    }

    fn call(&mut self, uri: Uri) -> Self::Future {
        let connecting = self.inner.call(uri);
        let check = self.check.get().cloned();
        Box::pin(async move {
            let io = connecting.await?;
            let Some(check) = check else {
                return Ok(io);
            };
            let local = io.inner().local_addr()?;
            let peer = io.inner().peer_addr()?;
            if tokio::task::spawn_blocking(move || check(local, peer)).await? {
                return Ok(io);
            }
            let foreign = Foreign(peer);
            tracing::warn!("{foreign}");
            Err(io::Error::new(io::ErrorKind::ConnectionRefused, foreign).into())
        })
    }
}
