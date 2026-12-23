#![allow(clippy::print_stdout, reason = "the readings are the point")]

use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use http_body_util::{BodyExt, Empty, Full};
use hyper::body::{Bytes, Incoming};
use hyper::header::{CONNECTION, HOST, UPGRADE};
use hyper::{Request, Response, StatusCode, Version};
use hyper_util::rt::{TokioExecutor, TokioIo};
use jiyu::daemon::state::{self, Handles};
use jiyu::daemon::{Api, ControlServer, Own, detector, listeners};
use jiyu_api::Servers;
use jiyu_core::health::Health;
use jiyu_core::registry::Registry;
use jiyu_core::table::Table;
use jiyu_core::tld::Tld;
use rustls::pki_types::{CertificateDer, ServerName};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::watch;

const SERVE_ENV: &str = "JIYU_TEST_SOAK_SERVE";
const SERVE_PORT: &str = "JIYU_TEST_SOAK_PORT";

const SERVERS: usize = 3;
const ROUNDS: usize = 30;
const WARM_UP: usize = 6;
const WATCHERS: usize = 3;
const SETTLE: Duration = Duration::from_secs(1);
const ROUND_DEADLINE: Duration = Duration::from_secs(60);

const MEMORY_ROOM: u64 = 16 * 1024 * 1024;
const DESCRIPTOR_ROOM: usize = 16;
const THREAD_ROOM: usize = 8;
const TASK_ROOM: usize = 16;

#[test]
fn helper_dev_server() {
    if std::env::var_os(SERVE_ENV).is_none() {
        return;
    }
    let port: u16 = std::env::var(SERVE_PORT).unwrap().parse().unwrap();
    let started_by = std::os::unix::process::parent_id();
    std::thread::spawn(move || {
        while std::os::unix::process::parent_id() == started_by {
            std::thread::sleep(Duration::from_millis(500));
        }
        #[allow(
            clippy::exit,
            reason = "the accept loop on the main thread never returns, so this is how the helper ends"
        )]
        std::process::exit(0);
    });
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(serve_dev(port));
}

async fn serve_dev(port: u16) {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await.unwrap();
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        tokio::spawn(async move {
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), hyper::service::service_fn(dev_route))
                .with_upgrades()
                .await;
        });
    }
}

type DevBody = http_body_util::combinators::BoxBody<Bytes, Infallible>;

async fn dev_route(mut req: Request<Incoming>) -> Result<Response<DevBody>, Infallible> {
    if req.uri().path() != "/ws" {
        return Ok(Response::new(Full::new(Bytes::from_static(b"ok")).boxed()));
    }
    let on_upgrade = hyper::upgrade::on(&mut req);
    tokio::spawn(async move {
        let Ok(upgraded) = on_upgrade.await else {
            return;
        };
        let mut io = TokioIo::new(upgraded);
        let mut buf = [0u8; 64];
        while let Ok(n) = io.read(&mut buf).await {
            if n == 0 || io.write_all(&buf[..n]).await.is_err() {
                break;
            }
        }
    });
    let mut res = Response::new(Empty::new().boxed());
    *res.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
    res.headers_mut().insert(CONNECTION, "upgrade".parse().unwrap());
    res.headers_mut().insert(UPGRADE, "websocket".parse().unwrap());
    Ok(res)
}

struct Helper(Child);

impl Helper {
    fn start(dir: &Path, port: u16) -> Self {
        Self(
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "helper_dev_server", "--nocapture"])
                .env_remove(jiyu_platform::listen::RUN_MARKER)
                .env(SERVE_ENV, "1")
                .env(SERVE_PORT, port.to_string())
                .current_dir(dir)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        )
    }

    fn id(&self) -> u32 {
        self.0.id()
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn registering_the_helper(tmp: &Path) -> jiyu::config::Watched {
    let dir = tmp.join("config");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("config.toml"),
        format!(
            "dev_commands = [\"{} --exact helper_dev_server\"]\n",
            std::env::current_exe().unwrap().display()
        ),
    )
    .unwrap();
    jiyu::config::read_once(&dir)
}

