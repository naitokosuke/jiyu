use std::fs;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use axum::Json;
use axum::Router;
use axum::extract::connect_info::{self, ConnectInfo};
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::serve::IncomingStream;
use jiyu_api::{API_VERSION, SERVERS_PATH, STATUS_PATH, Servers, Status};
use jiyu_core::registry::Registry;
use jiyu_core::table::Record;
use tokio::net::{TcpListener, UnixListener, UnixStream};
use tokio::sync::{mpsc, watch};

use crate::store::Store;

pub mod detector;
pub mod state;

/// How often kept names are checked for deleted worktrees, branches, and directories.
const RECLAIM_INTERVAL: Duration = Duration::from_secs(30);

/// Where the proxy listens until TLS and the standard ports arrive: the
/// unprivileged HTTP port (ADR 0006), on both loopbacks, since an assigned
/// name may resolve to either (ADR 0003).
const PROXY_ADDRS: [&str; 2] = ["127.0.0.1:8480", "[::1]:8480"];

/// Runs the daemon in the foreground until SIGINT or SIGTERM.
pub async fn run() -> anyhow::Result<()> {
    let store = Store::new(jiyu_platform::paths::data_dir()?.join("assignments.json"));
    let table = store.load()?;
    let handles = state::spawn(Registry::new(table));

    tokio::spawn(detector::run(handles.tx.clone()));
    tokio::spawn(save_on_change(store, handles.records.clone()));
    tokio::spawn(reclaim_deleted(handles.tx.clone(), handles.records));

    let proxy = Arc::new(jiyu_proxy::Proxy::new(handles.routes.clone(), "http"));
    for addr in PROXY_ADDRS {
        // A proxy that cannot listen must not stop detection or the control API.
        match TcpListener::bind(addr).await {
            Ok(listener) => {
                tracing::info!(%addr, "proxy listening");
                tokio::spawn(jiyu_proxy::serve(listener, proxy.clone()));
            }
            Err(err) => tracing::error!(%addr, %err, "the proxy could not listen"),
        }
    }

    let path = jiyu_platform::paths::control_socket()?;
    let server = ControlServer::bind(&path).await?;
    tracing::info!(socket = %path.display(), "control API listening");
    server
        .serve(
            Api {
                servers: handles.view,
            },
            shutdown_signal(),
        )
        .await
}

/// Writes the table whenever the core publishes new records. The watch
/// channel keeps only the latest records, so a burst of changes is written once.
async fn save_on_change(store: Store, mut records: watch::Receiver<Vec<Record>>) {
    while records.changed().await.is_ok() {
        let latest = records.borrow_and_update().clone();
        let store = store.clone();
        match tokio::task::spawn_blocking(move || store.save(latest)).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => tracing::error!(%err, "saving the assignments failed"),
            Err(err) => tracing::error!(%err, "saving the assignments panicked"),
        }
    }
}

/// Periodically finds kept names whose worktree, branch, or directory was
/// deleted, and asks the core to reclaim them.
async fn reclaim_deleted(core: mpsc::Sender<state::Msg>, records: watch::Receiver<Vec<Record>>) {
    let mut tick = tokio::time::interval(RECLAIM_INTERVAL);
    loop {
        tick.tick().await;
        let keys: Vec<_> = records
            .borrow()
            .iter()
            .filter(|r| !r.entry.running)
            .map(|r| r.key.clone())
            .collect();
        let gone = tokio::task::spawn_blocking(move || {
            keys.into_iter()
                .filter(|key| {
                    jiyu_detect::git::is_gone(key.worktree.as_deref(), key.branch.as_deref(), &key.dir)
                })
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
        if !gone.is_empty() && core.send(state::Msg::Reclaim { keys: gone }).await.is_err() {
            return;
        }
    }
}

/// What the control API reads from the core.
#[derive(Clone)]
pub struct Api {
    pub servers: watch::Receiver<Arc<Servers>>,
}

impl Api {
    /// An API with nothing detected, for tests.
    pub fn empty() -> Self {
        let (_tx, servers) = watch::channel(Arc::new(Servers::default()));
        Self { servers }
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
        .with_state(api)
        .layer(middleware::from_fn(require_same_user))
}

async fn servers(State(api): State<Api>) -> Json<Servers> {
    Json(Servers::clone(&api.servers.borrow()))
}

async fn status() -> Json<Status> {
    Json(Status {
        daemon_version: env!("CARGO_PKG_VERSION").to_owned(),
        api_version: API_VERSION,
    })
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

async fn shutdown_signal() {
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .expect("installing the SIGTERM handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = terminate.recv() => {}
    }
    tracing::info!("shutting down");
}
