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
use hyper_util::rt::{TokioIo, TokioTimer};
use jiyu_api::{
    API_VERSION, APPROVALS_PATH, CHOICES_PATH, CORS_PATH, EVENTS_PATH, Event, LAGGED_EVENT, LOG_FOLLOW_PATH,
    LOG_PATH, Lagged, PORTS_PATH, RESERVE_PATH, SERVERS_PATH, STATUS_PATH, Servers, Status, TAKE_PATH,
};
use jiyu_core::health::Item;
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Semaphore, broadcast, mpsc, oneshot, watch};
use tokio_stream::StreamExt;
use tokio_stream::wrappers::errors::BroadcastStreamRecvError;
use tokio_stream::wrappers::{BroadcastStream, IntervalStream};

use super::state::Incoming as Asked;

type Body = BoxBody<Bytes, Infallible>;

/// How often a comment is sent on an idle event stream, so that a client
/// that went away is noticed rather than held forever.
const KEEP_ALIVE: std::time::Duration = std::time::Duration::from_secs(15);

const CONNECTIONS: usize = 64;
const HEADER_READ: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Clone)]
pub struct Api {
    pub servers: watch::Receiver<Arc<Servers>>,
    pub events: broadcast::Sender<Event>,
    pub ports: watch::Receiver<Arc<crate::registered::Ports>>,
    pub approvals: watch::Receiver<Arc<crate::approval::Approvals>>,
    pub configs: super::projects::Watched,
    pub core: mpsc::Sender<Asked>,
    pub rejections: Arc<jiyu_proxy::compat::Rejections>,
    pub refusals: Arc<jiyu_proxy::compat::Refusals>,
    pub own: Own,
}

#[derive(Clone, Default)]
pub struct Own {
    pub log: Option<PathBuf>,
    /// How to explain, on request, why the daemon does not have ports 80
    /// and 443: launchd's own words, written down when they were heard,
    /// and whatever holds the ports now. `None` for a daemon launchd did
    /// not start, which never asked for them.
    pub ports_explanation: Option<fn() -> String>,
    /// The ports declared for a unified origin, and what jiyu could do
    /// about each (ADR 0008). Settled when the daemon took them, and
    /// changed after that only by `jiyu port --take`.
    pub reserved: super::reserve::Reservations,
    /// The shared names, while the URLs are shared on the local network.
    pub network: Option<super::network::Published>,
    pub cors: Option<Arc<jiyu_proxy::cors::Refusals>>,
    /// Where the browser `jiyu browser` starts sends its HTTPS, once the
    /// daemon has the port.
    pub browser_proxy: Option<watch::Receiver<Option<String>>>,
}

impl Api {
    pub fn empty() -> Self {
        let handles = super::state::spawn(
            jiyu_core::registry::Registry::new(jiyu_core::table::Table::new()),
            jiyu_core::health::Health::default(),
        );
        Self {
            configs: super::projects::unread(),
            servers: handles.view,
            events: handles.events,
            ports: handles.tied_ports,
            approvals: handles.approvals,
            core: handles.tx,
            rejections: Arc::default(),
            refusals: Arc::default(),
            own: Own::default(),
        }
    }
}

pub struct ControlServer {
    listener: UnixListener,
    path: PathBuf,
    /// Held until the socket is removed, so that one daemon at a time owns
    /// the path. Asking the socket alone was three steps — connect, remove,
    /// bind — and two daemons that both found a stale socket could both
    /// take them: the second removed the first one's new socket, and the
    /// first went on running where no CLI could reach it (ADR 0044).
    _lock: fs::File,
    connections: usize,
    header_read: std::time::Duration,
}

