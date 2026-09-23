//! The control API: a Unix domain socket only this user can read (ADR 0010).

use std::convert::Infallible;
use std::fs;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, bail};
use http_body_util::{BodyExt, Full, StreamBody, combinators::BoxBody};
use hyper::body::{Body as _, Bytes, Frame, Incoming};
use hyper::header::{CACHE_CONTROL, CONTENT_TYPE};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use jiyu_api::{
    API_VERSION, CHOICES_PATH, EVENTS_PATH, Event, PORTS_PATH, RESERVE_PATH, SERVERS_PATH, STATUS_PATH,
    Servers, Status,
};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, mpsc, watch};
use tokio_stream::StreamExt;
use tokio_stream::wrappers::{BroadcastStream, IntervalStream};

type Body = BoxBody<Bytes, Infallible>;

/// How often a comment is sent on an idle event stream, so that a client
/// that went away is noticed rather than held forever.
const KEEP_ALIVE: std::time::Duration = std::time::Duration::from_secs(15);

/// What the control API reads from the core, and how it asks the core to
/// change what it owns.
#[derive(Clone)]
pub struct Api {
    pub servers: watch::Receiver<Arc<Servers>>,
    pub events: broadcast::Sender<Event>,
    /// The ports tied by hand, as the core holds them.
    pub ports: watch::Receiver<Arc<crate::registered::Ports>>,
    /// `None` in tests that only read.
    pub core: Option<mpsc::Sender<super::state::Msg>>,
    /// What the proxy has seen dev servers turn away at their host check.
    /// `None` in a test with no proxy behind it.
    pub rejections: Option<Arc<jiyu_proxy::compat::Rejections>>,
    /// What the proxy has seen dev servers refuse a WebSocket handshake
    /// for. `None` in a test with no proxy behind it.
    pub refusals: Option<Arc<jiyu_proxy::compat::Refusals>>,
}

