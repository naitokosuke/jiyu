//! End to end: a real process listening in a Git worktree gets a URL, and
//! loses its running state when it exits.
#![allow(clippy::print_stdout, reason = "the measurement's timings are the point")]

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
const SERVE_PORT: &str = "JIYU_TEST_SERVE_PORT";
const SERVE_DELAY: &str = "JIYU_TEST_SERVE_DELAY";
const SERVE_PORTS: &str = "JIYU_TEST_SERVE_PORTS";
const SERVE_STAGGER: &str = "JIYU_TEST_SERVE_STAGGER";
const SERVE_DEAF: &str = "JIYU_TEST_SERVE_DEAF";
const SERVE_BELOW: &str = "JIYU_TEST_SERVE_BELOW";
#[cfg(target_os = "macos")]
const SERVE_TITLE: &str = "JIYU_TEST_SERVE_TITLE";

#[test]
fn helper_http_server() {
    if std::env::var_os(SERVE_ENV).is_none() {
        return;
    }
    let port: u16 = std::env::var(SERVE_PORT)
        .ok()
        .and_then(|port| port.parse().ok())
        .unwrap_or(0);
    let deaf: u64 = std::env::var(SERVE_DEAF)
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let ports = std::env::var(SERVE_PORTS).unwrap_or_default();
    let stagger = Duration::from_millis(
        std::env::var(SERVE_STAGGER)
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0),
    );
    if let Some(wait) = std::env::var(SERVE_DELAY).ok().and_then(|s| s.parse().ok()) {
        std::thread::sleep(Duration::from_secs(wait));
    }
    if let Some(below) = std::env::var_os(SERVE_BELOW) {
        let mut serving = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "helper_http_server", "--nocapture"])
            .env_remove(SERVE_BELOW)
            .current_dir(below)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let _ = serving.wait();
        return;
    }
    #[cfg(target_os = "macos")]
    if let Ok(title) = std::env::var(SERVE_TITLE) {
        rename_this_process(&title);
    }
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

    if !ports.is_empty() {
        let serving: Vec<_> = ports
            .split(',')
            .map(|port| {
                let port: u16 = port.parse().unwrap();
                let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
                let thread = std::thread::spawn(move || answer_http(&listener, Instant::now()));
                std::thread::sleep(stagger);
                thread
            })
            .collect();
        for thread in serving {
            let _ = thread.join();
        }
        return;
    }

    let listener = TcpListener::bind(("127.0.0.1", port)).unwrap();
    answer_http(&listener, Instant::now() + Duration::from_secs(deaf));
}

fn answer_http(listener: &TcpListener, serves_from: Instant) {
    for stream in listener.incoming() {
        let mut stream = stream.unwrap();
        if Instant::now() < serves_from {
            drop(stream);
            continue;
        }
        let mut buf = [0u8; 1024];
        let _ = stream.read(&mut buf);
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
    }
}

#[cfg(target_os = "macos")]
fn rename_this_process(title: &str) {
    use std::ffi::{c_char, c_int};

    unsafe extern "C" {
        fn _NSGetArgc() -> *mut c_int;
        fn _NSGetArgv() -> *mut *mut *mut c_char;
        fn _NSGetEnviron() -> *mut *mut *mut c_char;
    }

    unsafe fn end_of(start: *mut c_char) -> *mut c_char {
        let mut at = start;
        // SAFETY: the string ends in a NUL, which stops this.
        unsafe {
            while *at != 0 {
                at = at.add(1);
            }
            at.add(1)
        }
    }

    // SAFETY: the pointers are libSystem's own, and the strings they point
    // at are the ones the kernel laid out for this process at `exec`.
    unsafe {
        let argc = usize::try_from(*_NSGetArgc()).unwrap_or(0);
        let argv = *_NSGetArgv();
        let environ = *_NSGetEnviron();
        let start = *argv;
        assert!(!start.is_null() && argc > 0, "a process has a command line");
        let mut end = start;
        for i in 0..argc {
            let word = *argv.add(i);
            if !word.is_null() {
                end = end.max(end_of(word));
            }
        }
        let mut i = 0;
        while !(*environ.add(i)).is_null() {
            end = end.max(end_of(*environ.add(i)));
            i += 1;
        }
        let size = usize::try_from(end.offset_from(start)).unwrap_or(0);
        assert!(size > title.len(), "the title has to fit in the region");
        std::ptr::write_bytes(start, 0, size);
        std::ptr::copy_nonoverlapping(title.as_ptr().cast::<c_char>(), start, title.len());
    }
}

struct Helper(Child);

impl Helper {
    fn id(&self) -> u32 {
        self.0.id()
    }