impl ControlServer {
    /// Binding fails if another daemon is still answering on the socket.
    pub async fn bind(path: &Path) -> anyhow::Result<Self> {
        let dir = path
            .parent()
            .context("the control socket path has no parent directory")?;
        prepare_private_dir(dir)?;

        let lock_path = path.with_extension("lock");
        let lock =
            fs::File::create(&lock_path).with_context(|| format!("opening {}", lock_path.display()))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => {
                return Err(AlreadyRunning(path.to_owned()).into());
            }
            Err(fs::TryLockError::Error(err)) => {
                return Err(err).with_context(|| format!("locking {}", lock_path.display()));
            }
        }

        // A daemon from before the lock holds none, and still answers.
        if fs::symlink_metadata(path).is_ok() {
            if UnixStream::connect(path).await.is_ok() {
                return Err(AlreadyRunning(path.to_owned()).into());
            }
            fs::remove_file(path).with_context(|| format!("removing stale socket {}", path.display()))?;
        }

        let listener =
            UnixListener::bind(path).with_context(|| format!("binding control socket {}", path.display()))?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("making the control socket {} private", path.display()))?;
        Ok(Self {
            listener,
            path: path.to_owned(),
            _lock: lock,
            connections: CONNECTIONS,
            header_read: HEADER_READ,
        })
    }

    pub async fn serve(
        self,
        api: Api,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> anyhow::Result<()> {
        let mut shutdown = std::pin::pin!(shutdown);
        let slots = Arc::new(Semaphore::new(self.connections));
        let mut patience = jiyu_proxy::accept::Patience::default();
        loop {
            let (slot, (stream, _)) = tokio::select! {
                () = &mut shutdown => break,
                accepted = async {
                    let slot = slots.clone().acquire_owned().await;
                    let accepted = patience
                        .accept(|| self.listener.accept(), || self.path.display())
                        .await;
                    (slot, accepted)
                } => accepted,
            };
            let Ok(slot) = slot else {
                break;
            };
            // Read once, from the connection itself: the socket's own
            // permissions already keep others out, and this holds even if
            // they are loosened.
            let peer = stream.peer_cred().ok().map(|cred| cred.uid());
            if !peer_allowed(peer, jiyu_platform::current_uid()) {
                tracing::warn!(?peer, "refused a control connection from another user");
                continue;
            }
            let api = api.clone();
            let header_read = self.header_read;
            tokio::spawn(async move {
                let _slot = slot;
                let service = service_fn(move |req| {
                    let api = api.clone();
                    async move { Ok::<_, Infallible>(answer(&api, req).await) }
                });
                if let Err(err) = http1::Builder::new()
                    .timer(TokioTimer::new())
                    .header_read_timeout(header_read)
                    .serve_connection(TokioIo::new(stream), service)
                    .await
                {
                    tracing::debug!(%err, "a control connection ended");
                }
            });
        }
        match fs::remove_file(&self.path) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => {
                Err(err).with_context(|| format!("removing the control socket {}", self.path.display()))
            }
            _ => Ok(()),
        }
    }
}

fn peer_allowed(peer: Option<u32>, own: u32) -> bool {
    peer == Some(own)
}

