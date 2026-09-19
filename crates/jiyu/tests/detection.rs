//! End to end: a real process listening in a Git worktree gets a URL, and
//! loses its running state when it exits.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use jiyu::daemon::{detector, state};
use jiyu_api::Servers;
use jiyu_core::health::Health;
use jiyu_core::registry::Registry;
use jiyu_core::table::{DEFAULT_LIMIT, Table};
use tokio::sync::watch;

const SERVE_ENV: &str = "JIYU_TEST_SERVE_HTTP";

/// Not a test on its own: when the variable is set, this runs as a child
/// process that answers HTTP until it is killed. The detector ignores its
/// own process, so the server has to be a separate one.
#[test]
fn helper_http_server() {
    if std::env::var_os(SERVE_ENV).is_none() {
        return;
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    for stream in listener.incoming() {
        let mut stream = stream.unwrap();
        let mut buf = [0u8; 1024];
        let _ = stream.read(&mut buf);
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
    }
}

fn spawn_server(cwd: &Path) -> Child {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "helper_http_server", "--nocapture"])
        .env(SERVE_ENV, "1")
        .current_dir(cwd)
        .stdout(Stdio::null())
        .spawn()
        .unwrap()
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
        .status()
        .unwrap();
    assert!(status.success());
}

/// Sends a plain HTTP/1.1 request with `host` to the proxy and returns the raw answer.
async fn get_through_proxy(proxy: std::net::SocketAddr, host: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(proxy).await.unwrap();
    let request = format!("GET / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = String::new();
    stream.read_to_string(&mut answer).await.unwrap();
    answer
}

async fn wait_for(view: &mut watch::Receiver<Arc<Servers>>, what: impl Fn(&Servers) -> bool) -> Servers {
    let deadline = Instant::now() + Duration::from_secs(10);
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

#[tokio::test(flavor = "multi_thread")]
async fn a_server_in_a_worktree_gets_its_url_and_stops() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("shop");
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "init"]);

    let handles = state::spawn(Registry::new(Table::new(DEFAULT_LIMIT)), Health::default());
    let mut view = handles.view.clone();
    // A config directory with no file: the defaults.
    let config = Arc::new(jiyu::config::Live::new(tmp.path().join("config")));
    tokio::spawn(detector::run(handles.tx.clone(), config));

    let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let proxy = jiyu_proxy::Proxy::new(handles.routes.clone());
    tokio::spawn(jiyu_proxy::serve(proxy_listener, Arc::new(proxy)));

    let mut server = spawn_server(&root);
    let pid = server.id();
    let started = Instant::now();
    let servers = wait_for(&mut view, |s| s.running.iter().any(|r| r.pid == pid)).await;
    let running = servers.running.iter().find(|r| r.pid == pid).unwrap();
    assert_eq!(running.url, "https://main.shop.localhost");
    assert_eq!(running.place.branch.as_deref(), Some("main"));
    // The requirement is 3 s from readiness; the child also needs time to start.
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "took {:?}",
        started.elapsed()
    );

    let answer = get_through_proxy(proxy_addr, "main.shop.localhost").await;
    assert!(answer.starts_with("HTTP/1.1 200 OK"), "{answer}");
    assert!(answer.ends_with("ok"), "{answer}");

    server.kill().unwrap();
    server.wait().unwrap();
    let servers = wait_for(&mut view, |s| s.running.iter().all(|r| r.pid != pid)).await;
    assert!(
        servers
            .stopped
            .iter()
            .any(|n| n.url == "https://main.shop.localhost")
    );
}