    fn stop(&mut self) {
        self.0.kill().unwrap();
        self.0.wait().unwrap();
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_server(cwd: &Path) -> Helper {
    helper(&mut Command::new(std::env::current_exe().unwrap()), cwd)
}

/// Never with the mark `jiyu run` leaves, even when the tests themselves run
/// under it: the user's own daemon reads that mark too, and would give every
/// helper a URL (#233). A test's detector finds the helpers because
/// [`registering_the_helper`] names them, which the user's daemon does not.
fn helper(command: &mut Command, cwd: &Path) -> Helper {
    Helper(
        command
            .args(["--exact", "helper_http_server", "--nocapture"])
            .env_remove(jiyu_platform::listen::RUN_MARKER)
            .env(SERVE_ENV, "1")
            .current_dir(cwd)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    )
}

fn spawn_server_serving_below(cwd: &Path, below: &Path, port: u16) -> Helper {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .env(SERVE_BELOW, below)
        .env(SERVE_PORT, port.to_string())
        .arg(STARTS_THE_SERVER);
    helper(&mut command, cwd)
}

const STARTS_THE_SERVER: &str = "--test-threads=1";

fn registering_the_helper(tmp: &Path) -> Arc<jiyu::config::Live> {
    let dir = tmp.join("config");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("config.toml"),
        format!(
            "dev_commands = [\"{} --exact helper_http_server\"]\n",
            std::env::current_exe().unwrap().display()
        ),
    )
    .unwrap();
    Arc::new(jiyu::config::Live::new(dir))
}

fn no_marks() -> jiyu::runmark::Marks {
    jiyu::runmark::Marks::in_dir(std::path::PathBuf::from("/nonexistent/jiyu-run-marks"))
}

fn held() -> detector::Reserved {
    jiyu::daemon::reserve::Reservations::default().subscribe()
}

fn no_ties() -> tokio::sync::watch::Receiver<Arc<jiyu::registered::Ports>> {
    let (tx, rx) = tokio::sync::watch::channel(Arc::new(jiyu::registered::Ports::default()));
    Box::leak(Box::new(tx));
    rx
}

fn repo_name(stem: &str) -> String {
    format!("{stem}-{}", std::process::id())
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
    let name = repo_name("shop");
    let root = tmp.path().join(&name);
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "init"]);

    let handles = state::spawn(Registry::new(Table::new()), Health::default());
    let mut view = handles.view.clone();
    let config = registering_the_helper(tmp.path());
    tokio::spawn(detector::run(
        handles.tx.clone(),
        config,
        no_ties(),
        no_marks(),
        held(),
    ));

    let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let proxy = jiyu_proxy::Proxy::new(handles.routes.clone());
    tokio::spawn(jiyu_proxy::serve(proxy_listener, Arc::new(proxy)));

    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut server = helper(
        Command::new(std::env::current_exe().unwrap()).env(SERVE_PORT, port.to_string()),
        &root,
    );
    let pid = server.id();
    let started = Instant::now();
    let servers = wait_for(&mut view, |s| s.running.iter().any(|r| r.pid == pid)).await;
    let running = servers.running.iter().find(|r| r.pid == pid).unwrap();
    assert_eq!(running.url, format!("https://main.{name}.localhost"));
    assert_eq!(running.place.branch.as_deref(), Some("main"));
    assert_eq!(running.port, port, "the URL names another server's port");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "took {:?}",
        started.elapsed()
    );

    let answer = get_through_proxy(proxy_addr, &format!("main.{name}.localhost")).await;
    assert!(
        answer.starts_with("HTTP/1.1 200 OK"),
        "the proxy did not reach the server on port {port}; anything but the server's own answer \
         here is jiyu's own page, so read the status before the body: {answer}"
    );
    assert!(answer.ends_with("ok"), "{answer}");

    server.stop();
    let servers = wait_for(&mut view, |s| s.running.iter().all(|r| r.pid != pid)).await;
    assert!(
        servers
            .stopped
            .iter()
            .any(|n| n.url == format!("https://main.{name}.localhost"))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dev_server_in_a_worktree_that_moved_keeps_its_url() {
    let tmp = tempfile::tempdir().unwrap();
    let name = repo_name("moved-shop");
    let from = tmp.path().join("src").join(&name);
    let to = tmp.path().join("work").join(&name);
    std::fs::create_dir_all(&from).unwrap();
    std::fs::create_dir_all(to.parent().unwrap()).unwrap();
    git(&from, &["init", "-q"]);
    git(&from, &["commit", "-q", "--allow-empty", "-m", "init"]);

    let handles = state::spawn(
        Registry::asking(Table::new(), jiyu_detect::git::presence),
        Health::default(),
    );
    let mut view = handles.view.clone();
    let config = registering_the_helper(tmp.path());
    tokio::spawn(detector::run(
        handles.tx.clone(),
        config,
        no_ties(),
        no_marks(),
        held(),
    ));

    let mut server = spawn_server(&from);
    let pid = server.id();
    let servers = wait_for(&mut view, |s| s.running.iter().any(|r| r.pid == pid)).await;
    let url = servers.running.iter().find(|r| r.pid == pid).unwrap().url.clone();
    assert_eq!(url, format!("https://main.{name}.localhost"));
    server.stop();
    wait_for(&mut view, |s| s.running.iter().all(|r| r.pid != pid)).await;

    std::fs::rename(&from, &to).unwrap();

    let mut again = spawn_server(&to);
    let moved_pid = again.id();
    let servers = wait_for(&mut view, |s| s.running.iter().any(|r| r.pid == moved_pid)).await;
    let moved = servers.running.iter().find(|r| r.pid == moved_pid).unwrap();
    assert_eq!(
        moved.url, url,
        "the URL moved with the worktree; a suffix here is one that never comes off"
    );
    assert!(
        servers
            .stopped
            .iter()
            .all(|stopped| !stopped.url.ends_with(&format!(".{name}.localhost"))),
        "the row was taken over, not left behind beside a numbered one: {:#?}",
        servers.stopped
    );
    again.stop();
}

fn started_in_a_worktree(
    config_dir: &Path,
    root: &Path,
    ties: tokio::sync::watch::Receiver<Arc<jiyu::registered::Ports>>,
) -> (watch::Receiver<Arc<Servers>>, Helper) {
    git(root, &["init", "-q"]);
    git(root, &["commit", "-q", "--allow-empty", "-m", "init"]);
    let handles = state::spawn(Registry::new(Table::new()), Health::default());
    let view = handles.view.clone();
    let config = Arc::new(jiyu::config::Live::new(config_dir.to_owned()));
    tokio::spawn(detector::run(handles.tx, config, ties, no_marks(), held()));
    let server = spawn_server(root);
    (view, server)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_binds_long_after_it_starts_is_still_found_at_once() {
    binds_late_and_is_found_at_once(Order::DaemonFirst).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_already_starting_when_the_daemon_does_is_found_at_once_too() {
    binds_late_and_is_found_at_once(Order::ServerFirst).await;
}

enum Order {
    DaemonFirst,
    ServerFirst,
}

async fn binds_late_and_is_found_at_once(order: Order) {
    let tmp = tempfile::tempdir().unwrap();
    let name = repo_name("late");
    let root = tmp.path().join(&name);
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "init"]);

    let handles = state::spawn(Registry::new(Table::new()), Health::default());
    let mut view = handles.view.clone();
    let config = registering_the_helper(tmp.path());
    let detector = || {
        tokio::spawn(detector::run(
            handles.tx.clone(),
            config.clone(),
            no_ties(),
            no_marks(),
            held(),
        ))
    };
    if matches!(order, Order::DaemonFirst) {
        detector();
    }

    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let server = helper(
        Command::new(std::env::current_exe().unwrap())
            .env(SERVE_PORT, port.to_string())
            .env(SERVE_DELAY, "6"),
        &root,
    );
    let pid = server.id();
    if matches!(order, Order::ServerFirst) {
        tokio::time::sleep(Duration::from_secs(1)).await;
        detector();
    }

    let gave_up = Instant::now() + Duration::from_secs(20);
    let listening = loop {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            break Instant::now();
        }
        assert!(Instant::now() < gave_up, "the helper never started listening");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };

    let servers = wait_for(&mut view, |s| s.running.iter().any(|r| r.pid == pid)).await;
    assert!(servers.running.iter().any(|r| r.pid == pid));
    // Not the requirement: one sample cannot be 95 in a hundred of
    // anything, and this test runs beside the whole of the rest of the
    // suite, where scans stretch to 2 s (ADR 0007). The requirement's 3 s
    // is measured in `urls_arrive_within_the_requirement_at_size`, which
    // takes its samples at the sizes 規模 names and refuses to judge them
    // on a machine that could not keep the scan cadence.
    //
    // What this bound catches is the shape of the bug it was written for:
    // without watching young processes, the answer waited on the listing
    // that happens every ten scans, and took about 7 s. Five seconds is
    // between the two, which is all it has to be.
    assert!(
        listening.elapsed() < Duration::from_secs(5),
        "the URL took {:?} after the server was listening",
        listening.elapsed()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_drops_connections_while_it_starts_still_gets_its_url() {
    let tmp = tempfile::tempdir().unwrap();
    let name = repo_name("deaf");
    let root = tmp.path().join(&name);
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "init"]);

    let handles = state::spawn(Registry::new(Table::new()), Health::default());
    let mut view = handles.view.clone();
    let config = registering_the_helper(tmp.path());
    tokio::spawn(detector::run(
        handles.tx.clone(),
        config,
        no_ties(),
        no_marks(),
        held(),
    ));

    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let server = helper(
        Command::new(std::env::current_exe().unwrap())
            .env(SERVE_PORT, port.to_string())
            .env(SERVE_DEAF, "5"),
        &root,
    );
    let pid = server.id();

    let servers = wait_for(&mut view, |s| s.running.iter().any(|r| r.pid == pid)).await;
    let running = servers.running.iter().find(|r| r.pid == pid).unwrap();
    assert_eq!(running.port, port, "the URL names another server's port");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_project_declares_the_label_of_each_of_its_servers() {
    let tmp = tempfile::tempdir().unwrap();
    let name = repo_name("declared");
    let root = tmp.path().join(&name);
    std::fs::create_dir(&root).unwrap();
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    std::fs::write(
        root.join("jiyu.toml"),
        format!("[services]\napi = {port}\nweb = 5173\n"),
    )
    .unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "init"]);

    let handles = state::spawn(Registry::new(Table::new()), Health::default());
    let mut view = handles.view.clone();
    let config = registering_the_helper(tmp.path());
    tokio::spawn(detector::run(handles.tx, config, no_ties(), no_marks(), held()));

    let _server = helper(
        Command::new(std::env::current_exe().unwrap()).env(SERVE_PORT, port.to_string()),
        &root,
    );

    let servers = wait_for(&mut view, |s| s.running.iter().any(|r| r.port == port)).await;
    let running = servers.running.iter().find(|r| r.port == port).unwrap();
    assert_eq!(running.url, format!("https://api.main.{name}.localhost"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_port_tied_to_a_directory_gets_a_url_whatever_started_it() {
    let tmp = tempfile::tempdir().unwrap();
    let name = repo_name("tied");
    let root = tmp.path().join(&name);
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "init"]);

    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut tied = jiyu::registered::Ports::default();
    tied.add(port, std::fs::canonicalize(&root).unwrap());
    let handles = state::spawn_with(
        Registry::new(Table::new()),
        Health::default(),
        tied,
        jiyu_core::approval::Approvals::default(),
        jiyu::tld::Tld::LOCALHOST,
    );
    let mut view = handles.view.clone();
    let config = Arc::new(jiyu::config::Live::new(tmp.path().join("config")));
    tokio::spawn(detector::run(
        handles.tx,
        config,
        handles.tied_ports.clone(),
        no_marks(),
        held(),
    ));

    let _server = helper(
        Command::new(std::env::current_exe().unwrap()).env(SERVE_PORT, port.to_string()),
        &root,
    );

    let servers = wait_for(&mut view, |s| s.running.iter().any(|r| r.port == port)).await;
    let running = servers.running.iter().find(|r| r.port == port).unwrap();
    assert_eq!(running.url, format!("https://main.{name}.localhost"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_no_registered_command_started_is_listed_with_what_it_ran() {
    let tmp = tempfile::tempdir().unwrap();
    let name = repo_name("unregistered");
    let root = tmp.path().join(&name);
    std::fs::create_dir(&root).unwrap();
    let (mut view, server) = started_in_a_worktree(&tmp.path().join("config"), &root, no_ties());
    let pid = server.id();

    let servers = wait_for(&mut view, |s| s.excluded.iter().any(|e| e.pid == pid)).await;
    let excluded = servers.excluded.iter().find(|e| e.pid == pid).unwrap();
    assert!(
        excluded.reason.starts_with("not started by a registered command"),
        "{}",
        excluded.reason
    );
    assert!(
        excluded.reason.contains("helper_http_server"),
        "{}",
        excluded.reason
    );
    assert!(servers.running.iter().all(|r| r.pid != pid));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_helper_is_a_dev_server_to_the_test_alone_not_to_the_users_daemon() {
    let tmp = tempfile::tempdir().unwrap();
    let name = repo_name("unseen");
    let root = tmp.path().join(&name);
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "init"]);

    let users = state::spawn(Registry::new(Table::new()), Health::default());
    let mut users_view = users.view.clone();
    let users_config = Arc::new(jiyu::config::Live::new(tmp.path().join("users-config")));
    tokio::spawn(detector::run(
        users.tx,
        users_config,
        no_ties(),
        no_marks(),
        held(),
    ));
    let tests = state::spawn(Registry::new(Table::new()), Health::default());
    let mut tests_view = tests.view.clone();
    tokio::spawn(detector::run(
        tests.tx,
        registering_the_helper(tmp.path()),
        no_ties(),
        no_marks(),
        held(),
    ));

    // As it would be when the tests themselves run under `jiyu run`.
    let server = helper(
        Command::new(std::env::current_exe().unwrap()).env(jiyu_platform::listen::RUN_MARKER, "1"),
        &root,
    );
    let pid = server.id();

    wait_for(&mut tests_view, |s| s.running.iter().any(|r| r.pid == pid)).await;
    let servers = wait_for(&mut users_view, |s| s.excluded.iter().any(|e| e.pid == pid)).await;
    let excluded = servers.excluded.iter().find(|e| e.pid == pid).unwrap();
    assert!(
        excluded.reason.starts_with("not started by a registered command"),
        "{}",
        excluded.reason
    );
    assert!(servers.running.iter().all(|r| r.pid != pid));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_command_registered_in_the_config_gets_a_url() {
    let tmp = tempfile::tempdir().unwrap();
    let name = repo_name("registered");
    let root = tmp.path().join(&name);
    std::fs::create_dir(&root).unwrap();
    let config_dir = tmp.path().join("config");
    std::fs::create_dir(&config_dir).unwrap();
    let exe = std::env::current_exe().unwrap();
    std::fs::write(
        config_dir.join("config.toml"),
        format!("dev_commands = [\"{}\"]\n", exe.display()),
    )
    .unwrap();

    let (mut view, server) = started_in_a_worktree(&config_dir, &root, no_ties());
    let pid = server.id();
    let servers = wait_for(&mut view, |s| s.running.iter().any(|r| r.pid == pid)).await;
    assert_eq!(
        servers.running.iter().find(|r| r.pid == pid).unwrap().url,
        format!("https://main.{name}.localhost")
    );
}

/// A registered server, which would otherwise get a URL, kept from one by
/// an ignore list; what comes back is the reason `jiyu ls --all` gives.
async fn ignored_with_reason(global: Option<&str>, project: Option<&str>, stem: &str) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join(repo_name(stem));
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "init"]);
    let config_dir = tmp.path().join("config");
    std::fs::create_dir(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("config.toml"),
        format!(
            "dev_commands = [\"{} --exact helper_http_server\"]\n{}",
            std::env::current_exe().unwrap().display(),
            global.unwrap_or_default()
        ),
    )
    .unwrap();
    if let Some(text) = project {
        std::fs::write(root.join("jiyu.toml"), text).unwrap();
    }

    let handles = state::spawn(Registry::new(Table::new()), Health::default());
    let mut view = handles.view.clone();
    let config = Arc::new(jiyu::config::Live::new(config_dir));
    tokio::spawn(detector::run(handles.tx, config, no_ties(), no_marks(), held()));
    let server = spawn_server(&root);
    let pid = server.id();

    let servers = wait_for(&mut view, |s| s.excluded.iter().any(|e| e.pid == pid)).await;
    assert!(servers.running.iter().all(|r| r.pid != pid));
    servers
        .excluded
        .iter()
        .find(|e| e.pid == pid)
        .unwrap()
        .reason
        .clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pattern_in_the_ignore_list_matches_the_command_line() {
    let reason = ignored_with_reason(
        Some("[ignore]\npatterns = [\"helper_http_server\"]\n"),
        None,
        "pattern",
    )
    .await;
    assert_eq!(reason, "ignored by the config (pattern `helper_http_server`)");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_project_ships_its_own_ignore_list() {
    let reason = ignored_with_reason(
        None,
        Some("[ignore]\npatterns = [\"--exact * --nocapture\"]\n"),
        "project-ignore",
    )
    .await;
    assert_eq!(
        reason,
        "ignored by the project config (pattern `--exact * --nocapture`)"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_second_dev_server_in_a_directory_is_listed_as_suffixed_not_renamed() {
    let tmp = tempfile::tempdir().unwrap();
    let name = repo_name("two-servers");
    let root = tmp.path().join(&name);
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "init"]);

    let handles = state::spawn(Registry::new(Table::new()), Health::default());
    let mut view = handles.view.clone();
    let config = registering_the_helper(tmp.path());
    tokio::spawn(detector::run(
        handles.tx.clone(),
        config,
        no_ties(),
        no_marks(),
        held(),
    ));

    let first = spawn_server(&root);
    let second = spawn_server(&root);
    let pids = [first.id(), second.id()];
    let servers = wait_for(&mut view, |s| {
        pids.iter().all(|pid| s.running.iter().any(|r| r.pid == *pid))
    })
    .await;

    let ours: Vec<_> = servers.running.iter().filter(|r| pids.contains(&r.pid)).collect();
    let plain = ours
        .iter()
        .find(|r| r.collides_with.is_none())
        .expect("one of the two has the plain name");
    let suffixed = ours
        .iter()
        .find(|r| r.collides_with.is_some())
        .expect("the other has the suffix");
    assert_eq!(
        suffixed.collides_with.as_deref(),
        Some(plain.url.as_str()),
        "it points at the URL that has the name, which is in the same list"
    );
    let (label, rest) = plain
        .url
        .strip_prefix("https://")
        .and_then(|host| host.split_once('.'))
        .expect("a URL of at least two labels");
    assert_eq!(suffixed.url, format!("https://{label}-2.{rest}"));

    let out = jiyu::cli::ls(&servers, false);
    let line = out
        .lines()
        .find(|line| line.starts_with(&suffixed.url))
        .unwrap_or_else(|| panic!("no line for {}: {out}", suffixed.url));
    assert!(line.ends_with(&format!("({label} is taken)")), "{line}");
    assert!(!line.contains("renamed"), "{line}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_a_framework_moved_into_a_serving_directory_is_named_by_the_project() {
    let tmp = tempfile::tempdir().unwrap();
    let name = repo_name("shop");
    let root = tmp.path().join(&name);
    let project = root.join("apps/site");
    std::fs::create_dir_all(project.join("public")).unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "init"]);

    let config_dir = tmp.path().join("config");
    std::fs::create_dir(&config_dir).unwrap();
    let exe = std::env::current_exe().unwrap();
    std::fs::write(
        config_dir.join("config.toml"),
        format!(
            "dev_commands = [\"{} {STARTS_THE_SERVER} --exact helper_http_server --nocapture\"]\n",
            exe.display()
        ),
    )
    .unwrap();

    let handles = state::spawn(Registry::new(Table::new()), Health::default());
    let mut view = handles.view.clone();
    let config = Arc::new(jiyu::config::Live::new(config_dir));
    tokio::spawn(detector::run(handles.tx, config, no_ties(), no_marks(), held()));

    // `php artisan serve` listens on a port it chose, below the command;
    // one the OS picked would be internal to the command (#274).
    let port = chosen_port();
    let _server = spawn_server_serving_below(&project, &project.join("public"), port);

    let servers = wait_for(&mut view, |s| s.running.iter().any(|r| r.port == port)).await;
    let running = servers.running.iter().find(|r| r.port == port).unwrap();
    assert_eq!(running.url, format!("https://site.main.{name}.localhost"));
}

/// A free port outside the ranges macOS and Linux pick from for port 0, so
/// no other test's listener can be handed it between this check and the
/// helper's bind.
fn chosen_port() -> u16 {
    let from = 20_000 + u16::try_from(std::process::id() % 10_000).unwrap_or(0);
    (from..32_768)
        .chain(20_000..from)
        .find(|port| TcpListener::bind(("127.0.0.1", *port)).is_ok())
        .expect("a free port below the ephemeral ranges")
}

/// `wrangler dev` listens on ports the OS picked in the processes it starts
/// below itself, and prints none of them (#274). macOS alone: Linux picks
/// from 32768, below the range jiyu reads as picked.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread")]
async fn a_port_the_os_picked_below_a_registered_command_gets_no_url() {
    let tmp = tempfile::tempdir().unwrap();
    let name = repo_name("worker");
    let root = tmp.path().join(&name);
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "init"]);

    let config_dir = tmp.path().join("config");
    std::fs::create_dir(&config_dir).unwrap();
    let command = format!(
        "{} {STARTS_THE_SERVER} --exact helper_http_server --nocapture",
        std::env::current_exe().unwrap().display()
    );
    std::fs::write(
        config_dir.join("config.toml"),
        format!("dev_commands = [\"{command}\"]\n"),
    )
    .unwrap();

    let handles = state::spawn(Registry::new(Table::new()), Health::default());
    let mut view = handles.view.clone();
    let config = Arc::new(jiyu::config::Live::new(config_dir));
    tokio::spawn(detector::run(handles.tx, config, no_ties(), no_marks(), held()));

    // Port 0: the helper below the command binds whatever the OS gives it.
    let _server = spawn_server_serving_below(&root, &root, 0);

    // Other dev servers on the machine are seen too, so this one is told
    // by the command that started it.
    let ours = |e: &&jiyu_core::view::ExcludedServer| {
        e.reason.contains("the OS picked") && e.reason.contains(&command)
    };
    let servers = wait_for(&mut view, |s| s.excluded.iter().any(|e| ours(&e))).await;
    let excluded = servers.excluded.iter().find(ours).unwrap();
    assert!(
        jiyu_core::judge::EPHEMERAL_PORTS.contains(&excluded.port),
        "{excluded:?}"
    );
    assert!(servers.running.iter().all(|r| r.port != excluded.port));
}