async fn answer(api: &Api, req: Request<Incoming>) -> Response<Body> {
    let method = req.method().clone();
    match req.uri().path() {
        STATUS_PATH => match method {
            Method::GET => json(&Status {
                daemon_version: env!("CARGO_PKG_VERSION").to_owned(),
                api_version: API_VERSION,
                usage: Some(usage()),
                pid: Some(std::process::id()),
                browser_proxy: api
                    .own
                    .browser_proxy
                    .as_ref()
                    .and_then(|addr| addr.borrow().clone()),
            }),
            _ => not_allowed(),
        },
        SERVERS_PATH => match method {
            Method::GET => {
                let why = ports_explanation(api).await;
                let mut servers = servers(api, why.as_deref()).await;
                servers.reserved = api.own.reserved.now().await;
                json(&servers)
            }
            _ => not_allowed(),
        },
        PORTS_PATH => match method {
            Method::GET => json(&jiyu_core::state::tied(&api.ports.borrow())),
            Method::POST => tie_ports(api, req).await,
            _ => not_allowed(),
        },
        EVENTS_PATH => match method {
            Method::GET => events(api),
            _ => not_allowed(),
        },
        LOG_PATH => match method {
            Method::GET => log(api, req.uri().query()).await,
            _ => not_allowed(),
        },
        LOG_FOLLOW_PATH => match method {
            Method::GET => follow_log(api, req.uri().query()),
            _ => not_allowed(),
        },
        CHOICES_PATH => match method {
            Method::POST => set_choices(api, req).await,
            _ => not_allowed(),
        },
        RESERVE_PATH => match method {
            Method::POST => reserve(api, req).await,
            _ => not_allowed(),
        },
        APPROVALS_PATH => match method {
            Method::GET => json(&**api.approvals.borrow()),
            Method::POST => approve(api, req).await,
            _ => not_allowed(),
        },
        CORS_PATH => match method {
            Method::GET => json(&api.own.cors.as_ref().map_or_default(|seen| seen.now())),
            _ => not_allowed(),
        },
        TAKE_PATH => match method {
            Method::POST => match read_json::<jiyu_api::Take>(req).await {
                Some(take) => json(&api.own.reserved.take(take.port, take.stop).await),
                None => empty(StatusCode::BAD_REQUEST),
            },
            _ => not_allowed(),
        },
        _ => empty(StatusCode::NOT_FOUND),
    }
}

fn not_allowed() -> Response<Body> {
    empty(StatusCode::METHOD_NOT_ALLOWED)
}

async fn ports_explanation(api: &Api) -> Option<String> {
    let explain = api.own.ports_explanation?;
    let missing = api
        .servers
        .borrow()
        .health_of(Item::StandardPorts)
        .is_some_and(|row| !row.ok);
    if !missing {
        return None;
    }
    tokio::task::spawn_blocking(explain).await.ok()
}

const LAST_LINES: usize = 200;

async fn log(api: &Api, query: Option<&str>) -> Response<Body> {
    let lines = asked(query, "lines").unwrap_or(LAST_LINES);
    let Some(path) = api.own.log.clone() else {
        return json(&jiyu_api::Log {
            path: None,
            lines: Vec::new(),
            previous: None,
            end: None,
        });
    };
    let read = tokio::task::spawn_blocking({
        let path = path.clone();
        move || super::logfile::tail(&path, lines)
    })
    .await;
    let (shown, end) = match read {
        Ok(Ok(read)) => read,
        Ok(Err(err)) => {
            tracing::warn!(%err, path = %path.display(), "the log could not be read");
            return empty(StatusCode::INTERNAL_SERVER_ERROR);
        }
        Err(_) => return empty(StatusCode::INTERNAL_SERVER_ERROR),
    };
    let previous = super::logfile::previous_path(&path);
    json(&jiyu_api::Log {
        path: Some(path.display().to_string()),
        previous: (shown.len() < lines && previous.exists()).then(|| previous.display().to_string()),
        lines: shown,
        end: Some(end),
    })
}

fn asked<T: std::str::FromStr>(query: Option<&str>, name: &str) -> Option<T> {
    query?
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find_map(|(key, value)| (key == name).then(|| value.parse().ok())?)
}

fn follow_log(api: &Api, query: Option<&str>) -> Response<Body> {
    let Some(path) = api.own.log.clone() else {
        return empty(StatusCode::NOT_FOUND);
    };
    let from = asked(query, "from").unwrap_or_else(|| std::fs::metadata(&path).map_or(0, |meta| meta.len()));
    let lines = super::logfile::follow(path, from).filter_map(|line| {
        let json = serde_json::to_string(&line).ok()?;
        Some(Ok(Frame::data(Bytes::from(format!("data: {json}\n\n")))))
    });
    sse(lines)
}

