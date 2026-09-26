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
    API_VERSION, CHOICES_PATH, EVENTS_PATH, Event, LOG_FOLLOW_PATH, LOG_PATH, PORTS_PATH, RESERVE_PATH,
    SERVERS_PATH, STATUS_PATH, Servers, Status,
};
use jiyu_core::health::Item;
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
    pub core: Option<mpsc::Sender<super::state::Incoming>>,
    /// What the proxy has seen dev servers turn away at their host check.
    /// `None` in a test with no proxy behind it.
    pub rejections: Option<Arc<jiyu_proxy::compat::Rejections>>,
    /// What the proxy has seen dev servers refuse a WebSocket handshake
    /// for. `None` in a test with no proxy behind it.
    pub refusals: Option<Arc<jiyu_proxy::compat::Refusals>>,
    /// What the daemon can say about itself.
    pub own: Own,
}

/// What the daemon knows about itself and nothing else does: where its
/// output goes, and why it lacks the standard ports. Both used to be read
/// off disk by the CLI, which is a path a second UI would not have (#202).
#[derive(Clone, Default)]
pub struct Own {
    /// Where the daemon's stdout and stderr go, or `None` while they go to
    /// the terminal it was started from.
    pub log: Option<PathBuf>,
    /// How to explain, on request, why the daemon does not have ports 80
    /// and 443: launchd's own words, written down when they were heard,
    /// and whatever holds the ports now. `None` for a daemon launchd did
    /// not start, which never asked for them.
    pub ports_explanation: Option<fn() -> String>,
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
            own: Own::default(),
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
        (&Method::GET, SERVERS_PATH) => {
            let why = ports_explanation(api).await;
            json(&servers(api, why.as_deref()))
        }
        (&Method::GET, PORTS_PATH) => json(&super::state::tied(&api.ports.borrow())),
        (&Method::GET, EVENTS_PATH) => events(api),
        (&Method::GET, LOG_PATH) => log(api, req.uri().query()).await,
        (&Method::GET, LOG_FOLLOW_PATH) => follow_log(api),
        (&Method::POST, PORTS_PATH) => tie_ports(api, req).await,
        (&Method::POST, CHOICES_PATH) => set_choices(api, req).await,
        (&Method::POST, RESERVE_PATH) => reserve(api, req).await,
        (
            _,
            STATUS_PATH | SERVERS_PATH | PORTS_PATH | EVENTS_PATH | LOG_PATH | LOG_FOLLOW_PATH | CHOICES_PATH
            | RESERVE_PATH,
        ) => empty(StatusCode::METHOD_NOT_ALLOWED),
        _ => empty(StatusCode::NOT_FOUND),
    }
}

/// Why the daemon lacks the standard ports, read when someone asks and only
/// while the row says they are missing: the reading lists this user's
/// listeners, which is not something to do on every answer.
async fn ports_explanation(api: &Api) -> Option<String> {
    let explain = api.own.ports_explanation?;
    let missing = api
        .servers
        .borrow()
        .health
        .iter()
        .any(|row| row.item == Item::StandardPorts.name() && !row.ok);
    if !missing {
        return None;
    }
    tokio::task::spawn_blocking(explain).await.ok()
}

/// How many lines `GET /v1/log` shows when it is not told.
const LAST_LINES: usize = 200;

/// The end of the daemon's own log (#202).
async fn log(api: &Api, query: Option<&str>) -> Response<Body> {
    let lines = query
        .into_iter()
        .flat_map(|query| query.split('&'))
        .find_map(|pair| pair.strip_prefix("lines=")?.parse::<usize>().ok())
        .unwrap_or(LAST_LINES);
    let Some(path) = api.own.log.clone() else {
        return json(&jiyu_api::Log {
            path: None,
            lines: Vec::new(),
            previous: None,
        });
    };
    let read = tokio::task::spawn_blocking({
        let path = path.clone();
        move || super::logfile::tail(&path, lines)
    })
    .await;
    let (shown, _) = match read {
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
    })
}

/// What the daemon writes to its log from now on, as it writes it.
fn follow_log(api: &Api) -> Response<Body> {
    let Some(path) = api.own.log.clone() else {
        return empty(StatusCode::NOT_FOUND);
    };
    let from = std::fs::metadata(&path).map_or(0, |meta| meta.len());
    let lines = super::logfile::follow(path, from).filter_map(|line| {
        let json = serde_json::to_string(&line).ok()?;
        Some(Ok(Frame::data(Bytes::from(format!("data: {json}\n\n")))))
    });
    sse(lines)
}