#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_renamed_itself_still_gets_a_url_from_jiyu_run() {
    let tmp = tempfile::tempdir().unwrap();
    let name = repo_name("rails");
    let root = tmp.path().join(&name);
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "init"]);

    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let marks = jiyu::runmark::Marks::in_dir(tmp.path().join("run-marks"));
    let handles = state::spawn(Registry::new(Table::new()), Health::default());
    let mut view = handles.view.clone();
    let config = Arc::new(jiyu::config::Live::new(tmp.path().join("config")));
    tokio::spawn(detector::run(
        handles.tx,
        config,
        no_ties(),
        marks.clone(),
        held(),
    ));

    let server = helper(
        Command::new(std::env::current_exe().unwrap())
            .env(SERVE_PORT, port.to_string())
            .env(
                SERVE_TITLE,
                format!("puma 8.0.2 (tcp://127.0.0.1:{port}) [rails]"),
            )
            .env(SERVE_DELAY, "1"),
        &root,
    );
    let pid = server.id();
    marks.mark(pid, "ruby server.rb").unwrap();

    let servers = wait_for(&mut view, |s| s.running.iter().any(|r| r.pid == pid)).await;
    assert_eq!(
        servers.running.iter().find(|r| r.pid == pid).unwrap().url,
        format!("https://main.{name}.localhost")
    );
}

