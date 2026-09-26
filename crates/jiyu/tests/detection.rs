//! End to end: a real process listening in a Git worktree gets a URL, and
//! loses its running state when it exits.
//!
//! The measurement at the end of the file also lives here, because what it
//! needs is what these tests have: a helper that is a dev server to the
//! daemon, and a daemon to find it.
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
/// The port the helper binds; any free one when it is not set.
const SERVE_PORT: &str = "JIYU_TEST_SERVE_PORT";
/// Seconds the helper waits before it binds.
const SERVE_DELAY: &str = "JIYU_TEST_SERVE_DELAY";
/// Ports the helper takes one after another, comma separated, serving each
/// as it takes it. A dev server with several of them is what the arrival
/// measurement samples against.
const SERVE_PORTS: &str = "JIYU_TEST_SERVE_PORTS";
/// Milliseconds between the ports of [`SERVE_PORTS`].
const SERVE_STAGGER: &str = "JIYU_TEST_SERVE_STAGGER";
/// Seconds the helper holds the port with nothing behind it: it accepts
/// every connection and closes it without answering, the way Nuxt's Nitro
/// does for the nine seconds it builds (#144).
const SERVE_DEAF: &str = "JIYU_TEST_SERVE_DEAF";
/// A directory below this one to serve from: the helper starts another of
/// itself there and only waits, the way `php artisan serve` runs the PHP
/// built-in server with its working directory set to `public/` (#147).
const SERVE_BELOW: &str = "JIYU_TEST_SERVE_BELOW";
/// A title the helper writes over its own command line before it binds,
/// the way Puma does (#127).
///
/// macOS only, and so are the tests that use it: the command line and the
/// environment share one region there, which is what makes a rewrite take
/// both, and reading around that is what the fix is about.
#[cfg(target_os = "macos")]
const SERVE_TITLE: &str = "JIYU_TEST_SERVE_TITLE";

/// Not a test on its own: when the variable is set, this runs as a child
/// process that answers HTTP until it is killed. The detector ignores its
/// own process, so the server has to be a separate one.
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
    // Stands in for the build a dev server does before it listens.
    if let Some(wait) = std::env::var(SERVE_DELAY).ok().and_then(|s| s.parse().ok()) {
        std::thread::sleep(Duration::from_secs(wait));
    }
    // Stands in for a framework that serves from a directory of its own:
    // this process holds no socket, and the one that does runs below it.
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
    // Every variable this helper reads is read above, because this takes
    // the environment with it.
    #[cfg(target_os = "macos")]
    if let Ok(title) = std::env::var(SERVE_TITLE) {
        rename_this_process(&title);
    }
    // A helper whose kill was lost — the test binary was itself killed, say
    // — would otherwise listen until the machine is restarted. When the
    // binary that started it goes, this process is handed to launchd, and
    // there is nothing left for it to serve.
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

    // One dev server on many ports, taken one after another, which is how
    // the arrival measurement gets its samples: what differs between them
    // is where the server became ready within the daemon's scan cycle, and
    // that is what the requirement's 95% is a 95% of.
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

/// Answers HTTP on `listener` until the process ends, dropping every
/// connection until `serves_from`.
fn answer_http(listener: &TcpListener, serves_from: Instant) {
    for stream in listener.incoming() {
        let mut stream = stream.unwrap();
        // The port is open and nothing is behind it yet.
        if Instant::now() < serves_from {
            drop(stream);
            continue;
        }
        let mut buf = [0u8; 1024];
        let _ = stream.read(&mut buf);
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
    }
}

