use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use hyper::Uri;
use hyper::rt::{Read, ReadBufCursor, Write};
use hyper_util::client::legacy::connect::{Connected, Connection, HttpConnector};
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;
use tokio::sync::OwnedSemaphorePermit;
use tower_service::Service;

use crate::limits::DevConnections;

pub type OwnerCheck = Arc<dyn Fn(SocketAddr, SocketAddr) -> bool + Send + Sync>;

pub(crate) type Slot = Arc<OnceLock<OwnerCheck>>;

type Error = Box<dyn std::error::Error + Send + Sync>;

#[derive(Clone)]
pub(crate) struct Checked {
    inner: HttpConnector,
    check: Slot,
    connections: DevConnections,
    wait: Duration,
}

impl Checked {
    pub(crate) fn new(
        inner: HttpConnector,
        check: Slot,
        connections: DevConnections,
        wait: Duration,
    ) -> Self {
        Self {
            inner,
            check,
            connections,
            wait,
        }
    }
}

pub(crate) struct DevStream {
    io: TokioIo<TcpStream>,
    _taken: OwnedSemaphorePermit,
}

impl Read for DevStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: ReadBufCursor<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_read(cx, buf)
    }
}

impl Write for DevStream {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.io).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.io).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

impl Connection for DevStream {
    fn connected(&self) -> Connected {
        self.io.connected()
    }
}

#[derive(Debug, thiserror::Error)]
#[error("a process of another user holds {0}, so nothing is sent to it")]
pub struct Foreign(pub SocketAddr);

#[derive(Debug, thiserror::Error)]
#[error("every dev server connection jiyu may open is in use")]
pub struct Busy;

impl Service<Uri> for Checked {
    type Response = DevStream;
    type Error = Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        self.inner.poll_ready(cx).map_err(Into::into)
    }

    fn call(&mut self, uri: Uri) -> Self::Future {
        let connecting = self.inner.call(uri);
        let check = self.check.get().cloned();
        let connections = self.connections.clone();
        let wait = self.wait;
        Box::pin(async move {
            let taken = tokio::time::timeout(wait, connections.take())
                .await
                .map_err(|_| Busy)?;
            let io = connecting.await?;
            let stream = DevStream { io, _taken: taken };
            let Some(check) = check else {
                return Ok(stream);
            };
            let local = stream.io.inner().local_addr()?;
            let peer = stream.io.inner().peer_addr()?;
            if tokio::task::spawn_blocking(move || check(local, peer)).await? {
                return Ok(stream);
            }
            let foreign = Foreign(peer);
            tracing::warn!("{foreign}");
            Err(io::Error::new(io::ErrorKind::ConnectionRefused, foreign).into())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_request_waits_for_a_dev_server_connection_no_longer_than_the_connect_timeout() {
        let connections = DevConnections::new(1);
        let _held = connections.take().await;
        let mut checked = Checked::new(
            HttpConnector::new(),
            Slot::default(),
            connections,
            Duration::from_secs(2),
        );

        let started = tokio::time::Instant::now();
        let Err(err) = checked.call(Uri::from_static("http://127.0.0.1:9")).await else {
            panic!("a connection was opened past the limit");
        };
        assert_eq!(started.elapsed(), Duration::from_secs(2));
        assert!(err.is::<Busy>());
    }

    #[tokio::test]
    async fn a_dev_server_connection_takes_several_buffers_at_once() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let stream = DevStream {
            io: TokioIo::new(stream),
            _taken: DevConnections::new(1).take().await,
        };
        assert!(stream.is_write_vectored());
    }
}
