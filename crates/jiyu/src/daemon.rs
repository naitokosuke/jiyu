use std::collections::BTreeMap;
use std::convert::Infallible;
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
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::serve::IncomingStream;
use jiyu_api::{API_VERSION, EVENTS_PATH, Event, SERVERS_PATH, STATUS_PATH, Servers, Status};
use jiyu_core::health::{Check, Health, History, Item};
use jiyu_core::registry::Registry;
use jiyu_core::table::Record;
use tokio::net::{TcpListener, UnixListener, UnixStream};
use tokio::sync::{broadcast, mpsc, watch};
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::{Stream, StreamExt};

use crate::store::Store;

pub mod detector;
pub mod notifier;
pub mod state;

/// How often kept names are checked for deleted worktrees, branches, and directories.
const RECLAIM_INTERVAL: Duration = Duration::from_secs(30);

/// How often the OS trust store is asked about jiyu's root (docs/design/README.md).
const TRUST_CHECK_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// Where the proxy listens until the standard ports arrive: the unprivileged
/// `port` (ADR 0006), on both loopbacks, since an assigned name may resolve
/// to either (ADR 0003).
fn fallback_addrs(port: u16) -> [String; 2] {
    [format!("127.0.0.1:{port}"), format!("[::1]:{port}")]
}

/// Runs the daemon in the foreground until SIGINT or SIGTERM.
pub async fn run() -> anyhow::Result<()> {
    let data_dir = jiyu_platform::paths::data_dir()?;
    let store = Store::new(data_dir.join("assignments.json"));
    let mut table = store.load()?;
    // Names for processes running from `/` are no longer assigned (they are
    // apps, not dev servers); drop any kept from before that rule.
    for record in table.reclaim(|key| key.dir.parent().is_none()) {
        tracing::info!(url = %state::url(&record.entry.name), "dropped a URL assigned to an app");
    }
    let choices = crate::choices::Choices::load()?;
    let health = Health::new(crate::choices::load_history()?, choices.declined);
    let handles = state::spawn(Registry::new(table), health);

    let config_dir = crate::config::dir()?;
    if let Some(ignored) = crate::config::locate(&config_dir).ignored {
        tracing::warn!(file = %ignored.display(), "ignored: config.toml is used instead");
    }
    let config = Arc::new(crate::config::Live::new(config_dir));
    let ports = config.get().ports;

    tokio::spawn(detector::run(handles.tx.clone(), config.clone()));
    tokio::spawn(save_on_change(store, handles.records.clone()));
    let ssr = crate::ssr::Files::new(&data_dir);
    tokio::spawn(write_repos_on_change(ssr.clone(), handles.records.clone()));
    tokio::spawn(save_history_on_change(handles.health_history.clone()));
    tokio::spawn(reclaim_deleted(handles.tx.clone(), handles.records));
    let (notify_urls, urls) = mpsc::unbounded_channel();
    tokio::spawn(announce(handles.announcements, notify_urls, config.clone()));
    tokio::spawn(notifier::run(urls, handles.notices, config.clone()));
    if cfg!(target_os = "macos") {
        if jiyu_platform::notify::available() {
            jiyu_platform::notify::handle_clicks(
                |text| tracing::info!(%text, "copied to the clipboard from a notification"),
            )?;
            tokio::spawn(check_notifications(handles.tx.clone()));
        } else {
            report(
                &handles.tx,
                Item::Notifications,
                failing("jiyu runs outside jiyu.app, so it cannot show notifications"),
            )
            .await;
        }
    }

    let started_at_login = std::env::var("XPC_SERVICE_NAME").as_deref() == Ok(jiyu_platform::service::LABEL);
    report(
        &handles.tx,
        Item::Autostart,
        if started_at_login {
            Check::Ok
        } else {
            failing("jiyu was started by hand, so it will not start at login")
        },
    )
    .await;

    let proxy = Arc::new(jiyu_proxy::Proxy::new(handles.routes.clone()));
    let (http, standard) = listeners("http", &fallback_addrs(ports.http)).await;
    let fallback = format!("{} and {}", ports.http, ports.https);
    report(
        &handles.tx,
        Item::StandardPorts,
        if standard {
            Check::Ok
        } else if started_at_login {
            failing(&format!(
                "launchd did not hand over ports 80 and 443; serving on {fallback}"
            ))
        } else {
            failing(&format!("without launchd, jiyu serves on {fallback}"))
        },
    )
    .await;
    for listener in http {
        if standard {
            // Port 80 sends browsers to the HTTPS URL.
            tokio::spawn(jiyu_proxy::serve_redirect(listener));
        } else {
            // The fallback port forwards plain HTTP until the standard ports
            // are available.
            tokio::spawn(jiyu_proxy::serve(listener, proxy.clone()));
        }
    }
    // Without a CA, HTTPS is unavailable but detection, the HTTP proxy, and
    // the control API keep running.
    let ca_dir = data_dir.join("ca");
    match tls_config(&ca_dir, handles.routes.clone()) {
        Ok(config) => {
            // Made again at every start, so the bundle follows the OS's CAs
            // and the hooks follow this version of jiyu (ADR 0009).
            tokio::task::spawn_blocking(move || {
                if let Err(err) = ssr.write_hooks() {
                    tracing::error!(err = format!("{err:#}"), "writing the shell hooks failed");
                }
                if let Err(err) = ssr.write_bundle() {
                    tracing::error!(err = format!("{err:#}"), "writing the CA bundle for SSR failed");
                }
            });
            for listener in listeners("https", &fallback_addrs(ports.https)).await.0 {
                tokio::spawn(jiyu_proxy::serve_tls(listener, proxy.clone(), config.clone()));
            }
            tokio::spawn(check_trust(jiyu_pki::ca::root_path(&ca_dir), handles.tx.clone()));
        }
        Err(err) => tracing::error!(%err, "HTTPS is unavailable"),
    }

    let path = jiyu_platform::paths::control_socket()?;
    let server = ControlServer::bind(&path).await?;
    tracing::info!(socket = %path.display(), "control API listening");
    server
        .serve(
            Api {
                servers: handles.view,
                events: handles.events,
            },
            shutdown_signal(),
        )
        .await
}