/// Writes `title` over this process's command line, as `setproctitle` does
/// and as Puma does at startup (#127).
///
/// On macOS the command line and the environment sit one after another in
/// one region at the top of the stack, and this is what a server renaming
/// itself does to it: the whole region is cleared and the title written at
/// the front. Nothing of the command line or the environment is left, for
/// this process or for anyone reading it from outside — which is why the
/// helper reads every variable it needs before calling this.
#[cfg(target_os = "macos")]
fn rename_this_process(title: &str) {
    use std::ffi::{c_char, c_int};

    // libSystem's own, from `crt_externs.h`: where this process's command
    // line and environment actually live.
    unsafe extern "C" {
        fn _NSGetArgc() -> *mut c_int;
        fn _NSGetArgv() -> *mut *mut *mut c_char;
        fn _NSGetEnviron() -> *mut *mut *mut c_char;
    }

    /// One past the NUL of the string at `start`.
    ///
    /// # Safety
    /// `start` points at a NUL-terminated string.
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

/// A helper server that is killed when the test is done with it, whether
/// the test ended by returning or by panicking.
///
/// Killing it at the end of the test body is not enough: an assertion that
/// fails panics before the kill, and the helper then listens for as long as
/// the machine is up — detected, given a URL, and kept in the user's own
/// table. Five of them accumulated on this machine in a day of failing
/// timing tests.
struct Helper(Child);

impl Helper {
    fn id(&self) -> u32 {
        self.0.id()
    }

    /// Kills it now, for a test about what happens when a dev server stops.
    fn stop(&mut self) {
        self.0.kill().unwrap();
        self.0.wait().unwrap();
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        // Already stopped by the test, in which case both of these fail and
        // there is nothing to do about it.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Starts a helper in `cwd`, with or without the marker `jiyu run` sets:
/// with it the helper is a dev server whatever command started it
/// (ADR 0023), and without it nothing says so.
fn spawn_server_marked(cwd: &Path, marked: bool) -> Helper {
    let mut command = Command::new(std::env::current_exe().unwrap());
    if marked {
        command.env(jiyu_platform::listen::RUN_MARKER, "1");
    }
    helper(&mut command, cwd)
}

/// Starts `command` as a helper server in `cwd`.
fn helper(command: &mut Command, cwd: &Path) -> Helper {
    Helper(
        command
            .args(["--exact", "helper_http_server", "--nocapture"])
            .env(SERVE_ENV, "1")
            .current_dir(cwd)
            .stdout(Stdio::null())
            // Without this the child holds the test harness's stderr pipe,
            // and cargo waits for it even after the test is over.
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    )
}

/// Starts a helper in `cwd` that serves from `below`, so that the process
/// holding the socket runs in a directory the user never chose (#147).
///
/// [`STARTS_THE_SERVER`] is what tells the two command lines apart: a
/// registered command carrying it matches this process and not the one it
/// starts, which is the shape `php artisan serve` has — the child's own
/// command line is `php -S 127.0.0.1:8001 …/server.php` and matches
/// nothing.
fn spawn_server_serving_below(cwd: &Path, below: &Path, port: u16) -> Helper {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .env(SERVE_BELOW, below)
        .env(SERVE_PORT, port.to_string())
        .arg(STARTS_THE_SERVER);
    helper(&mut command, cwd)
}

/// An argument libtest takes and the helper ignores, given only to the
/// process that starts the server, and in front of the rest so that a
/// registered command holding it is no prefix of the child's command line.
const STARTS_THE_SERVER: &str = "--test-threads=1";

/// A detector with no mark from `jiyu run` to find: a directory that does
/// not exist stands for a machine where nothing was started that way.
fn no_marks() -> jiyu::runmark::Marks {
    jiyu::runmark::Marks::in_dir(std::path::PathBuf::from("/nonexistent/jiyu-run-marks"))
}

/// A detector with nothing tied to a directory by hand.
fn no_ties() -> tokio::sync::watch::Receiver<Arc<jiyu::registered::Ports>> {
    let (tx, rx) = tokio::sync::watch::channel(Arc::new(jiyu::registered::Ports::default()));
    // The sender lives as long as the test, so the receiver stays open.
    Box::leak(Box::new(tx));
    rx
}

/// A repository name nothing else on this machine is holding.
///
/// The detector looks at the whole machine, so two dev servers in
/// repositories of the same name on the same branch are two servers under
/// one base name, and one of them is told it is the second (ADR 0017).
/// Two runs of these tests at once are exactly that, and so is a developer
/// whose own `shop` is running while they type `cargo test`. The process
/// is what no other run shares.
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
        // Without this the child holds the test harness's stderr pipe, and
        // cargo waits for it even after the test is over.
        .stderr(Stdio::null())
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
    let name = repo_name("shop");
    let root = tmp.path().join(&name);
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "init"]);

    let handles = state::spawn(Registry::new(Table::new()), Health::default());
    let mut view = handles.view.clone();
    // A config directory with no file: the defaults.
    let config = Arc::new(jiyu::config::Live::new(tmp.path().join("config")));
    tokio::spawn(detector::run(handles.tx.clone(), config, no_ties(), no_marks()));

    let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let proxy = jiyu_proxy::Proxy::new(handles.routes.clone());
    tokio::spawn(jiyu_proxy::serve(proxy_listener, Arc::new(proxy)));

    // A port of the test's choosing, so that what the URL names can be
    // held against it below.
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut server = helper(
        Command::new(std::env::current_exe().unwrap())
            .env(jiyu_platform::listen::RUN_MARKER, "1")
            .env(SERVE_PORT, port.to_string()),
        &root,
    );
    let pid = server.id();
    let started = Instant::now();
    let servers = wait_for(&mut view, |s| s.running.iter().any(|r| r.pid == pid)).await;
    let running = servers.running.iter().find(|r| r.pid == pid).unwrap();
    assert_eq!(running.url, format!("https://main.{name}.localhost"));
    assert_eq!(running.place.branch.as_deref(), Some("main"));
    // The detector looks at the whole machine, so a dev server somebody
    // left running from an earlier session is in the same table as this
    // one. What the request below asks is whether the URL reaches *this*
    // server, and it can only ask that if the URL names this server's port:
    // otherwise a wrong answer would be read as the proxy failing rather
    // than as the name having been given to something else.
    assert_eq!(running.port, port, "the URL names another server's port");
    // The requirement is 3 s from readiness; the child also needs time to start.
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

/// A real repository moved underneath a real dev server, which is what
/// `git worktree move`, an `mv ~/src/shop ~/work/shop`, and one rename of a
/// `ghq` root all are: the URL is the one it had, and not that URL with a
/// `-2` it would then keep for good (#190).
///
/// The daemon is given Git's own answer about the places its rows name,
/// because that is what it runs with. The only places it is asked about are
/// this test's own temporary directories: its table starts empty.
///
/// The repository is named for this test and not `shop`, because the
/// detector looks at the whole machine: the tests in this file run beside
/// each other, so two of them in a repository of the same name on the same
/// branch would each see the other's dev server and one would be told it is
/// the second in that name.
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
    let config = Arc::new(jiyu::config::Live::new(tmp.path().join("config")));
    tokio::spawn(detector::run(handles.tx.clone(), config, no_ties(), no_marks()));

    let mut server = spawn_server_marked(&from, true);
    let pid = server.id();
    let servers = wait_for(&mut view, |s| s.running.iter().any(|r| r.pid == pid)).await;
    let url = servers.running.iter().find(|r| r.pid == pid).unwrap().url.clone();
    assert_eq!(url, format!("https://main.{name}.localhost"));
    server.stop();
    wait_for(&mut view, |s| s.running.iter().all(|r| r.pid != pid)).await;

    // The repository, moved. It is the same repository on the same branch,
    // so the name it asks for is the name it already has.
    std::fs::rename(&from, &to).unwrap();

    let mut again = spawn_server_marked(&to, true);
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

/// A repository where nothing registers the command that starts the server.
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
    tokio::spawn(detector::run(handles.tx, config, ties, no_marks()));
    let server = spawn_server_marked(root, false);
    (view, server)
}