/// The core's view of the servers, with what the proxy saw and what the
/// worktrees have checked out added to it.
///
/// Neither a host check rejection nor a refused WebSocket handshake is in
/// the view the core publishes, because the core never learns of them: the
/// proxy sees both the refusal and the request that ends it, so it keeps
/// them, and this reads them as the answer is written. That also makes the
/// answer as fresh as the last request rather than as fresh as the last
/// message the core handled. [`note_branch_switches`] is here for the same
/// reason.
fn servers(api: &Api, ports_explanation: Option<&str>) -> Servers {
    let mut servers = Servers::clone(&api.servers.borrow());
    note_branch_switches(&mut servers);
    // launchd's own words about the ports, and who holds them now, on the
    // row that says they are missing: the row is what every UI reads, so
    // the reason is where the row is (#202).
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

/// Says, for each running dev server, which branch its worktree has checked
/// out when that is no longer the branch its URL was named for
/// (requirements: URL の割り当て).
///
/// Nothing is polled. A branch switched under a running dev server is not
/// something jiyu can see happening — no process starts or stops, no port
/// changes, and the server keeps serving because HMR handles the files — so
/// the core cannot hold this and the daemon does not try to. The reading
/// happens here instead, when someone asks for the list, which is the same
/// one `HEAD` per running server at the same freshness the CLI got by doing
/// it itself. What UI の分離 and 常駐時の資源 together rule out is a
/// background poll, and answering on request is not one (#185).
///
/// It is here rather than in the CLI so that every client of the control API
/// gets the warning #95 exists for. A UI that read `branch_now: null` could
/// not tell "the branches agree" from "nobody looked", so the warning simply
/// was not there for anyone but `jiyu ls`.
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

/// Ties a port to a directory, or unties one, and answers with the ties
/// that remain (ADR 0024).
async fn tie_ports(api: &Api, req: Request<Incoming>) -> Response<Body> {
    let Some(change) = read_json::<jiyu_api::PortChange>(req).await else {
        return empty(StatusCode::BAD_REQUEST);
    };
    let Some(core) = &api.core else {
        return empty(StatusCode::SERVICE_UNAVAILABLE);
    };
    let (reply, answered) = tokio::sync::oneshot::channel();
    let ask = super::state::Incoming::Ask {
        msg: super::state::Msg::Ports { change },
        reply,
    };
    if core.send(ask).await.is_err() {
        return empty(StatusCode::SERVICE_UNAVAILABLE);
    }
    match answered.await {
        Ok(super::state::Answer::Ports(ports)) => json(&ports),
        Ok(_) | Err(_) => empty(StatusCode::SERVICE_UNAVAILABLE),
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
    let (reply, answered) = tokio::sync::oneshot::channel();
    let ask = super::state::Incoming::Ask {
        msg: super::state::Msg::Reserve {
            mark: process,
            command,
            placement: Box::new(placement),
        },
        reply,
    };
    if core.send(ask).await.is_err() {
        return empty(StatusCode::SERVICE_UNAVAILABLE);
    }
    match answered.await {
        Ok(super::state::Answer::Reserved(Some(reserved))) => json(&reserved),
        // The table is full of running servers: no name to give (ADR 0017).
        Ok(super::state::Answer::Reserved(None)) => empty(StatusCode::INSUFFICIENT_STORAGE),
        Ok(_) | Err(_) => empty(StatusCode::SERVICE_UNAVAILABLE),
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
    if core.send(msg.into()).await.is_err() {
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
    sse(events)
}

/// A Server-Sent Events answer carrying `frames`, kept alive while idle.
fn sse(
    frames: impl tokio_stream::Stream<Item = Result<Frame<Bytes>, Infallible>> + Send + Sync + 'static,
) -> Response<Body> {
    // A comment keeps the stream alive and shows up as nothing to the client.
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

    /// A repository at `<tmp>/shop`, on `main`, with one commit.
    fn repo(tmp: &Path) -> PathBuf {
        let root = tmp.join("shop");
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-q"]);
        std::fs::write(root.join("README"), "x").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-q", "-m", "init"]);
        std::fs::canonicalize(&root).unwrap()
    }

    /// One running dev server, named while `branch` was checked out in
    /// `worktree`.
    fn running(worktree: Option<&Path>, branch: Option<&str>) -> Servers {
        let dir = worktree.map_or_else(|| PathBuf::from("/src/scratch"), Path::to_path_buf);
        Servers {
            running: vec![RunningServer {
                url: "https://fix-cart.shop.localhost".into(),
                collides_with: None,
                branch_now: None,
                rejected: None,
                refused_upgrade: None,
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

    /// The URL keeps the branch it was named for, so the worktree can move
    /// out from under it; that is what the answer has to show (#95).
    #[test]
    fn the_answer_says_which_branch_the_worktree_is_on_now() {
        let tmp = tempfile::tempdir().unwrap();
        let root = repo(tmp.path());

        // Started on fix/cart; the user has since switched back to main.
        let mut servers = running(Some(&root), Some("fix/cart"));
        note_branch_switches(&mut servers);
        assert_eq!(
            servers.running[0].branch_now,
            Some(BranchNow::Branch { name: "main".into() })
        );
        let line = crate::cli::ls(&servers, false);
        assert!(
            line.contains("shop  fix/cart  port 5173  pid 1  (now on main)"),
            "{line}"
        );

        // Back on the branch the URL was named for: nothing to say.
        git(&root, &["checkout", "-q", "-b", "fix/cart"]);
        assert_eq!(branch_now(&servers), None);
        assert!(!crate::cli::ls(&running(Some(&root), Some("fix/cart")), false).contains("(now"));
    }

    /// A detached HEAD, a worktree that is gone, and a server outside Git
    /// each have no branch to differ, and none of them is a branch switch.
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
}