impl Api {
    /// An API with nothing detected, for tests.
    pub fn empty() -> Self {
        let (_tx, servers) = watch::channel(Arc::new(Servers::default()));
        let (events, _) = broadcast::channel(16);
        let (_ports_tx, ports) = watch::channel(Arc::new(crate::registered::Ports::default()));
        Self {
            servers,
            events,
            ports,
            core: None,
            rejections: None,
            refusals: None,
        }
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
                    async move { Ok::<_, Infallible>(answer(&api, peer, req).await) }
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
async fn answer(api: &Api, peer: Option<u32>, req: Request<Incoming>) -> Response<Body> {
    if peer != Some(jiyu_platform::current_uid()) {
        return empty(StatusCode::FORBIDDEN);
    }
    match (req.method(), req.uri().path()) {
        (&Method::GET, STATUS_PATH) => json(&Status {
            daemon_version: env!("CARGO_PKG_VERSION").to_owned(),
            api_version: API_VERSION,
            usage: Some(usage()),
            pid: Some(std::process::id()),
        }),
        (&Method::GET, SERVERS_PATH) => json(&servers(api)),
        (&Method::GET, PORTS_PATH) => json(&super::state::tied(&api.ports.borrow())),
        (&Method::GET, EVENTS_PATH) => events(api),
        (&Method::POST, PORTS_PATH) => tie_ports(api, req).await,
        (&Method::POST, CHOICES_PATH) => set_choices(api, req).await,
        (&Method::POST, RESERVE_PATH) => reserve(api, req).await,
        (_, STATUS_PATH | SERVERS_PATH | PORTS_PATH | EVENTS_PATH | CHOICES_PATH | RESERVE_PATH) => {
            empty(StatusCode::METHOD_NOT_ALLOWED)
        }
        _ => empty(StatusCode::NOT_FOUND),
    }
}

/// The core's view of the servers, with what the proxy saw added to it.
///
/// Neither a host check rejection nor a refused WebSocket handshake is in
/// the view the core publishes, because the core never learns of them: the
/// proxy sees both the refusal and the request that ends it, so it keeps
/// them, and this reads them as the answer is written. That also makes the
/// answer as fresh as the last request rather than as fresh as the last
/// message the core handled.
fn servers(api: &Api) -> Servers {
    let mut servers = Servers::clone(&api.servers.borrow());
    for server in &mut servers.running {
        let host = server.url.strip_prefix("https://").unwrap_or(&server.url);
        let turned = api.rejections.as_ref().and_then(|seen| seen.get(host));
        let refused = api.refusals.as_ref().and_then(|seen| seen.get(host));
        // A dev server started since is not the one that turned anything
        // away, and has not been asked anything yet. A server that holds
        // its port with several processes answers from any of them, so any
        // of its pids is itself (#130).
        if let Some(turned) = turned
            && server.pids.contains(&turned.pid)
        {
            server.rejected = Some(jiyu_api::HostCheck {
                framework: turned.rejection.framework.to_owned(),
                file: turned.rejection.file.to_owned(),
                diff: turned.rejection.diff.to_owned(),
            });
        }
        if let Some(refused) = refused
            && server.pids.contains(&refused.pid)
        {
            server.refused_upgrade = Some(jiyu_api::UpgradeRefused {
                status: refused.status,
            });
        }
    }
    servers
}

/// Ties a port to a directory, or unties one, and answers with the ties
/// that remain (ADR 0024).
async fn tie_ports(api: &Api, req: Request<Incoming>) -> Response<Body> {
    let Some(change) = read_json::<jiyu_api::PortChange>(req).await else {
        return empty(StatusCode::BAD_REQUEST);
    };
    let Some(core) = &api.core else {
        return empty(StatusCode::SERVICE_UNAVAILABLE);
    };
    let (answer, answered) = tokio::sync::oneshot::channel();
    if core
        .send(super::state::Msg::Ports { change, answer })
        .await
        .is_err()
    {
        return empty(StatusCode::SERVICE_UNAVAILABLE);
    }
    match answered.await {
        Ok(ports) => json(&ports),
        Err(_) => empty(StatusCode::SERVICE_UNAVAILABLE),
    }
}

/// Holds the name of a dev server that is about to start, for the
/// `jiyu run` that is about to start it (#148).
///
/// Where the command runs is read here rather than by the core: asking Git
/// takes milliseconds, and the core answers every other question in the
/// daemon one at a time. The detector reads it the same way, before it says
/// anything about a server it found.
async fn reserve(api: &Api, req: Request<Incoming>) -> Response<Body> {
    let Some(asked) = read_json::<jiyu_api::Reserve>(req).await else {
        return empty(StatusCode::BAD_REQUEST);
    };
    let Some(core) = &api.core else {
        return empty(StatusCode::SERVICE_UNAVAILABLE);
    };
    let jiyu_api::Reserve {
        process,
        dir,
        command,
    } = asked;
    let Ok(placement) = tokio::task::spawn_blocking(move || jiyu_detect::git::place(&dir)).await else {
        return empty(StatusCode::INTERNAL_SERVER_ERROR);
    };
    let (answer, answered) = tokio::sync::oneshot::channel();
    let msg = super::state::Msg::Reserve {
        mark: process,
        command,
        placement: Box::new(placement),
        answer,
    };
    if core.send(msg).await.is_err() {
        return empty(StatusCode::SERVICE_UNAVAILABLE);
    }
    match answered.await {
        Ok(reserved) => json(&reserved),
        Err(_) => empty(StatusCode::SERVICE_UNAVAILABLE),
    }
}

/// Records what the user accepted or turned down, so that the running
/// daemon stops announcing a part they turned down.
async fn set_choices(api: &Api, req: Request<Incoming>) -> Response<Body> {
    let Some(change) = read_json::<jiyu_api::ChoiceChange>(req).await else {
        return empty(StatusCode::BAD_REQUEST);
    };
    let Some(core) = &api.core else {
        return empty(StatusCode::SERVICE_UNAVAILABLE);
    };
    let msg = super::state::Msg::Declined {
        items: change.items,
        declined: change.declined,
    };
    if core.send(msg).await.is_err() {
        return empty(StatusCode::SERVICE_UNAVAILABLE);
    }
    empty(StatusCode::NO_CONTENT)
}

/// Reads a small JSON body. The only client is this user's own CLI, so the
/// limit is there to bound a mistake, not an attack.
async fn read_json<T: serde::de::DeserializeOwned>(req: Request<Incoming>) -> Option<T> {
    const MOST: u64 = 64 * 1024;
    if req.body().size_hint().upper().is_none_or(|size| size > MOST) {
        return None;
    }
    let bytes = req.into_body().collect().await.ok()?.to_bytes();
    serde_json::from_slice(&bytes).ok()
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
        resident_memory_bytes: usage.resident_memory,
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