/// A dev server builds before it listens, and nothing else on a quiet
/// machine changes meanwhile. The URL must still arrive within the three
/// seconds the requirements name, counted from when it starts listening.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_binds_long_after_it_starts_is_still_found_at_once() {
    binds_late_and_is_found_at_once(Order::DaemonFirst).await;
}

/// The same server, already building when the daemon starts.
///
/// This is what a login or an upgrade looks like: the daemon comes up
/// beside dev servers that are part-way through starting. It cannot tell
/// them from processes that have been up for hours, so it has to treat
/// everything it finds on its first scan as something that may be about to
/// listen.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_already_starting_when_the_daemon_does_is_found_at_once_too() {
    binds_late_and_is_found_at_once(Order::ServerFirst).await;
}

/// Which of the two was there first. The daemon's first scan is the whole
/// difference, so the two orders are different tests.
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
    let config = Arc::new(jiyu::config::Live::new(tmp.path().join("config")));
    let detector = || {
        tokio::spawn(detector::run(
            handles.tx.clone(),
            config.clone(),
            no_ties(),
            no_marks(),
        ))
    };
    if matches!(order, Order::DaemonFirst) {
        detector();
    }

    // A free port, which the helper takes six seconds from now.
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let server = helper(
        Command::new(std::env::current_exe().unwrap())
            .env(jiyu_platform::listen::RUN_MARKER, "1")
            .env(SERVE_PORT, port.to_string())
            .env(SERVE_DELAY, "6"),
        &root,
    );
    let pid = server.id();
    if matches!(order, Order::ServerFirst) {
        // Long enough that the helper is in the process list before the
        // daemon takes its first one, which is the point of this order.
        tokio::time::sleep(Duration::from_secs(1)).await;
        detector();
    }

    // Wait for the moment it starts listening; the three seconds are
    // counted from there (requirements: 割り当ての速さ).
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

