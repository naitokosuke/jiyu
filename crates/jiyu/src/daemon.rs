use std::fs;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use axum::Json;
use axum::Router;
use axum::extract::Request;
use axum::extract::connect_info::{self, ConnectInfo};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::serve::IncomingStream;
use jiyu_api::{API_VERSION, STATUS_PATH, Status};
use tokio::net::{UnixListener, UnixStream};

/// Runs the daemon in the foreground until SIGINT or SIGTERM.
pub async fn run() -> anyhow::Result<()> {
    let path = jiyu_platform::paths::control_socket()?;
    let server = ControlServer::bind(&path).await?;
    tracing::info!(socket = %path.display(), "control API listening");
    server.serve(shutdown_signal()).await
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
    pub async fn serve(self, shutdown: impl Future<Output = ()> + Send + 'static) -> anyhow::Result<()> {
        let app = router().into_make_service_with_connect_info::<PeerCred>();
        axum::serve(self.listener, app)
            .with_graceful_shutdown(shutdown)
            .await?;
        match fs::remove_file(&self.path) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err.into()),
            _ => Ok(()),
        }
    }
}

fn router() -> Router {
    Router::new()
        .route(STATUS_PATH, get(status))
        .layer(middleware::from_fn(require_same_user))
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
