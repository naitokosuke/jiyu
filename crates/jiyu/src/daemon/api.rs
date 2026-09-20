//! The control API: a Unix domain socket only this user can read (ADR 0010).

use std::convert::Infallible;
use std::fs;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, bail};
use axum::Json;
use axum::Router;
use axum::extract::connect_info::{self, ConnectInfo};
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::serve::IncomingStream;
use jiyu_api::{API_VERSION, EVENTS_PATH, Event, SERVERS_PATH, STATUS_PATH, Servers, Status};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, watch};
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::{Stream, StreamExt};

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
    pub async fn serve(
        self,
        api: Api,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> anyhow::Result<()> {
        let app = router(api).into_make_service_with_connect_info::<PeerCred>();
        axum::serve(self.listener, app)
            .with_graceful_shutdown(shutdown)
            .await?;
        match fs::remove_file(&self.path) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err.into()),
            _ => Ok(()),
        }
    }
}

fn router(api: Api) -> Router {
    Router::new()
        .route(STATUS_PATH, get(status))
        .route(SERVERS_PATH, get(servers))
        .route(EVENTS_PATH, get(events))
        .with_state(api)
        .layer(middleware::from_fn(require_same_user))
}

/// Streams events as they happen. A subscriber that falls behind skips
/// what it missed; `jiyu watch` shows the list again when it reconnects.
async fn events(State(api): State<Api>) -> Sse<impl Stream<Item = Result<SseEvent, Infallible>>> {
    let stream = BroadcastStream::new(api.events.subscribe()).filter_map(|event| {
        let event = event.ok()?;
        let json = serde_json::to_string(&event).ok()?;
        Some(Ok(SseEvent::default().data(json)))
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

async fn servers(State(api): State<Api>) -> Json<Servers> {
    Json(Servers::clone(&api.servers.borrow()))
}

async fn status() -> Json<Status> {
    Json(Status {
        daemon_version: env!("CARGO_PKG_VERSION").to_owned(),
        api_version: API_VERSION,
        usage: Some(usage()),
    })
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

/// Credentials of the process on the other end of a control connection.
#[derive(Clone, Debug)]
struct PeerCred {
    uid: Option<u32>,
}

impl connect_info::Connected<IncomingStream<'_, UnixListener>> for PeerCred {
    fn connect_info(stream: IncomingStream<'_, UnixListener>) -> Self {
        let uid = stream.io().peer_cred().ok().map(|cred| cred.uid());
        Self { uid }
    }
}

/// Rejects connections from other users. The socket permissions already keep
/// them out; this check holds even if the permissions are loosened.
async fn require_same_user(ConnectInfo(peer): ConnectInfo<PeerCred>, req: Request, next: Next) -> Response {
    if peer.uid == Some(jiyu_platform::current_uid()) {
        next.run(req).await
    } else {
        StatusCode::FORBIDDEN.into_response()
    }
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