/// Binds each address, logging the ones that fail. A proxy that cannot
/// listen on one address must not stop the rest of the daemon.
/// The standard-port sockets launchd bound for the `name` entry of the
/// `LaunchAgent`, or, when the daemon was not started that way, its own
/// listeners on the unprivileged `fallback` addresses (ADR 0006). The flag
/// tells whether they are the standard ports.
async fn listeners(name: &str, fallback: &[String]) -> (Vec<TcpListener>, bool) {
    let from_launchd = match jiyu_platform::launchd::activate_sockets(name) {
        Ok(sockets) => sockets,
        Err(err) => {
            tracing::error!(%name, %err, "taking the sockets from launchd failed");
            Vec::new()
        }
    };
    if from_launchd.is_empty() {
        return (bind_all(fallback).await, false);
    }
    let listeners = from_launchd
        .into_iter()
        .filter_map(|socket| match TcpListener::from_std(socket) {
            Ok(listener) => {
                if let Ok(addr) = listener.local_addr() {
                    tracing::info!(%addr, "proxy listening on a socket from launchd");
                }
                Some(listener)
            }
            Err(err) => {
                tracing::error!(%err, "using a socket from launchd failed");
                None
            }
        })
        .collect();
    (listeners, true)
}

async fn bind_all(addrs: &[String]) -> Vec<TcpListener> {
    let mut listeners = Vec::new();
    for addr in addrs {
        match TcpListener::bind(addr).await {
            Ok(listener) => {
                tracing::info!(%addr, "proxy listening");
                listeners.push(listener);
            }
            Err(err) => tracing::error!(%addr, %err, "the proxy could not listen"),
        }
    }
    listeners
}

/// Loads the CA from `dir`, creating it first if there is none, and builds
/// the TLS settings that issue leaves for jiyu's names.
///
/// Creating the CA needs no privileges; trusting it is `jiyu trust`'s job.
fn tls_config(dir: &Path, routes: jiyu_proxy::SharedRoutes) -> anyhow::Result<Arc<rustls::ServerConfig>> {
    crate::ca::ensure(dir)?;
    let authority = jiyu_pki::Authority::load(dir)?;
    let resolver = jiyu_pki::Resolver::new(authority, state::TLD, move |host| {
        routes.load().get(host).is_some()
    });
    Ok(jiyu_proxy::tls_config(Arc::new(resolver)))
}

