#![allow(
    clippy::print_stderr,
    reason = "a runtime that is not installed is skipped, and the test says so"
)]

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Write};
use std::net::{IpAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;

use jiyu::ssr::runtimes::bun_problem;
use rustls::{ServerConfig, ServerConnection, StreamOwned};

const HOST: &str = "app.localhost";

struct Runtime {
    name: &'static str,
    program: &'static str,
    eval: &'static str,
    probe: &'static str,
}

const NODE: Runtime = Runtime {
    name: "Node.js",
    program: "node",
    eval: "-e",
    probe: "console.log(process.execPath); console.log(process.versions.node)",
};

const BUN: Runtime = Runtime {
    name: "Bun",
    program: "bun",
    eval: "-e",
    probe: "console.log(process.execPath); console.log(Bun.version)",
};

const DENO: Runtime = Runtime {
    name: "Deno",
    program: "deno",
    eval: "eval",
    probe: "console.log(Deno.execPath()); console.log(Deno.version.deno)",
};

struct Installed {
    exe: PathBuf,
    version: String,
}

impl Runtime {
    fn installed(&self) -> Option<Installed> {
        let Some(found) = on_path(self.program) else {
            eprintln!("skipped {}: `{}` is not on PATH", self.name, self.program);
            return None;
        };
        let probed = Command::new(&found)
            .args([self.eval, self.probe])
            .stdin(Stdio::null())
            .output();
        let output = match probed {
            Ok(output) if output.status.success() => output,
            Ok(output) => {
                eprintln!(
                    "skipped {}: {} did not report its path and version\n{}",
                    self.name,
                    found.display(),
                    String::from_utf8_lossy(&output.stderr)
                );
                return None;
            }
            Err(err) => {
                eprintln!("skipped {}: running {}: {err}", self.name, found.display());
                return None;
            }
        };
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        let mut lines = text.lines().map(str::trim);
        let exe = PathBuf::from(lines.next().unwrap_or_default());
        let version = lines.next().unwrap_or_default().to_owned();
        assert!(
            exe.is_absolute(),
            "{} reported {} as its path",
            self.name,
            exe.display()
        );
        Some(Installed { exe, version })
    }
}

fn on_path(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
}

fn fetch_script(url: &str) -> String {
    format!(
        "fetch({url:?}).then(r => r.text()).then(\
         t => {{ if (t !== 'ok') {{ console.error('unexpected body: ' + t); process.exit(2); }} }}, \
         e => {{ console.error(String(e?.cause?.code ?? ''), String(e?.cause ?? e)); process.exit(1); }})"
    )
}

struct Machine {
    _root: tempfile::TempDir,
    home: PathBuf,
    work: PathBuf,
}

impl Machine {
    fn new() -> Self {
        let root = tempfile::Builder::new().prefix("j").tempdir().unwrap();
        let base = std::fs::canonicalize(root.path()).unwrap();
        let home = base.join("h");
        let work = base.join("w");
        std::fs::create_dir(&home).unwrap();
        std::fs::create_dir(&work).unwrap();
        Self {
            _root: root,
            home,
            work,
        }
    }

    fn command(&self, program: &Path) -> Command {
        let mut command = Command::new(program);
        command
            .current_dir(&self.work)
            .env_clear()
            .env("HOME", &self.home)
            .env("PATH", "/usr/bin:/bin")
            .env("DENO_NO_UPDATE_CHECK", "1")
            .stdin(Stdio::null());
        command
    }

    fn jiyu_run(&self, command: &[&str]) -> Ran {
        let mut jiyu = self.command(Path::new(env!("CARGO_BIN_EXE_jiyu")));
        jiyu.arg("run").arg("--").args(command);
        Ran::from(jiyu.output().unwrap())
    }

    fn ca(&self) -> PathBuf {
        self.home.join(".local/share/jiyu/ca")
    }
}

struct Ran {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl From<Output> for Ran {
    fn from(output: Output) -> Self {
        Self {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }
}

impl std::fmt::Debug for Ran {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "exit {:?}\n--- stdout\n{}--- stderr\n{}",
            self.code, self.stdout, self.stderr
        )
    }
}

fn loopback_addresses() -> Vec<IpAddr> {
    let found: BTreeSet<IpAddr> = (HOST, 0)
        .to_socket_addrs()
        .map_or_default(|addrs| addrs.map(|a| a.ip()).filter(IpAddr::is_loopback).collect());
    found.into_iter().collect()
}

fn bind_all(addresses: &[IpAddr]) -> (u16, Vec<TcpListener>) {
    for _ in 0..50 {
        let first = TcpListener::bind((addresses[0], 0)).unwrap();
        let port = first.local_addr().unwrap().port();
        let rest: Result<Vec<_>, _> = addresses[1..]
            .iter()
            .map(|ip| TcpListener::bind((*ip, port)))
            .collect();
        if let Ok(mut listeners) = rest {
            listeners.insert(0, first);
            return (port, listeners);
        }
    }
    panic!("no port free on every one of {addresses:?}");
}

fn serve(ca: &Path, addresses: &[IpAddr]) -> u16 {
    let authority = jiyu_pki::Authority::load(ca).expect("the CA jiyu run made loads");
    let resolver = jiyu_pki::Resolver::new(authority, "localhost", |host| host == HOST);
    let mut config = ServerConfig::clone(&jiyu_proxy::tls_config(Arc::new(resolver)));
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let config = Arc::new(config);
    let (port, listeners) = bind_all(addresses);
    for listener in listeners {
        let config = config.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let config = config.clone();
                std::thread::spawn(move || answer(&config, stream));
            }
        });
    }
    port
}