async fn servers(api: &Api, ports_explanation: Option<&str>) -> Servers {
    let listed = Arc::clone(&api.servers.borrow());
    let mut servers = tokio::task::spawn_blocking({
        let listed = Arc::clone(&listed);
        move || {
            let mut servers = Servers::clone(&listed);
            note_branch_switches(&mut servers);
            servers
        }
    })
    .await
    .unwrap_or_else(|err| {
        tracing::warn!(%err, "reading the branch of each worktree panicked");
        Servers::clone(&listed)
    });
    let configs = Arc::clone(&api.configs.borrow());
    let approvals = Arc::clone(&api.approvals.borrow());
    note_changed_configs(&mut servers, &configs, &approvals);
    if let Some(why) = ports_explanation.filter(|why| !why.is_empty())
        && let Some(row) = servers
            .health
            .iter_mut()
            .find(|row| row.item == Item::StandardPorts.name() && !row.ok)
    {
        let cause = row.cause.get_or_insert_with(String::new);
        if !cause.is_empty() {
            cause.push_str("; ");
        }
        cause.push_str(why);
    }
    let shared = api
        .own
        .network
        .as_ref()
        .and_then(|network| network.borrow().clone());
    servers.network = shared.as_ref().map(|shared| shared.network.clone());
    for server in &mut servers.running {
        let host = server.url.strip_prefix("https://").unwrap_or(&server.url);
        server.network_url = shared
            .as_ref()
            .and_then(|shared| shared.names.get(host))
            .map(|name| format!("https://{name}"));
        let turned = api.rejections.get(host);
        let refused = api.refusals.get(host);
        if let Some(turned) = turned
            && server.pids.contains(&turned.pid)
        {
            server.rejected = Some(jiyu_api::HostCheck {
                framework: turned.rejection.framework.to_owned(),
                file: turned.rejection.file.to_owned(),
                diff: turned.rejection.diff_for(host),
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

/// Nothing is polled. A branch switched under a running dev server is not
/// something jiyu can see happening — no process starts or stops, no port
/// changes, and the server keeps serving because HMR handles the files — so
/// the core cannot hold this and the daemon does not try to. The reading
/// happens here instead, when someone asks for the list, which is the same
/// one `HEAD` per running server at the same freshness the CLI got by doing
/// it itself. What UI の分離 and 常駐時の資源 together rule out is a
/// background poll, and answering on request is not one (#185).
///
/// What it costs one answer, at the size 規模 names: 2.35 ms to read all 50
/// worktrees, against the 3.4 ms round trip the caller has already paid by
/// the time this runs — two thirds of a cost it cannot avoid, and none new,
/// because the CLI made these very reads on the other side of the socket
/// until now (`scale::the_branch_of_every_worktree_costs_little_of_one_answer`).
///
/// So no cache. One keyed on the worktree would have to be invalidated by
/// the branch switch, which is the one thing the daemon cannot see happening
/// — so it would either answer with a branch the user left, or re-read the
/// same `HEAD` to find out, and save nothing.
///
/// It does mean two answers a second apart can disagree, because between
/// them the user switched. That is the point — the answer is about the
/// worktree now, not about the URL, which has not changed and will not
/// (ADR 0017).
///
/// Nothing is read for the stopped names: a URL that serves nothing cannot
/// be trusted wrongly, and there can be ten times as many of them.
pub fn note_branch_switches(servers: &mut Servers) {
    use jiyu_api::BranchNow;
    use jiyu_detect::git::CheckedOut;

    for server in &mut servers.running {
        // Outside Git, or named after the worktree's directory because HEAD
        // was detached when it started: there is no branch in the URL for a
        // branch to differ from.
        let (Some(worktree), Some(named)) = (&server.place.worktree, &server.place.branch) else {
            continue;
        };
        server.branch_now = match jiyu_detect::git::checked_out(Path::new(worktree)) {
            CheckedOut::Branch(branch) if &branch != named => Some(BranchNow::Branch { name: branch }),
            CheckedOut::Detached => Some(BranchNow::Detached),
            // The worktree still agrees with the URL, or it is gone and
            // there is nothing to compare. A gone worktree reads as itself:
            // the daemon reclaims its URL, and calling it a branch switch
            // here would be saying something false in the meantime.
            CheckedOut::Branch(_) | CheckedOut::Unknown => None,
        };
    }
}

pub fn note_changed_configs(
    servers: &mut Servers,
    configs: &super::projects::Configs,
    approvals: &crate::approval::Approvals,
) {
    let mut roots: Vec<&str> = servers.running.iter().map(|server| server.place.root()).collect();
    roots.sort_unstable();
    roots.dedup();
    servers.reapprove.clear();
    servers.unapproved.clear();
    for root in roots {
        let Some(config) = configs.get(Path::new(root)) else {
            continue;
        };
        let listed = match config.standing(approvals) {
            _ if !config.asks_approval => continue,
            crate::approval::Standing::Changed => &mut servers.reapprove,
            crate::approval::Standing::Unapproved => &mut servers.unapproved,
            crate::approval::Standing::Approved => continue,
        };
        listed.push(jiyu_api::Reapprove {
            root: root.to_owned(),
            file: config.path.display().to_string(),
        });
    }
}

async fn approve(api: &Api, req: Request<Incoming>) -> Response<Body> {
    let Some(change) = read_json::<jiyu_api::Approve>(req).await else {
        return empty(StatusCode::BAD_REQUEST);
    };
    let asked = ask(&api.core, |reply| Asked::Approve {
        project: change.project,
        rewritten_from: change.rewritten_from,
        reply,
    });
    match asked.await {
        Ok(standing) => json(&standing),
        Err(Unavailable) => empty(StatusCode::SERVICE_UNAVAILABLE),
    }
}

async fn tie_ports(api: &Api, req: Request<Incoming>) -> Response<Body> {
    let Some(change) = read_json::<jiyu_api::PortChange>(req).await else {
        return empty(StatusCode::BAD_REQUEST);
    };
    match ask(&api.core, |reply| Asked::Ports { change, reply }).await {
        Ok(ports) => json(&ports),
        Err(Unavailable) => empty(StatusCode::SERVICE_UNAVAILABLE),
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
    let jiyu_api::Reserve {
        process,
        dir,
        command,
    } = asked;
    let Ok(placement) = tokio::task::spawn_blocking(move || jiyu_detect::git::place(&dir)).await else {
        return empty(StatusCode::INTERNAL_SERVER_ERROR);
    };
    let asked = ask(&api.core, |reply| Asked::Reserve {
        mark: process,
        command,
        placement: Box::new(placement),
        reply,
    });
    match asked.await {
        Ok(Ok(reserved)) => json(&reserved),
        Ok(Err(why)) => {
            let mut refused = json(&why);
            *refused.status_mut() = match why {
                jiyu_api::NotReserved::NoStandardPorts => StatusCode::SERVICE_UNAVAILABLE,
                jiyu_api::NotReserved::TableFull => StatusCode::INSUFFICIENT_STORAGE,
            };
            refused
        }
        Err(Unavailable) => empty(StatusCode::SERVICE_UNAVAILABLE),
    }
}

struct Unavailable;

async fn ask<T>(
    core: &mpsc::Sender<Asked>,
    question: impl FnOnce(oneshot::Sender<T>) -> Asked,
) -> Result<T, Unavailable> {
    let (reply, answered) = oneshot::channel();
    core.send(question(reply)).await.map_err(|_| Unavailable)?;
    answered.await.map_err(|_| Unavailable)
}

/// Records what the user accepted or turned down, so that the running
/// daemon stops announcing a part they turned down.
async fn set_choices(api: &Api, req: Request<Incoming>) -> Response<Body> {
    let Some(change) = read_json::<jiyu_api::ChoiceChange>(req).await else {
        return empty(StatusCode::BAD_REQUEST);
    };
    let msg = super::state::Msg::Declined {
        items: change.items,
        declined: change.declined,
    };
    if api.core.send(msg.into()).await.is_err() {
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

fn events(api: &Api) -> Response<Body> {
    let events = BroadcastStream::new(api.events.subscribe()).filter_map(|event| {
        let frame = match event {
            Ok(event) => format!("data: {}\n\n", serde_json::to_string(&event).ok()?),
            Err(BroadcastStreamRecvError::Lagged(missed)) => {
                format!(
                    "event: {LAGGED_EVENT}\ndata: {}\n\n",
                    serde_json::to_string(&Lagged { missed }).ok()?
                )
            }
        };
        Some(Ok(Frame::data(Bytes::from(frame))))
    });
    sse(events)
}

fn sse(
    frames: impl tokio_stream::Stream<Item = Result<Frame<Bytes>, Infallible>> + Send + Sync + 'static,
) -> Response<Body> {
    let keep_alive =
        IntervalStream::new(tokio::time::interval(KEEP_ALIVE)).map(|_| Ok(Frame::data(Bytes::from(":\n\n"))));
    Response::builder()
        .header(CONTENT_TYPE, "text/event-stream")
        .header(CACHE_CONTROL, "no-store")
        .body(StreamBody::new(frames.merge(keep_alive)).boxed())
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
    let meta = fs::metadata(dir).with_context(|| format!("reading {}", dir.display()))?;
    if meta.uid() != jiyu_platform::current_uid() {
        bail!(
            "{} is owned by another user, so jiyu will not keep its control socket there; \
             `chown` it to yourself or remove it",
            dir.display()
        );
    }
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
        .with_context(|| format!("making {} private", dir.display()))?;
    Ok(())
}

#[derive(Debug)]
pub struct AlreadyRunning(PathBuf);

impl std::fmt::Display for AlreadyRunning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "another jiyu daemon is already running on {}; stop it with `jiyu daemon stop`, \
             or with Ctrl-C where `jiyu daemon run` is running, before starting another",
            self.0.display()
        )
    }
}

impl std::error::Error for AlreadyRunning {}

pub fn shutdown_signal() -> impl Future<Output = ()> + Send + 'static {
    use tokio::signal::unix::{SignalKind, signal};
    let mut interrupt = signal(SignalKind::interrupt()).expect("installing the SIGINT handler");
    let mut terminate = signal(SignalKind::terminate()).expect("installing the SIGTERM handler");
    async move {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
        tracing::info!("shutting down");
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::process::Command;

    use jiyu_api::{BranchNow, Place, RunningServer};

    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args([
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    fn repo(tmp: &Path) -> PathBuf {
        let root = tmp.join("shop");
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-q"]);
        std::fs::write(root.join("README"), "x").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-q", "-m", "init"]);
        std::fs::canonicalize(&root).unwrap()
    }

    fn running(worktree: Option<&Path>, branch: Option<&str>) -> Servers {
        let dir = worktree.map_or_else(|| PathBuf::from("/src/scratch"), Path::to_path_buf);
        Servers {
            running: vec![RunningServer {
                url: "https://fix-cart.shop.localhost".into(),
                collides_with: None,
                branch_now: None,
                rejected: None,
                refused_upgrade: None,
                network_url: None,
                place: Place {
                    worktree: worktree.map(|w| w.display().to_string()),
                    repo: Some("shop".into()),
                    branch: branch.map(str::to_owned),
                    dir: dir.display().to_string(),
                },
                pid: 1,
                pids: vec![1],
                port: 5173,
                process_name: "node".into(),
            }],
            ..Servers::default()
        }
    }

    fn branch_now(servers: &Servers) -> Option<BranchNow> {
        let mut servers = servers.clone();
        note_branch_switches(&mut servers);
        servers.running[0].branch_now.clone()
    }

    #[test]
    fn the_answer_says_which_branch_the_worktree_is_on_now() {
        let tmp = tempfile::tempdir().unwrap();
        let root = repo(tmp.path());

        let mut servers = running(Some(&root), Some("fix/cart"));
        note_branch_switches(&mut servers);
        assert_eq!(
            servers.running[0].branch_now,
            Some(BranchNow::Branch { name: "main".into() })
        );
        let line = crate::ls::ls(&servers, false);
        assert!(
            line.contains("shop  fix/cart  port 5173  pid 1  (now on main)"),
            "{line}"
        );

        git(&root, &["checkout", "-q", "-b", "fix/cart"]);
        assert_eq!(branch_now(&servers), None);
        assert!(!crate::ls::ls(&running(Some(&root), Some("fix/cart")), false).contains("(now"));
    }

    #[test]
    fn nothing_is_said_when_there_is_no_branch_to_compare() {
        let tmp = tempfile::tempdir().unwrap();
        let root = repo(tmp.path());

        git(&root, &["checkout", "-q", "--detach"]);
        assert_eq!(
            branch_now(&running(Some(&root), Some("main"))),
            Some(BranchNow::Detached)
        );
        // The URL of a server started on a detached HEAD is named after the
        // directory, so a branch checked out later contradicts nothing.
        assert_eq!(branch_now(&running(Some(&root), None)), None);

        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(branch_now(&running(Some(&root), Some("main"))), None);

        assert_eq!(branch_now(&running(None, None)), None);
    }

    #[test]
    fn a_never_approved_rewrite_or_cors_allowance_is_named_too() {
        let tmp = tempfile::tempdir().unwrap();
        let root = repo(tmp.path());
        let config = root.join("jiyu.toml");
        let approvals = crate::approval::Approvals::default();
        let unapproved = |servers: &mut Servers| {
            let configs =
                super::super::projects::Configs::read([root.clone()], &approvals, crate::approval::read);
            note_changed_configs(servers, &configs, &approvals);
            servers.unapproved.clone()
        };

        std::fs::write(&config, "[services]\nweb = 5173\n").unwrap();
        assert!(unapproved(&mut running(Some(&root), None)).is_empty());

        let named = [jiyu_api::Reapprove {
            root: root.display().to_string(),
            file: config.display().to_string(),
        }];
        std::fs::write(&config, "[cors]\nallow = [\"api\"]\n").unwrap();
        assert_eq!(unapproved(&mut running(Some(&root), None)), named);
        std::fs::write(&config, "[rewrite.api]\norigin = \"http://localhost:3000\"\n").unwrap();
        assert_eq!(unapproved(&mut running(Some(&root), None)), named);
    }

    #[test]
    fn a_changed_file_that_sets_nothing_needing_approval_is_not_listed_for_re_approval() {
        let tmp = tempfile::tempdir().unwrap();
        let root = repo(tmp.path());
        let config = root.join("jiyu.toml");
        let mut approvals = crate::approval::Approvals::default();
        let reapprove = |servers: &mut Servers, approvals: &crate::approval::Approvals| {
            let configs =
                super::super::projects::Configs::read([root.clone()], approvals, crate::approval::read);
            note_changed_configs(servers, &configs, approvals);
            servers.reapprove.clone()
        };

        std::fs::write(&config, "[cors]\nallow = [\"api\"]\n").unwrap();
        approvals.approve(crate::approval::read(&root).unwrap().project, 0);
        assert!(reapprove(&mut running(Some(&root), None), &approvals).is_empty());

        std::fs::write(&config, "[cors]\nallow = [\"api\", \"auth\"]\n").unwrap();
        assert_eq!(
            reapprove(&mut running(Some(&root), None), &approvals),
            [jiyu_api::Reapprove {
                root: root.display().to_string(),
                file: config.display().to_string(),
            }]
        );

        std::fs::write(&config, "[services]\nweb = 5173\n").unwrap();
        assert!(reapprove(&mut running(Some(&root), None), &approvals).is_empty());
    }

    #[test]
    fn only_the_daemons_own_user_may_connect() {
        let own = jiyu_platform::current_uid();
        assert!(peer_allowed(Some(own), own));
        assert!(!peer_allowed(Some(own.wrapping_add(1)), own));
        assert!(!peer_allowed(Some(0), 501));
        assert!(!peer_allowed(None, own));
    }

    #[tokio::test]
    async fn a_second_daemon_is_told_how_to_stop_the_first() {
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("run/jiyu.sock");
        let _first = ControlServer::bind(&socket).await.unwrap();
        let Err(err) = ControlServer::bind(&socket).await else {
            panic!("a second daemon bound the same socket");
        };
        let said = format!("{err:#}");
        assert!(said.contains("already running on"), "{said}");
        assert!(said.contains("run/jiyu.sock"), "{said}");
        assert!(said.contains("`jiyu daemon stop`"), "{said}");
    }

    async fn served(server: ControlServer, socket: &Path) -> UnixStream {
        tokio::spawn(server.serve(Api::empty(), std::future::pending()));
        UnixStream::connect(socket).await.unwrap()
    }

    async fn answer_to(stream: &mut UnixStream, request: &[u8]) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let _ = stream.write_all(request).await;
        let mut answer = Vec::new();
        let _ =
            tokio::time::timeout(std::time::Duration::from_secs(5), stream.read_to_end(&mut answer)).await;
        String::from_utf8_lossy(&answer).into_owned()
    }

    #[tokio::test]
    async fn a_json_body_over_the_limit_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("run/jiyu.sock");
        let mut stream = served(ControlServer::bind(&socket).await.unwrap(), &socket).await;
        let body = "x".repeat(64 * 1024 + 1);
        let request = format!(
            "POST {APPROVALS_PATH} HTTP/1.1\r\nHost: jiyu\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let answer = answer_to(&mut stream, request.as_bytes()).await;
        assert!(answer.starts_with("HTTP/1.1 400"), "{answer}");
    }

    #[tokio::test]
    async fn more_than_a_hundred_header_fields_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("run/jiyu.sock");
        let mut stream = served(ControlServer::bind(&socket).await.unwrap(), &socket).await;
        let fields: String = "X-Field: x\r\n".repeat(101);
        let request = format!("GET {STATUS_PATH} HTTP/1.1\r\nHost: jiyu\r\n{fields}\r\n");
        let answer = answer_to(&mut stream, request.as_bytes()).await;
        assert!(answer.starts_with("HTTP/1.1 431"), "{answer}");
    }

    #[tokio::test]
    async fn a_request_head_not_sent_in_time_closes_the_connection() {
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("run/jiyu.sock");
        let mut server = ControlServer::bind(&socket).await.unwrap();
        server.header_read = std::time::Duration::from_millis(200);
        let mut stream = served(server, &socket).await;
        let answer = answer_to(&mut stream, format!("GET {STATUS_PATH} HTTP/1.1\r\n").as_bytes()).await;
        assert_eq!(answer, "");
    }

    #[tokio::test]
    async fn a_connection_past_the_limit_waits_for_a_free_one() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let tmp = tempfile::tempdir().unwrap();
        let socket = tmp.path().join("run/jiyu.sock");
        let mut server = ControlServer::bind(&socket).await.unwrap();
        server.connections = 1;
        let first = served(server, &socket).await;
        let mut second = UnixStream::connect(&socket).await.unwrap();
        second
            .write_all(
                format!("GET {STATUS_PATH} HTTP/1.1\r\nHost: jiyu\r\nConnection: close\r\n\r\n").as_bytes(),
            )
            .await
            .unwrap();
        let mut answer = Vec::new();
        let waited = tokio::time::timeout(
            std::time::Duration::from_millis(300),
            second.read_to_end(&mut answer),
        )
        .await;
        assert!(
            waited.is_err(),
            "answered past the limit: {}",
            String::from_utf8_lossy(&answer)
        );
        drop(first);
        let answer = answer_to(&mut second, b"").await;
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
    }
}