fn no_ties() -> watch::Receiver<Arc<jiyu::registered::Ports>> {
    let (tx, rx) = watch::channel(Arc::new(jiyu::registered::Ports::default()));
    Box::leak(Box::new(tx));
    rx
}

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
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

async fn wait_for(view: &mut watch::Receiver<Arc<Servers>>, what: impl Fn(&Servers) -> bool) -> Servers {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let current = Servers::clone(&view.borrow_and_update());
        if what(&current) {
            return current;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "timed out; last view: {current:#?}");
        let _ = tokio::time::timeout(left, view.changed()).await;
    }
}

struct Daemon {
    handles: Handles,
    http: SocketAddr,
    https: SocketAddr,
    root: CertificateDer<'static>,
    socket: PathBuf,
}

async fn start_daemon(tmp: &Path) -> Daemon {
    let handles = state::spawn(Registry::new(Table::new()), Health::default());
    tokio::spawn(detector::run(
        handles.tx.clone(),
        registering_the_helper(tmp),
        no_ties(),
        jiyu::runmark::Marks::in_dir(tmp.join("no-run-marks")),
        jiyu::daemon::reserve::Reservations::default().subscribe(),
    ));

    let proxy = Arc::new(jiyu_proxy::Proxy::new(handles.routes.clone()));
    let http = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let https = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ca_dir = tmp.join("ca");
    let (tls, _resolver) = listeners::tls_config(&ca_dir, handles.routes.clone(), Tld::LOCALHOST).unwrap();
    let root = jiyu_pki::Authority::load(&ca_dir).unwrap().root().clone();
    let daemon = Daemon {
        http: http.local_addr().unwrap(),
        https: https.local_addr().unwrap(),
        root,
        socket: tmp.join("run").join("jiyu.sock"),
        handles,
    };
    tokio::spawn(jiyu_proxy::serve(http, proxy.clone()));
    tokio::spawn(jiyu_proxy::serve_tls(https, proxy.clone(), tls));

    let server = ControlServer::bind(&daemon.socket).await.unwrap();
    let api = Api {
        servers: daemon.handles.view.clone(),
        events: daemon.handles.events.clone(),
        ports: daemon.handles.tied_ports.clone(),
        approvals: daemon.handles.approvals.clone(),
        configs: jiyu::daemon::projects::unread(),
        core: Some(daemon.handles.tx.clone()),
        rejections: Some(proxy.rejections()),
        refusals: Some(proxy.refusals()),
        own: Own::default(),
    };
    tokio::spawn(server.serve(api, std::future::pending()));
    daemon
}

async fn browse(daemon: &Daemon, host: &str) {
    for _ in 0..3 {
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(
            TcpStream::connect(daemon.http).await.unwrap(),
        ))
        .await
        .unwrap();
        tokio::spawn(conn);
        for _ in 0..2 {
            let req = Request::get("/")
                .header(HOST, host)
                .body(Empty::<Bytes>::new())
                .unwrap();
            let res = sender.send_request(req).await.unwrap();
            assert_eq!(res.status(), StatusCode::OK, "plain HTTP to {host}");
            res.into_body().collect().await.unwrap();
        }
    }

    let mut abandoned = TcpStream::connect(daemon.http).await.unwrap();
    abandoned
        .write_all(format!("GET / HTTP/1.1\r\nHost: {host}\r\n").as_bytes())
        .await
        .unwrap();
    drop(abandoned);

    for _ in 0..2 {
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(
            TcpStream::connect(daemon.http).await.unwrap(),
        ))
        .await
        .unwrap();
        tokio::spawn(conn.with_upgrades());
        let req = Request::get("/ws")
            .header(HOST, host)
            .header(CONNECTION, "Upgrade")
            .header(UPGRADE, "websocket")
            .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
            .header("sec-websocket-version", "13")
            .body(Empty::<Bytes>::new())
            .unwrap();
        let res = sender.send_request(req).await.unwrap();
        assert_eq!(
            res.status(),
            StatusCode::SWITCHING_PROTOCOLS,
            "WebSocket to {host}"
        );
        let mut io = TokioIo::new(hyper::upgrade::on(res).await.unwrap());
        io.write_all(b"ping").await.unwrap();
        let mut echoed = [0u8; 4];
        io.read_exact(&mut echoed).await.unwrap();
        assert_eq!(&echoed, b"ping");
    }

    let mut roots = rustls::RootCertStore::empty();
    roots.add(daemon.root.clone()).unwrap();
    let mut config =
        rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
    config.alpn_protocols = vec![b"h2".to_vec()];
    let tls = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(
            ServerName::try_from(host.to_owned()).unwrap(),
            TcpStream::connect(daemon.https).await.unwrap(),
        )
        .await
        .unwrap();
    let (sender, conn) = hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(tls))
        .await
        .unwrap();
    tokio::spawn(conn);
    let requests = (0..4).map(|_| {
        let mut sender = sender.clone();
        let req = Request::get(format!("https://{host}/"))
            .version(Version::HTTP_2)
            .body(Empty::<Bytes>::new())
            .unwrap();
        tokio::spawn(async move {
            let res = sender.send_request(req).await.unwrap();
            let status = res.status();
            res.into_body().collect().await.unwrap();
            status
        })
    });
    for request in requests.collect::<Vec<_>>() {
        assert_eq!(request.await.unwrap(), StatusCode::OK, "HTTP/2 to {host}");
    }
}