/// A dev server that opens its port before its request handler is ready.
///
/// This is #144: Nuxt's Nitro logged `built in 9337ms` on the run it was
/// found on, and every connection until then was accepted and dropped
/// without a byte. That shape used to be classified `NotHttp` on the first
/// probe and never revisited, so the server got no URL for the life of the
/// process and `jiyu ls --all` said "answered, but not with HTTP" about a
/// server that was serving HTTP.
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
    let config = Arc::new(jiyu::config::Live::new(tmp.path().join("config")));
    tokio::spawn(detector::run(handles.tx.clone(), config, no_ties(), no_marks()));

    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    // Five seconds is shorter than Nitro's nine and long enough that the
    // first probe lands inside it: a scan and the settling window together
    // are under two seconds.
    let server = helper(
        Command::new(std::env::current_exe().unwrap())
            .env(jiyu_platform::listen::RUN_MARKER, "1")
            .env(SERVE_PORT, port.to_string())
            .env(SERVE_DEAF, "5"),
        &root,
    );
    let pid = server.id();

    let servers = wait_for(&mut view, |s| s.running.iter().any(|r| r.pid == pid)).await;
    let running = servers.running.iter().find(|r| r.pid == pid).unwrap();
    assert_eq!(running.port, port, "the URL names another server's port");
}

/// A monorepo says which of its servers is which, instead of leaving the
/// label to the directory each was started from (ADR 0017).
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
    let config = Arc::new(jiyu::config::Live::new(tmp.path().join("config")));
    tokio::spawn(detector::run(handles.tx, config, no_ties(), no_marks()));

    // Started in the worktree root, so without the declaration it would
    // take the worktree's own name.
    let _server = helper(
        Command::new(std::env::current_exe().unwrap())
            .env(jiyu_platform::listen::RUN_MARKER, "1")
            .env(SERVE_PORT, port.to_string()),
        &root,
    );

    let servers = wait_for(&mut view, |s| s.running.iter().any(|r| r.port == port)).await;
    let running = servers.running.iter().find(|r| r.port == port).unwrap();
    assert_eq!(running.url, format!("https://api.main.{name}.localhost"));
}