/// Checks whether the OS trusts the root and reports it to the degradation
/// table. The daemon never registers it: that needs an authorization, which
/// may only follow a user's command (ADR 0005).
///
/// The check repeats, so trust lost to an OS update is noticed while the
/// daemon runs (docs/design/README.md).
async fn check_trust(root: PathBuf, core: mpsc::Sender<state::Msg>) {
    let mut tick = tokio::time::interval(TRUST_CHECK_INTERVAL);
    loop {
        tick.tick().await;
        let root = root.clone();
        let check = match tokio::task::spawn_blocking(move || jiyu_platform::trust::is_trusted(&root)).await {
            Ok(Ok(true)) => Check::Ok,
            Ok(Ok(false)) => failing("browsers do not trust jiyu's root CA and will warn"),
            Ok(Err(err)) => failing(&format!("checking trust failed: {err}")),
            Err(err) => failing(&format!("checking trust failed: {err}")),
        };
        if core
            .send(state::Msg::Health {
                item: Item::Trust,
                check,
            })
            .await
            .is_err()
        {
            return;
        }
    }
}

/// Checks whether the user lets jiyu notify, repeating so that a change in
/// System Settings is noticed.
async fn check_notifications(core: mpsc::Sender<state::Msg>) {
    let mut tick = tokio::time::interval(notifier::PERMISSION_CHECK_INTERVAL);
    loop {
        tick.tick().await;
        let check = match tokio::task::spawn_blocking(jiyu_platform::notify::permission).await {
            Ok(permission) => notifier::check(permission),
            Err(err) => failing(&format!("checking the notification permission failed: {err}")),
        };
        if core
            .send(state::Msg::Health {
                item: Item::Notifications,
                check,
            })
            .await
            .is_err()
        {
            return;
        }
    }
}

async fn report(core: &mpsc::Sender<state::Msg>, item: Item, check: Check) {
    let _ = core.send(state::Msg::Health { item, check }).await;
}

fn failing(cause: &str) -> Check {
    Check::Failing {
        cause: cause.to_owned(),
    }
}

async fn save_history_on_change(mut history: watch::Receiver<BTreeMap<Item, History>>) {
    while history.changed().await.is_ok() {
        let latest = history.borrow_and_update().clone();
        match tokio::task::spawn_blocking(move || crate::choices::save_history(&latest)).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => tracing::error!(%err, "saving the health history failed"),
            Err(err) => tracing::error!(%err, "saving the health history panicked"),
        }
    }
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

/// Keeps the list of repositories with a URL, which the shell hook reads to
/// decide where the replacing CA variables apply (ADR 0009).
async fn write_repos_on_change(files: crate::ssr::Files, mut records: watch::Receiver<Vec<Record>>) {
    loop {
        let latest = records.borrow_and_update().clone();
        let files = files.clone();
        match tokio::task::spawn_blocking(move || files.write_repos(&latest)).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => tracing::error!(err = format!("{err:#}"), "writing the repository list failed"),
            Err(err) => tracing::error!(%err, "writing the repository list panicked"),
        }
        if records.changed().await.is_err() {
            return;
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

/// Notifies each newly assigned URL, and opens it in the browser, without
/// taking the focus, if the dev server shows a page (ADR 0018). The page is
/// checked after the URL is assigned, so a slow first page never delays the
/// URL, and the notification does not wait for it.
async fn announce(
    mut announcements: mpsc::UnboundedReceiver<state::Announcement>,
    notify: mpsc::UnboundedSender<String>,
    config: Arc<crate::config::Live>,
) {
    while let Some(announcement) = announcements.recv().await {
        let _ = notify.send(announcement.url.clone());
        if !config.get().open_in_browser {
            continue;
        }
        tokio::spawn(async move {
            let upstream = announcement.upstream;
            let page = jiyu_detect::page::serves_html(
                upstream.addr,
                upstream.scheme,
                &announcement.host,
                jiyu_detect::page::PAGE_TIMEOUT,
            )
            .await;
            if !page {
                tracing::info!(url = %announcement.url, "not opening: it shows no page");
                return;
            }
            let url = announcement.url.clone();
            match tokio::task::spawn_blocking(move || jiyu_platform::desktop::open_in_background(&url)).await
            {
                Ok(Ok(())) => tracing::info!(url = %announcement.url, "opened in the browser"),
                Ok(Err(err)) => {
                    tracing::warn!(url = %announcement.url, %err, "opening in the browser failed");
                }
                Err(err) => tracing::warn!(%err, "opening in the browser panicked"),
            }
        });
    }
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