#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_renamed_itself_is_listed_as_not_saying_what_it_ran() {
    let tmp = tempfile::tempdir().unwrap();
    let name = repo_name("renamed");
    let root = tmp.path().join(&name);
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "init"]);

    let handles = state::spawn(Registry::new(Table::new()), Health::default());
    let mut view = handles.view.clone();
    let config = Arc::new(jiyu::config::Live::new(tmp.path().join("config")));
    tokio::spawn(detector::run(handles.tx, config, no_ties(), no_marks(), held()));

    let server = helper(
        Command::new(std::env::current_exe().unwrap())
            .env(SERVE_TITLE, "puma 8.0.2 (tcp://127.0.0.1:3003) [rails]"),
        &root,
    );
    let pid = server.id();

    let servers = wait_for(&mut view, |s| s.excluded.iter().any(|e| e.pid == pid)).await;
    let excluded = servers.excluded.iter().find(|e| e.pid == pid).unwrap();
    assert_eq!(
        excluded.reason,
        "does not say what it ran; it renamed itself \
         \"puma 8.0.2 (tcp://127.0.0.1:3003) [rails]\" \
         → start it with `jiyu run`, or tie the port with `jiyu register`"
    );
    assert!(servers.running.iter().all(|r| r.pid != pid));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement; `cargo xtask measure` runs it"]