#[derive(Clone, Copy, Debug)]
struct Reading {
    memory: u64,
    descriptors: usize,
    threads: usize,
    tasks: usize,
}

impl Reading {
    fn now() -> Self {
        Self {
            memory: jiyu_platform::usage::of_this_process().resident_memory,
            descriptors: jiyu_platform::usage::open_descriptors().expect("the open descriptors"),
            threads: jiyu_platform::usage::threads().expect("the threads"),
            tasks: tokio::runtime::Handle::current().metrics().num_alive_tasks(),
        }
    }
}

#[allow(clippy::cast_precision_loss, reason = "a slope to print, not to count with")]
fn slope(values: &[f64]) -> f64 {
    let n = values.len() as f64;
    let mean_x = (n - 1.0) / 2.0;
    let mean_y = values.iter().sum::<f64>() / n;
    let (mut covariance, mut variance) = (0.0, 0.0);
    for (x, y) in values.iter().enumerate() {
        let dx = x as f64 - mean_x;
        covariance += dx * (y - mean_y);
        variance += dx * dx;
    }
    covariance / variance
}

#[allow(clippy::cast_precision_loss, reason = "a slope to print, not to count with")]
fn report(name: &str, unit: &str, warm: f64, values: &[f64]) {
    let last = values.last().copied().unwrap_or(warm);
    let most = values.iter().copied().fold(f64::MIN, f64::max);
    println!(
        "{name}: {warm:.1} {unit} after the warm-up, {last:.1} at the end, {most:.1} at most; \
         slope {:+.3} {unit} a round",
        slope(values)
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement; `cargo xtask measure` runs it"]
async fn the_daemon_holds_steady_over_rounds_of_use() {
    let tmp = tempfile::Builder::new().prefix("j").tempdir().unwrap();
    let base = std::fs::canonicalize(tmp.path()).unwrap();
    let repos: Vec<PathBuf> = (0..SERVERS)
        .map(|i| {
            let root = base.join(format!("soak{i}-{}", std::process::id()));
            std::fs::create_dir(&root).unwrap();
            git(&root, &["init", "-q"]);
            git(&root, &["commit", "-q", "--allow-empty", "-m", "init"]);
            root
        })
        .collect();
    let ports: Vec<u16> = (0..SERVERS).map(|_| free_port()).collect();
    let daemon = start_daemon(&base).await;
    let mut view = daemon.handles.view.clone();

    let mut readings = Vec::with_capacity(ROUNDS);
    let started = Instant::now();
    for round in 0..ROUNDS {
        tokio::time::timeout(ROUND_DEADLINE, a_round(&daemon, &mut view, &repos, &ports))
            .await
            .unwrap_or_else(|_| panic!("round {round} finished within {ROUND_DEADLINE:?}"));
        tokio::time::sleep(SETTLE).await;
        let reading = Reading::now();
        println!(
            "round {round:>2}: {:.1} MiB resident, {} descriptors, {} threads, {} tasks",
            mib(reading.memory),
            reading.descriptors,
            reading.threads,
            reading.tasks,
        );
        readings.push(reading);
    }
    println!(
        "{ROUNDS} rounds of {SERVERS} dev servers in {:.1?}",
        started.elapsed()
    );

    let (warm, after) = readings.split_at(WARM_UP);
    let warm_memory = warm.iter().map(|r| r.memory).max().unwrap();
    let warm_descriptors = warm.iter().map(|r| r.descriptors).max().unwrap();
    let warm_threads = warm.iter().map(|r| r.threads).max().unwrap();
    let warm_tasks = warm.iter().map(|r| r.tasks).max().unwrap();
    #[allow(clippy::cast_precision_loss, reason = "readings to print")]
    {
        report(
            "resident memory",
            "MiB",
            mib(warm_memory),
            &after.iter().map(|r| mib(r.memory)).collect::<Vec<_>>(),
        );
        report(
            "open descriptors",
            "descriptors",
            warm_descriptors as f64,
            &after.iter().map(|r| r.descriptors as f64).collect::<Vec<_>>(),
        );
        report(
            "threads",
            "threads",
            warm_threads as f64,
            &after.iter().map(|r| r.threads as f64).collect::<Vec<_>>(),
        );
        report(
            "tasks",
            "tasks",
            warm_tasks as f64,
            &after.iter().map(|r| r.tasks as f64).collect::<Vec<_>>(),
        );
    }
    for (round, reading) in after.iter().enumerate().map(|(i, r)| (i + WARM_UP, r)) {
        assert!(
            reading.memory <= warm_memory + MEMORY_ROOM,
            "round {round}: {:.1} MiB resident, past {:.1} MiB after the warm-up",
            mib(reading.memory),
            mib(warm_memory)
        );
        assert!(
            reading.descriptors <= warm_descriptors + DESCRIPTOR_ROOM,
            "round {round}: {} descriptors open, past {warm_descriptors} after the warm-up",
            reading.descriptors
        );
        assert!(
            reading.threads <= warm_threads + THREAD_ROOM,
            "round {round}: {} threads, past {warm_threads} after the warm-up",
            reading.threads
        );
        assert!(
            reading.tasks <= warm_tasks + TASK_ROOM,
            "round {round}: {} tasks alive, past {warm_tasks} after the warm-up",
            reading.tasks
        );
    }
}

#[allow(clippy::cast_precision_loss, reason = "megabytes to print")]
fn mib(bytes: u64) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

async fn a_round(
    daemon: &Daemon,
    view: &mut watch::Receiver<Arc<Servers>>,
    repos: &[PathBuf],
    ports: &[u16],
) {
    let watchers: Vec<_> = (0..WATCHERS)
        .map(|_| {
            let socket = daemon.socket.clone();
            tokio::spawn(async move { jiyu::client::events(&socket, |_| true).await })
        })
        .collect();

    let helpers: Vec<Helper> = repos
        .iter()
        .zip(ports)
        .map(|(dir, &port)| Helper::start(dir, port))
        .collect();
    let pids: Vec<u32> = helpers.iter().map(Helper::id).collect();
    let servers = wait_for(view, |s| {
        pids.iter().all(|pid| s.running.iter().any(|r| r.pid == *pid))
    })
    .await;
    let hosts: Vec<String> = servers
        .running
        .iter()
        .filter(|r| pids.contains(&r.pid))
        .map(|r| r.url.trim_start_matches("https://").to_owned())
        .collect();
    for host in &hosts {
        browse(daemon, host).await;
    }
    jiyu::client::servers(&daemon.socket).await.unwrap();
    jiyu::client::status(&daemon.socket).await.unwrap();

    drop(helpers);
    wait_for(view, |s| s.running.iter().all(|r| !pids.contains(&r.pid))).await;
    for watcher in watchers {
        watcher.abort();
    }
}