fn answer(config: &Arc<ServerConfig>, stream: TcpStream) {
    let Ok(connection) = ServerConnection::new(config.clone()) else {
        return;
    };
    let mut tls = StreamOwned::new(connection, stream);
    let mut reader = BufReader::new(&mut tls);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) if line == "\r\n" => break,
            Ok(_) => {}
        }
    }
    let _ = tls.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok");
    tls.conn.send_close_notify();
    let _ = tls.flush();
}

fn check(runtime: &Runtime, expect_trusted: impl FnOnce(&str) -> bool) {
    let Some(installed) = runtime.installed() else {
        return;
    };
    let addresses = loopback_addresses();
    if addresses.is_empty() {
        eprintln!(
            "skipped {}: {HOST} does not resolve to a loopback address here",
            runtime.name
        );
        return;
    }
    let machine = Machine::new();
    let made = machine.jiyu_run(&["/usr/bin/true"]);
    assert_eq!(made.code, Some(0), "jiyu run makes its CA\n{made:?}");
    let port = serve(&machine.ca(), &addresses);
    let script = fetch_script(&format!("https://{HOST}:{port}/"));
    let exe = installed.exe.to_str().unwrap();
    let what = format!("{} {} ({exe})", runtime.name, installed.version);

    let without = Ran::from(
        machine
            .command(&installed.exe)
            .args([runtime.eval, &script])
            .output()
            .unwrap(),
    );
    assert_ne!(
        without.code,
        Some(0),
        "{what} trusted the jiyu CA with nothing pointing at it\n{without:?}"
    );
    assert!(
        without.stderr.to_ascii_lowercase().contains("cert"),
        "{what} failed for a reason other than the certificate\n{without:?}"
    );

    let with = machine.jiyu_run(&[exe, runtime.eval, &script]);
    if expect_trusted(&installed.version) {
        assert_eq!(
            with.code,
            Some(0),
            "{what} did not trust the jiyu CA with the environment jiyu run gives it\n{with:?}"
        );
    } else {
        eprintln!(
            "{what} is a version jiyu doctor warns about; with jiyu run it exited {:?}\n{with:?}",
            with.code
        );
    }
}

#[test]
fn node_trusts_jiyus_certificate_only_through_jiyu_run() {
    check(&NODE, |_| true);
}

#[test]
fn bun_trusts_jiyus_certificate_through_jiyu_run_where_jiyu_says_it_does() {
    check(&BUN, |version| bun_problem(version).is_none());
}

#[test]
fn deno_trusts_jiyus_certificate_only_through_jiyu_run() {
    check(&DENO, |_| true);
}