async fn urls_arrive_within_the_requirement_at_size() {
    let tmp = tempfile::tempdir().unwrap();
    let name = repo_name("size");
    let root = tmp.path().join(&name);
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "init"]);

    let mut registry = Registry::new(Table::new());
    stopped_urls(&mut registry, DEFAULT_LIMIT);
    assert_eq!(registry.table().records().len(), DEFAULT_LIMIT);

    let mut handles = state::spawn(registry, Health::default());
    let mut view = handles.view.clone();
    let config = registering_the_helper(tmp.path());
    tokio::spawn(detector::run(
        handles.tx.clone(),
        config,
        no_ties(),
        no_marks(),
        held(),
    ));

    let announced: Arc<std::sync::Mutex<std::collections::HashMap<u16, Instant>>> = Arc::default();
    let arrivals = announced.clone();
    tokio::spawn(async move {
        while let Some(announcement) = handles.announcements.recv().await {
            arrivals
                .lock()
                .unwrap()
                .insert(announcement.upstream.addr.port(), Instant::now());
        }
    });

    let started = Instant::now();
    let standing = spawn_ports(&root, &free_ports(SERVERS), Duration::ZERO);
    let load = standing.id();
    let gave_up = Instant::now() + Duration::from_secs(60);
    loop {
        let running = view
            .borrow_and_update()
            .running
            .iter()
            .filter(|r| r.pid == load)
            .count();
        if running >= SERVERS {
            break;
        }
        assert!(
            Instant::now() < gave_up,
            "only {running} of the {SERVERS} standing dev servers were given URLs"
        );
        let _ = tokio::time::timeout(Duration::from_millis(500), view.changed()).await;
    }
    let standing_took = started.elapsed();

    let sampling = Instant::now();
    let scans_before = detector::counts::taken().0;
    let ports = free_ports(SAMPLES);
    let sampled = spawn_ports(&root, &ports, STAGGER);

    let mut ready = Vec::new();
    for &port in &ports {
        let gave_up = Instant::now() + Duration::from_secs(30);
        loop {
            if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                ready.push(Instant::now());
                break;
            }
            assert!(Instant::now() < gave_up, "the helper never took port {port}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    let gave_up = Instant::now() + Duration::from_secs(30);
    let took: Vec<Duration> = loop {
        let took: Vec<Duration> = {
            let arrived = announced.lock().unwrap();
            ports
                .iter()
                .zip(&ready)
                .filter_map(|(port, ready)| Some(arrived.get(port)?.saturating_duration_since(*ready)))
                .collect()
        };
        if took.len() == ports.len() {
            break took;
        }
        assert!(
            Instant::now() < gave_up,
            "only {} of {} URLs arrived",
            took.len(),
            ports.len()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let scans = detector::counts::taken().0 - scans_before;
    let cadence = sampling.elapsed() / u32::try_from(scans.max(1)).unwrap_or(u32::MAX);

    let mut sorted = took.clone();
    sorted.sort_unstable();
    let median = at(&sorted, 50);
    let p95 = at(&sorted, 95);
    let worst = *sorted.last().unwrap();
    println!(
        "URL arrival at {SERVERS} servers and {DEFAULT_LIMIT} URLs, {} samples one every \
         {STAGGER:?}: median {median:?}, p95 {p95:?}, worst {worst:?}",
        took.len(),
    );
    println!(
        "  the loop scanned every {cadence:?} while this ran, of the {:?} it may stretch to; the \
         {SERVERS} standing dev servers took {standing_took:?} to have their URLs; the clock \
         stops at the announcement, one channel send from the notification",
        detector::MAX_SCAN_INTERVAL,
    );
    drop((standing, sampled));

    if cadence > detector::MAX_SCAN_INTERVAL {
        println!(
            "  the machine was busy: the loop could not keep even the {:?} it stretches to, so \
             the numbers above are not judged",
            detector::MAX_SCAN_INTERVAL,
        );
        return;
    }

    assert!(
        p95 < ARRIVAL_BUDGET,
        "the 95th of {} arrivals took {p95:?}, over the {ARRIVAL_BUDGET:?} the requirement \
         allows (median {median:?}, worst {worst:?})",
        took.len(),
    );
    assert!(
        p95 + GUIDE_BUDGET < RESTART_BUDGET,
        "the 95th of {} arrivals took {p95:?}, which leaves less than the {GUIDE_BUDGET:?} the \
         guide page is measured against inside the {RESTART_BUDGET:?} a restart is allowed",
        took.len(),
    );
}

const ARRIVAL_BUDGET: Duration = Duration::from_secs(3);

const RESTART_BUDGET: Duration = Duration::from_secs(3);

const GUIDE_BUDGET: Duration = Duration::from_millis(500);

const SERVERS: usize = 50;

const SAMPLES: usize = 40;

const STAGGER: Duration = Duration::from_millis(130);

fn at(sorted: &[Duration], percent: usize) -> Duration {
    let index = (sorted.len() * percent).div_ceil(100).saturating_sub(1);
    sorted[index]
}

fn stopped_urls(registry: &mut Registry, count: usize) {
    for i in 0..count {
        let id = jiyu_core::server::ServerId {
            pid: u32::try_from(i).unwrap() + 100_000,
            port: 3000,
        };
        let root = std::path::PathBuf::from(format!("/src/shop-{i}"));
        registry
            .up(
                id,
                jiyu_core::registry::Behind {
                    process: None,
                    run: None,
                },
                jiyu_core::server::Placement {
                    worktree: Some(root.clone()),
                    branch: Some(format!("branch-{i}")),
                    dir: root,
                    origin: jiyu_core::name::Origin::Git {
                        repo: "shop".to_owned(),
                        branch: Some(format!("branch-{i}")),
                        worktree_dir: format!("shop-{i}"),
                        subdir: None,
                    },
                    device: None,
                },
                jiyu_core::server::Upstream {
                    addr: "127.0.0.1:3000".parse().unwrap(),
                    scheme: jiyu_core::server::Scheme::Http,
                },
                "node".to_owned(),
                i as u64,
            )
            .expect("room");
        registry.down(id, i as u64);
    }
}

fn free_ports(count: usize) -> Vec<u16> {
    let held: Vec<TcpListener> = (0..count)
        .map(|_| TcpListener::bind("127.0.0.1:0").unwrap())
        .collect();
    held.iter().map(|l| l.local_addr().unwrap().port()).collect()
}

fn spawn_ports(cwd: &Path, ports: &[u16], stagger: Duration) -> Helper {
    let list: Vec<String> = ports.iter().map(u16::to_string).collect();
    helper(
        Command::new(std::env::current_exe().unwrap())
            .env(SERVE_PORTS, list.join(","))
            .env(SERVE_STAGGER, stagger.as_millis().to_string()),
        cwd,
    )
}
