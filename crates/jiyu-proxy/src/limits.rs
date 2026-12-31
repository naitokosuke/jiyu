use std::io;
use std::net::SocketAddr;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use hyper::Response;
use hyper::body::{Body, Frame, SizeHint};
use hyper::server::conn::{http1, http2};
use hyper_util::rt::{TokioExecutor, TokioTimer};
use hyper_util::server::graceful::GracefulConnection;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::time::Sleep;

use crate::accept::Patience;

const HTTP2_HEAD_LIMIT: u32 = 64 * 1024;
pub(crate) const UPSTREAM_HEADER_COUNT: usize = 2000;
const HTTP2_STREAMS: u32 = 32;
pub(crate) const IDLE_DEV_CONNECTIONS_PER_HOST: usize = 16;
pub const OPEN_FILES: u64 = 10_240;

const HTTP2_PREFACE_LEN: usize = 24;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub connections: usize,
    pub header_read: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            connections: 100,
            header_read: Duration::from_secs(30),
        }
    }
}

impl Limits {
    #[must_use]
    pub fn within(open_files: u64) -> Self {
        let fewest = Self::default().connections;
        Self {
            connections: usize::try_from(open_files / 32).map_or(fewest, |share| share.max(fewest)),
            ..Self::default()
        }
    }
}

pub(crate) struct Slots(Arc<Semaphore>);

impl Slots {
    pub(crate) fn new(limits: &Limits) -> Self {
        Self(Arc::new(Semaphore::new(limits.connections)))
    }
}

#[derive(Clone)]
pub struct DevConnections(Arc<Semaphore>);

impl DevConnections {
    #[must_use]
    pub fn new(count: usize) -> Self {
        Self(Arc::new(Semaphore::new(count.clamp(1, Semaphore::MAX_PERMITS))))
    }

    #[must_use]
    pub fn within(open_files: u64) -> Self {
        Self::new(usize::try_from(open_files / 4).unwrap_or(usize::MAX))
    }

    pub(crate) async fn take(&self) -> OwnedSemaphorePermit {
        self.0
            .clone()
            .acquire_owned()
            .await
            .expect("the dev server connections are never closed")
    }
}

impl Default for DevConnections {
    fn default() -> Self {
        Self::within(OPEN_FILES)
    }
}

pub(crate) async fn accept(
    listener: &TcpListener,
    slots: &Slots,
    patience: &mut Patience,
) -> (Held, SocketAddr) {
    let slot = slots
        .0
        .clone()
        .acquire_owned()
        .await
        .expect("the connection slots are never closed");
    let (stream, peer) = patience
        .accept(
            || listener.accept(),
            || match listener.local_addr() {
                Ok(addr) => addr.to_string(),
                Err(err) => format!("an address that cannot be read ({err})"),
            },
        )
        .await;
    let _ = stream.set_nodelay(true);
    (Held { stream, _slot: slot }, peer)
}

pub(crate) fn http2_builder(limits: &Limits) -> http2::Builder<TokioExecutor> {
    let mut builder = http2::Builder::new(TokioExecutor::new());
    builder
        .timer(TokioTimer::new())
        .keep_alive_interval(limits.header_read)
        .keep_alive_timeout(limits.header_read)
        .max_header_list_size(HTTP2_HEAD_LIMIT)
        .max_concurrent_streams(HTTP2_STREAMS);
    builder
}

pub(crate) fn http1_builder(limits: &Limits) -> http1::Builder {
    let mut builder = http1::Builder::new();
    builder
        .timer(TokioTimer::new())
        .header_read_timeout(limits.header_read);
    builder
}

#[derive(Clone)]
pub(crate) struct Idle(Arc<watch::Sender<usize>>);

impl Idle {
    pub(crate) fn new() -> Self {
        Self(Arc::new(watch::Sender::new(0)))
    }

    pub(crate) fn busy(&self) -> Busy {
        self.0.send_modify(|open| *open += 1);
        Busy(self.0.clone())
    }

    async fn quiet_for(&self, limit: Duration) {
        let mut open = self.0.subscribe();
        loop {
            let _ = open.wait_for(|open| *open == 0).await;
            tokio::select! {
                () = tokio::time::sleep(limit) => return,
                _ = open.changed() => {}
            }
        }
    }
}

pub(crate) struct Busy(Arc<watch::Sender<usize>>);

impl Busy {
    pub(crate) fn until_answered<B>(self, res: Response<B>) -> Response<Answering<B>> {
        res.map(|body| Answering { body, _busy: self })
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.send_modify(|open| *open -= 1);
    }
}

pub(crate) struct Answering<B> {
    body: B,
    _busy: Busy,
}

