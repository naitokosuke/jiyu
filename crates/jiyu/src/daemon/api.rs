//! The control API: a Unix domain socket only this user can read (ADR 0010).

use std::convert::Infallible;
use std::fs;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, bail};
use http_body_util::{BodyExt, Full, StreamBody, combinators::BoxBody};
use hyper::body::{Bytes, Frame, Incoming};
use hyper::header::{CACHE_CONTROL, CONTENT_TYPE};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use jiyu_api::{API_VERSION, EVENTS_PATH, Event, SERVERS_PATH, STATUS_PATH, Servers, Status};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, watch};
use tokio_stream::StreamExt;
use tokio_stream::wrappers::{BroadcastStream, IntervalStream};

type Body = BoxBody<Bytes, Infallible>;

/// How often a comment is sent on an idle event stream, so that a client
/// that went away is noticed rather than held forever.
const KEEP_ALIVE: std::time::Duration = std::time::Duration::from_secs(15);

/// What the control API reads from the core.
#[derive(Clone)]
pub struct Api {
    pub servers: watch::Receiver<Arc<Servers>>,
    pub events: broadcast::Sender<Event>,
}

impl Api {
    /// An API with nothing detected, for tests.
    pub fn empty() -> Self {
        let (_tx, servers) = watch::channel(Arc::new(Servers::default()));
        let (events, _) = broadcast::channel(16);
        Self { servers, events }
    }
}

/// The control API bound to its Unix domain socket.
pub struct ControlServer {
    listener: UnixListener,
    path: PathBuf,
}

impl ControlServer {
    /// Binds the socket at `path`, creating its directory with mode 0700 and
    /// the socket with mode 0600.
    ///
    /// A leftover socket from a daemon that is no longer running is replaced.
    /// Binding fails if another daemon is still answering on the socket.
    pub async fn bind(path: &Path) -> anyhow::Result<Self> {
        let dir = path
            .parent()
            .context("the control socket path has no parent directory")?;
        prepare_private_dir(dir)?;

        if fs::symlink_metadata(path).is_ok() {
            if UnixStream::connect(path).await.is_ok() {
                bail!("another jiyu daemon is already running on {}", path.display());
            }
            fs::remove_file(path).with_context(|| format!("removing stale socket {}", path.display()))?;
        }

        let listener =
            UnixListener::bind(path).with_context(|| format!("binding control socket {}", path.display()))?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        Ok(Self {
            listener,
            path: path.to_owned(),
        })
    }

    /// Serves requests until `shutdown` resolves, then removes the socket.
    ///
    /// Connections still open when the daemon stops are dropped with it:
    /// the client is this user's own CLI, which sees the stream end and
    /// says so. Waiting for them would mean waiting for `jiyu watch`, which
    /// holds its event stream open for as long as the user leaves it up.
    pub async fn serve(
        self,
        api: Api,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> anyhow::Result<()> {
        let mut shutdown = std::pin::pin!(shutdown);
        loop {
            let accepted = tokio::select! {
                () = &mut shutdown => break,
                accepted = self.listener.accept() => accepted,
            };
            let stream = match accepted {
                Ok((stream, _)) => stream,
                Err(err) => {
                    tracing::debug!(%err, "accepting a control connection failed");
                    continue;
                }
            };
            // Read once, from the connection itself: the socket's own
            // permissions already keep others out, and this holds even if
            // they are loosened.
            let peer = stream.peer_cred().ok().map(|cred| cred.uid());
            let api = api.clone();
            tokio::spawn(async move {
                let service = service_fn(move |req| {
                    let api = api.clone();
                    async move { Ok::<_, Infallible>(answer(&api, peer, &req)) }
                });
                if let Err(err) = http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await
                {
                    tracing::debug!(%err, "a control connection ended");
                }
            });
        }
        match fs::remove_file(&self.path) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err.into()),
            _ => Ok(()),
        }
    }
}

/// Answers one request. Connections from another user are refused whatever
/// they ask for.
fn answer(api: &Api, peer: Option<u32>, req: &Request<Incoming>) -> Response<Body> {
    if peer != Some(jiyu_platform::current_uid()) {
        return empty(StatusCode::FORBIDDEN);
    }
    if req.method() != Method::GET {
        return empty(StatusCode::METHOD_NOT_ALLOWED);
    }
    match req.uri().path() {
        STATUS_PATH => json(&Status {
            daemon_version: env!("CARGO_PKG_VERSION").to_owned(),
            api_version: API_VERSION,
            usage: Some(usage()),
        }),
        SERVERS_PATH => json(&Servers::clone(&api.servers.borrow())),
        EVENTS_PATH => events(api),
        _ => empty(StatusCode::NOT_FOUND),
    }
}

/// Streams events as they happen. A subscriber that falls behind skips
/// what it missed; `jiyu watch` shows the list again when it reconnects.
fn events(api: &Api) -> Response<Body> {
    let events = BroadcastStream::new(api.events.subscribe()).filter_map(|event| {
        let json = serde_json::to_string(&event.ok()?).ok()?;
        Some(Ok(Frame::data(Bytes::from(format!("data: {json}\n\n")))))
    });
    // A comment keeps the stream alive and shows up as nothing to the client.
    let keep_alive =
        IntervalStream::new(tokio::time::interval(KEEP_ALIVE)).map(|_| Ok(Frame::data(Bytes::from(":\n\n"))));
    Response::builder()
        .header(CONTENT_TYPE, "text/event-stream")
        .header(CACHE_CONTROL, "no-store")
        .body(StreamBody::new(events.merge(keep_alive)).boxed())
        .expect("the event stream response is well formed")
}

fn json(value: &impl serde::Serialize) -> Response<Body> {
    let body = match serde_json::to_vec(value) {
        Ok(body) => body,
        Err(err) => {
            tracing::error!(%err, "answering the control API failed");
            return empty(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    Response::builder()
        .header(CONTENT_TYPE, "application/json")
        .body(Full::new(Bytes::from(body)).boxed())
        .expect("a JSON response is well formed")
}

fn empty(status: StatusCode) -> Response<Body> {
    Response::builder()
        .status(status)
        .body(Full::new(Bytes::new()).boxed())
        .expect("an empty response is well formed")
}

/// What this daemon has used since it started. The daemon reports its own,
/// because macOS does not let one process read another's.
fn usage() -> jiyu_api::Usage {
    let usage = jiyu_platform::usage::of_this_process();
    jiyu_api::Usage {
        uptime_seconds: started().elapsed().as_secs_f64(),
        cpu_seconds: usage.cpu.as_secs_f64(),
        peak_memory_bytes: usage.peak_memory,
    }
}

/// When this process started, as far as it can tell.
fn started() -> std::time::Instant {
    static STARTED: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    *STARTED.get_or_init(std::time::Instant::now)
}

/// Called at startup so that the uptime counts from then, not from the
/// first request.
pub fn mark_start() {
    started();
}

fn prepare_private_dir(dir: &Path) -> anyhow::Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let meta = fs::metadata(dir)?;
    if meta.uid() != jiyu_platform::current_uid() {
        bail!("{} is owned by another user", dir.display());
    }
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

/// Resolves on SIGINT or SIGTERM.
pub async fn shutdown_signal() {
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("installing the SIGTERM handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = terminate.recv() => {}
    }
    tracing::info!("shutting down");
}