/// A port tied to a directory by hand gets a URL although no registered
/// command started the server (ADR 0024) — the way out for a dev server in
/// a container, or one jiyu cannot see for any other reason.
#[tokio::test(flavor = "multi_thread")]
async fn a_port_tied_to_a_directory_gets_a_url_whatever_started_it() {
    let tmp = tempfile::tempdir().unwrap();
    let name = repo_name("tied");
    let root = tmp.path().join(&name);
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "init"]);

    // A free port, which the helper below takes right after.
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut tied = jiyu::registered::Ports::default();
    tied.add(port, std::fs::canonicalize(&root).unwrap());
    // The ties as the core holds them; `jiyu register` goes through it.
    let handles = state::spawn_with(Registry::new(Table::new()), Health::default(), tied);
    let mut view = handles.view.clone();
    let config = Arc::new(jiyu::config::Live::new(tmp.path().join("config")));
    tokio::spawn(detector::run(
        handles.tx,
        config,
        handles.tied_ports.clone(),
        no_marks(),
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
    // The command line is shown, so the user knows what to register.
    assert!(
        excluded.reason.contains("helper_http_server"),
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

/// Two dev servers in one directory, which is where a numbered suffix
/// comes from (requirements: URL の割り当て).
///
/// The second of them is suffixed from the moment it is named: it never
/// answered on the plain name, which the first one is answering on the
/// whole time. The list used to call that a rename, in the same words it
/// used when a URL really had moved, so a user checking whether their URL
/// had held was told it had not (#163).
#[tokio::test(flavor = "multi_thread")]
async fn the_second_dev_server_in_a_directory_is_listed_as_suffixed_not_renamed() {
    let tmp = tempfile::tempdir().unwrap();
    // A repository name no other test uses: the detector sees every
    // listening process on the machine, and a server of another test in a
    // repository of the same name would be the name these two collide
    // with, rather than each other.
    let name = repo_name("two-servers");
    let root = tmp.path().join(&name);
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "init"]);

    let handles = state::spawn(Registry::new(Table::new()), Health::default());
    let mut view = handles.view.clone();
    let config = Arc::new(jiyu::config::Live::new(tmp.path().join("config")));
    tokio::spawn(detector::run(handles.tx.clone(), config, no_ties(), no_marks()));

    let first = spawn_server_marked(&root, true);
    let second = spawn_server_marked(&root, true);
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

/// A framework that serves from a directory of its own: the name comes
/// from the project the command was started in, not from the directory the
/// framework moved the listening process into (ADR 0017, #147).
///
/// Measured in `playground/laravel`: `php artisan serve --port=8001` runs
/// in the project and the PHP built-in server it starts listens from
/// `public/`, so every Laravel application used to be `public.<branch>.<repo>`.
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
    tokio::spawn(detector::run(handles.tx, config, no_ties(), no_marks()));

    // A port of this test's choosing: every other test's helper is
    // listening on this machine too, and the detector sees them all.
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let _server = spawn_server_serving_below(&project, &project.join("public"), port);

    let servers = wait_for(&mut view, |s| s.running.iter().any(|r| r.port == port)).await;
    let running = servers.running.iter().find(|r| r.port == port).unwrap();
    assert_eq!(running.url, format!("https://site.main.{name}.localhost"));
}

/// Puma renames itself at startup, which on macOS writes over the command
/// line and the environment together — so a Rails dev server loses the
/// command it was started by *and* the marker `jiyu run` set, and `jiyu run`
/// could not help the one case it exists for (#127).
///
/// What is left to go on is the mark `jiyu run` leaves outside the process.
///
/// macOS only: elsewhere a rewrite does not take the environment with it,
/// and the marker `jiyu run` sets is still there to be read.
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
    tokio::spawn(detector::run(handles.tx, config, no_ties(), marks.clone()));

    let server = helper(
        Command::new(std::env::current_exe().unwrap())
            // Set as `jiyu run` sets it, and gone by the time this server
            // listens, because renaming takes the environment with it.
            .env(jiyu_platform::listen::RUN_MARKER, "1")
            .env(SERVE_PORT, port.to_string())
            .env(
                SERVE_TITLE,
                format!("puma 8.0.2 (tcp://127.0.0.1:{port}) [rails]"),
            )
            // `jiyu run` marks itself before it becomes the command, so the
            // mark is always there before the server listens. Here the mark
            // is left for a process that is already running, and this is
            // what keeps it ahead of the server's first socket.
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

/// The same server without the mark: it gets no URL, and what `jiyu ls
/// --all` says of it is that it does not say what it ran — never the bytes
/// lying where its command line was, which used to be read as though they
/// were still a command line (#127).
///
/// macOS only, for the same reason as the test above.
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
    tokio::spawn(detector::run(handles.tx, config, no_ties(), no_marks()));

    let server = helper(
        Command::new(std::env::current_exe().unwrap())
            .env(jiyu_platform::listen::RUN_MARKER, "1")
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

/// How long a URL takes to arrive after the dev server can answer, taken
/// at the sizes 規模 names and often enough to say something about 95 in a
/// hundred (requirements: 応答性, 規模).
///
/// Until this, the 3 seconds were checked by one sample against a bound of
/// 5 (#168). Three things had to be decided to measure them:
///
/// **Where the samples come from.** Fifty dev servers started and stopped
/// one at a time is minutes of wall clock, and a percentile wants samples,
/// so the samples are many assignments against one daemon rather than many
/// daemons. What varies between them is the only thing that varies in the
/// answer: where the dev server became ready within the daemon's scan
/// cycle. One helper takes [`SAMPLES`] ports, one every [`STAGGER`], which
/// walks that phase across the cycle, and each port is a dev server of its
/// own to the daemon — the port is what tells two dev servers in one
/// directory apart (ADR 0017).
///
/// **Where the clock stops.** The requirement says 通知が出る, and the last
/// thing in jiyu's hands before the OS is the announcement the core makes
/// on a first assignment (ADR 0018); the notifier hands that straight to
/// the desktop, and on macOS to the app bundle, which no test can stand
/// in for. So the clock stops at the announcement, which is one channel
/// send from the notification and a step past the registry view the other
/// tests wait on.
///
/// **When not to judge.** A run on a machine too busy to keep the
/// daemon's own cadence is measuring the machine. The loop is allowed to
/// stretch to [`detector::MAX_SCAN_INTERVAL`] by itself (ADR 0007), so
/// scans further apart than that are the runtime being starved and not the
/// daemon's doing, and the run says so and judges nothing — the same
/// refusal the idle and latency measurements make (#113, #139).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement; `cargo xtask measure` runs it"]
async fn urls_arrive_within_the_requirement_at_size() {
    let tmp = tempfile::tempdir().unwrap();
    let name = repo_name("size");
    let root = tmp.path().join(&name);
    std::fs::create_dir(&root).unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["commit", "-q", "--allow-empty", "-m", "init"]);

    // 500 URLs kept, which is the table at the limit 規模 names: every
    // assignment below has to reclaim the least recently used stopped name
    // before it can take one.
    let mut registry = Registry::new(Table::new());
    stopped_urls(&mut registry, DEFAULT_LIMIT);
    assert_eq!(registry.table().records().len(), DEFAULT_LIMIT);

    let mut handles = state::spawn(registry, Health::default());
    let mut view = handles.view.clone();
    let config = Arc::new(jiyu::config::Live::new(tmp.path().join("config")));
    tokio::spawn(detector::run(handles.tx.clone(), config, no_ties(), no_marks()));

    // The announcements, which is where the clock stops. Read into a map
    // by port, because that is what a sample is known by here.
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

    // 50 dev servers running, the size the samples are taken under. They
    // are one process holding 50 ports rather than 50 processes for the
    // same reason the samples are: what they are here for is the work they
    // make the daemon do every scan, and that is counted per listener.
    let started = Instant::now();
    let standing = spawn_ports(&root, &free_ports(SERVERS), Duration::ZERO);
    let load = standing.id();
    // Not `wait_for`: this one waits longer, because fifty first
    // assignments at once is more than any other test asks for, and says
    // what is missing rather than printing a view of 500 records.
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

    // Each port in turn: the moment it answers, and then the moment its
    // URL was announced. The helper takes them in the order it was given,
    // so only the next one is ever asked.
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

    // A machine that could not keep the daemon's own cadence was not
    // measuring the daemon.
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
    // The other 3 seconds in 応答性: a restarted dev server has that long
    // to get the guide page back to the screen, and the same arrival is
    // its first half. The second is the proxy's, bounded at
    // `GUIDE_BUDGET` where it is measured
    // (`crates/jiyu-proxy/tests/guide.rs`), so the two hold together only
    // while the first stays inside what is left of the 3 seconds.
    assert!(
        p95 + GUIDE_BUDGET < RESTART_BUDGET,
        "the 95th of {} arrivals took {p95:?}, which leaves less than the {GUIDE_BUDGET:?} the \
         guide page is measured against inside the {RESTART_BUDGET:?} a restart is allowed",
        took.len(),
    );
}

/// The requirement: the URL arrives within this of the dev server being
/// able to answer, in 95 of every 100 (requirements: 応答性).
///
/// It is the requirement and not what this Mac gave on the day.
const ARRIVAL_BUDGET: Duration = Duration::from_secs(3);

/// The requirement: a restarted dev server's guide page is back to the
/// original screen within this (requirements: 応答性).
const RESTART_BUDGET: Duration = Duration::from_secs(3);

/// What the proxy's half of [`RESTART_BUDGET`] is measured against in
/// `crates/jiyu-proxy/tests/guide.rs`: from the route being published to
/// the browser being told.
const GUIDE_BUDGET: Duration = Duration::from_millis(500);

/// Dev servers running while the samples are taken (requirements: 規模).
const SERVERS: usize = 50;

/// Arrivals measured. Enough that the 95th of them is a sample and not the
/// worst one, and few enough that the whole measurement is seconds:
/// `cargo xtask measure` runs it on every push.
const SAMPLES: usize = 40;

/// Time between the dev servers whose arrival is measured.
///
/// It is not a divisor of the scan interval, so the samples walk the phase
/// of the scan cycle instead of landing on the same point of it: 40 of
/// them at 130 ms cover the second the loop scans in, five times over.
const STAGGER: Duration = Duration::from_millis(130);

/// The sample at `percent` of a sorted list, rounding up, so that the p95
/// of twenty samples is the slowest of them and not the second slowest.
fn at(sorted: &[Duration], percent: usize) -> Duration {
    let index = (sorted.len() * percent).div_ceil(100).saturating_sub(1);
    sorted[index]
}

/// `count` URLs that were assigned and whose dev servers have stopped,
/// which is what most of a full table is.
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

/// Ports nothing is listening on, for a helper to take.
fn free_ports(count: usize) -> Vec<u16> {
    let held: Vec<TcpListener> = (0..count)
        .map(|_| TcpListener::bind("127.0.0.1:0").unwrap())
        .collect();
    held.iter().map(|l| l.local_addr().unwrap().port()).collect()
}

/// A helper that takes `ports` in order, `stagger` apart, and serves each.
fn spawn_ports(cwd: &Path, ports: &[u16], stagger: Duration) -> Helper {
    let list: Vec<String> = ports.iter().map(u16::to_string).collect();
    helper(
        Command::new(std::env::current_exe().unwrap())
            .env(jiyu_platform::listen::RUN_MARKER, "1")
            .env(SERVE_PORTS, list.join(","))
            .env(SERVE_STAGGER, stagger.as_millis().to_string()),
        cwd,
    )
}