impl<B: Body + Unpin> Body for Answering<B> {
    type Data = B::Data;
    type Error = B::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        Pin::new(&mut self.body).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

pub(crate) async fn until_idle<C: GracefulConnection>(
    conn: C,
    idle: &Idle,
    limit: Duration,
) -> Result<(), C::Error> {
    let mut conn = pin!(conn);
    tokio::select! {
        res = conn.as_mut() => return res,
        () = idle.quiet_for(limit) => {}
    }
    conn.as_mut().graceful_shutdown();
    tokio::select! {
        res = conn => res,
        () = idle.quiet_for(limit) => Ok(()),
    }
}

pub(crate) struct Held {
    stream: TcpStream,
    _slot: OwnedSemaphorePermit,
}

impl Held {
    pub(crate) fn local_addr(&self) -> io::Result<SocketAddr> {
        self.stream.local_addr()
    }
}

impl AsyncRead for Held {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}

impl AsyncWrite for Held {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

pub(crate) struct Preface<T> {
    io: T,
    left: usize,
    deadline: Pin<Box<Sleep>>,
}

impl<T> Preface<T> {
    pub(crate) fn within(io: T, limits: &Limits) -> Self {
        Self {
            io,
            left: HTTP2_PREFACE_LEN,
            deadline: Box::pin(tokio::time::sleep(limits.header_read)),
        }
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for Preface<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = &mut *self;
        if this.left > 0 && this.deadline.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the HTTP/2 preface did not arrive in time",
            )));
        }
        let before = buf.filled().len();
        let read = Pin::new(&mut this.io).poll_read(cx, buf);
        this.left = this.left.saturating_sub(buf.filled().len() - before);
        read
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for Preface<T> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dev_connections_take_a_quarter_of_the_open_files() {
        assert_eq!(DevConnections::within(10_240).0.available_permits(), 2_560);
        assert_eq!(DevConnections::within(256).0.available_permits(), 64);
        assert_eq!(DevConnections::default().0.available_permits(), 2_560);
    }

    #[test]
    fn dev_connections_are_never_none_and_never_past_what_a_semaphore_holds() {
        assert_eq!(DevConnections::within(0).0.available_permits(), 1);
        assert_eq!(
            DevConnections::within(u64::MAX).0.available_permits(),
            Semaphore::MAX_PERMITS
        );
    }

    #[test]
    fn an_answer_that_holds_its_place_ends_and_measures_like_the_one_it_carries() {
        use http_body_util::Full;
        use hyper::body::Bytes;

        let idle = Idle::new();
        for (body, len) in [("", 0), ("four", 4)] {
            let held = idle
                .busy()
                .until_answered(Response::new(Full::new(Bytes::from(body))))
                .into_body();
            assert_eq!(held.is_end_stream(), body.is_empty());
            assert_eq!(held.size_hint().exact(), Some(len));
        }
    }

    #[derive(Default)]
    struct Recording {
        vectored: bool,
        written: Vec<u8>,
        flushed: bool,
        shut: bool,
    }

    impl AsyncWrite for Recording {
        fn poll_write(mut self: Pin<&mut Self>, _: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
            self.written.extend_from_slice(buf);
            Poll::Ready(Ok(buf.len()))
        }

        fn is_write_vectored(&self) -> bool {
            self.vectored
        }

        fn poll_flush(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            self.flushed = true;
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            self.shut = true;
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn what_is_written_while_the_preface_is_awaited_reaches_the_connection() {
        use tokio::io::AsyncWriteExt;

        for vectored in [true, false] {
            let io = Recording {
                vectored,
                ..Recording::default()
            };
            let mut preface = Preface::within(io, &Limits::default());
            assert_eq!(preface.is_write_vectored(), vectored);
            assert_eq!(preface.write(b"settings").await.unwrap(), 8);
            assert_eq!(preface.io.written, b"settings");
            assert!(!preface.io.flushed);
            preface.flush().await.unwrap();
            assert!(preface.io.flushed && !preface.io.shut);
            preface.shutdown().await.unwrap();
            assert!(preface.io.shut);
        }
    }

    #[test]
    fn a_listener_takes_a_share_of_the_open_files_and_never_fewer_than_a_hundred_connections() {
        assert_eq!(Limits::within(OPEN_FILES).connections, 320);
        assert_eq!(Limits::within(3232).connections, 101);
        assert_eq!(Limits::within(256).connections, 100);
        assert_eq!(Limits::within(0).connections, 100);
        assert_eq!(
            Limits::within(OPEN_FILES).header_read,
            Limits::default().header_read
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_preface_has_a_time_limit_and_what_follows_it_has_none() {
        use tokio::io::AsyncWriteExt;

        let limits = Limits::default();
        let (mut client, server) = tokio::io::duplex(64);
        let mut preface = Preface::within(server, &limits);
        let mut room = [0; 64];
        let mut buf = ReadBuf::new(&mut room);
        buf.put_slice(b"read from an earlier one");
        client.write_all(&[b'x'; HTTP2_PREFACE_LEN - 1]).await.unwrap();
        std::future::poll_fn(|cx| Pin::new(&mut preface).poll_read(cx, &mut buf))
            .await
            .unwrap();
        assert_eq!(preface.left, 1);

        tokio::time::advance(limits.header_read).await;
        let late = std::future::poll_fn(|cx| Pin::new(&mut preface).poll_read(cx, &mut buf)).await;
        assert_eq!(late.unwrap_err().kind(), io::ErrorKind::TimedOut);

        let mut whole = Preface::within(client, &limits);
        whole.left = 0;
        tokio::time::advance(limits.header_read).await;
        preface.write_all(b"frame").await.unwrap();
        let mut buf = ReadBuf::new(&mut room);
        std::future::poll_fn(|cx| Pin::new(&mut whole).poll_read(cx, &mut buf))
            .await
            .unwrap();
        assert_eq!(buf.filled(), b"frame");
    }

    #[tokio::test]
    async fn a_connection_that_holds_a_slot_takes_several_buffers_at_once() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let held = Held {
            stream: TcpStream::connect(listener.local_addr().unwrap()).await.unwrap(),
            _slot: Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap(),
        };
        assert!(held.is_write_vectored());
    }
}
