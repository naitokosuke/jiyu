use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};

use clap::CommandFactory;
use jiyu::daemon::state::{self, Handles, Msg, Seen};
use jiyu::daemon::{Api, ControlServer, Own};
use jiyu_core::health::{Check, Health, Item};
use jiyu_core::registry::Registry;
use jiyu_core::server::{Scheme, ServerId, Upstream};
use jiyu_core::table::Table;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

static DAEMON: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const DEADLINE: Duration = Duration::from_secs(120);

struct Machine {
    _root: tempfile::TempDir,
    home: PathBuf,
    shop: PathBuf,
}

impl Machine {
    fn new() -> Self {
        let root = tempfile::Builder::new().prefix("j").tempdir().unwrap();
        let base = std::fs::canonicalize(root.path()).unwrap();
        let home = base.join("h");
        let shop = base.join("shop");
        std::fs::create_dir(&home).unwrap();
        std::fs::create_dir(&shop).unwrap();
        Self {
            _root: root,
            home,
            shop,
        }
    }

    fn socket(&self) -> PathBuf {
        self.home.join(".local/state/jiyu/run/jiyu.sock")
    }

    fn data(&self) -> PathBuf {
        self.home.join(".local/share/jiyu")
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_jiyu"));
        command
            .args(args)
            .current_dir(&self.shop)
            .env_clear()
            .env("HOME", &self.home)
            .env("PATH", "/usr/bin:/bin")
            .stdin(Stdio::null());
        command
    }

    fn jiyu(&self, args: &[&str]) -> Ran {
        Ran::from(self.command(args).output().unwrap())
    }

    async fn jiyu_async(&self, args: &[&str]) -> Ran {
        let output = tokio::time::timeout(
            DEADLINE,
            tokio::process::Command::from(self.command(args)).output(),
        )
        .await
        .unwrap_or_else(|_| panic!("jiyu {args:?} finished within {DEADLINE:?}"))
        .unwrap();
        Ran::from(output)
    }

    fn home_is_empty(&self) -> bool {
        std::fs::read_dir(&self.home).unwrap().next().is_none()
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

struct Daemon {
    handles: Handles,
    stop: oneshot::Sender<()>,
    task: JoinHandle<anyhow::Result<()>>,
}

impl Daemon {
    async fn start(machine: &Machine) -> Self {
        Self::start_with(machine, Own::default()).await
    }

    async fn start_with(machine: &Machine, own: Own) -> Self {
        let handles = state::spawn(Registry::new(Table::new()), Health::default());
        let server = ControlServer::bind(&machine.socket()).await.unwrap();
        let api = Api {
            servers: handles.view.clone(),
            events: handles.events.clone(),
            ports: handles.tied_ports.clone(),
            approvals: handles.approvals.clone(),
            configs: jiyu::daemon::projects::unread(),
            core: handles.tx.clone(),
            rejections: std::sync::Arc::default(),
            refusals: std::sync::Arc::default(),
            own,
        };
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(server.serve(api, async {
            let _ = stopped.await;
        }));
        Self { handles, stop, task }
    }

    async fn up(&self, dir: &Path, port: u16) {
        self.handles
            .tx
            .send(
                Msg::Up {
                    id: ServerId { pid: 1, port },
                    seen: Box::new(Seen {
                        placement: jiyu_detect::git::place(dir),
                        upstream: Upstream {
                            addr: ([127, 0, 0, 1], port).into(),
                            scheme: Scheme::Http,
                        },
                        process_name: "node".to_owned(),
                        process: None,
                        run: None,
                    }),
                    announce: false,
                }
                .into(),
            )
            .await
            .unwrap();
        let mut view = self.handles.view.clone();
        tokio::time::timeout(
            DEADLINE,
            view.wait_for(|servers| servers.running.iter().any(|s| s.port == port)),
        )
        .await
        .expect("the server is listed")
        .unwrap();
    }

    async fn failing(&self, item: Item) {
        self.handles
            .tx
            .send(
                Msg::Health {
                    item,
                    check: Check::Failing {
                        cause: "broken for the test".to_owned(),
                    },
                }
                .into(),
            )
            .await
            .unwrap();
        let mut view = self.handles.view.clone();
        tokio::time::timeout(
            DEADLINE,
            view.wait_for(|servers| servers.health.iter().any(|h| h.item == item.name() && !h.ok)),
        )
        .await
        .expect("the failure is listed")
        .unwrap();
    }

    async fn stop(self) {
        self.stop.send(()).unwrap();
        self.task.await.unwrap().unwrap();
    }
}

fn subcommand_paths() -> Vec<Vec<String>> {
    let mut paths = Vec::new();
    for command in jiyu::args::Cli::command().get_subcommands() {
        let name = command.get_name().to_owned();
        paths.push(vec![name.clone()]);
        for nested in command.get_subcommands() {
            paths.push(vec![name.clone(), nested.get_name().to_owned()]);
        }
    }
    paths
}

#[test]
fn version_prints_the_package_version() {
    let machine = Machine::new();
    for flag in ["--version", "-V"] {
        let ran = machine.jiyu(&[flag]);
        assert_eq!(ran.code, Some(0), "{ran:?}");
        assert_eq!(ran.stdout, format!("jiyu {}\n", env!("CARGO_PKG_VERSION")));
    }
}

#[test]
fn verify_release_refuses_an_archive_its_bundle_does_not_attest() {
    let machine = Machine::new();
    let archive = machine.home.join("jiyu-aarch64-apple-darwin.tar.gz");
    std::fs::write(&archive, b"not the v0.2.0 archive").unwrap();
    let bundle = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/v0.2.0.sigstore.json");

    let ran = machine.jiyu(&["verify-release", "v0.2.0", archive.to_str().unwrap(), bundle]);

    assert_eq!(ran.code, Some(1), "{ran:?}");
    assert_eq!(ran.stdout, "", "{ran:?}");
    assert!(
        ran.stderr
            .contains("is not the file the release workflow attested"),
        "{ran:?}"
    );
}

#[test]
fn verify_release_names_a_bundle_it_cannot_read() {
    let machine = Machine::new();
    let archive = machine.home.join("jiyu-aarch64-apple-darwin.tar.gz");
    std::fs::write(&archive, b"archive").unwrap();
    let missing = machine.home.join("none.sigstore.json");

    let ran = machine.jiyu(&[
        "verify-release",
        "v0.2.0",
        archive.to_str().unwrap(),
        missing.to_str().unwrap(),
    ]);

    assert_eq!(ran.code, Some(1), "{ran:?}");
    assert!(ran.stderr.contains("reading "), "{ran:?}");
    assert!(ran.stderr.contains("none.sigstore.json"), "{ran:?}");
}

#[test]
fn help_lists_every_visible_subcommand() {
    let machine = Machine::new();
    let ran = machine.jiyu(&["--help"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert!(ran.stdout.contains("Usage: jiyu <COMMAND>"), "{ran:?}");
    for command in jiyu::args::Cli::command().get_subcommands() {
        let listed = ran
            .stdout
            .lines()
            .any(|line| line.split_whitespace().next() == Some(command.get_name()));
        assert_eq!(
            listed,
            !command.is_hide_set(),
            "{} is listed exactly when it is not hidden:\n{ran:?}",
            command.get_name()
        );
    }
    assert!(machine.home_is_empty(), "help writes nothing");
}

#[test]
fn every_subcommand_answers_help_with_its_own_usage() {
    let machine = Machine::new();
    for path in subcommand_paths() {
        let mut args: Vec<&str> = path.iter().map(String::as_str).collect();
        args.push("--help");
        let ran = machine.jiyu(&args);
        assert_eq!(ran.code, Some(0), "jiyu {args:?}\n{ran:?}");
        assert!(
            ran.stdout.contains(&format!("Usage: jiyu {}", path.join(" "))),
            "jiyu {args:?}\n{ran:?}"
        );
    }
    assert!(machine.home_is_empty(), "help writes nothing");
}

#[test]
fn usage_errors_exit_two_and_touch_nothing() {
    let machine = Machine::new();
    let cases: &[(&[&str], &str)] = &[
        (&[], "Usage: jiyu <COMMAND>"),
        (&["nope"], "unrecognized subcommand 'nope'"),
        (&["--nope"], "unexpected argument '--nope'"),
        (&["ls", "--nope"], "unexpected argument '--nope'"),
        (&["ls", "--all", "--json"], "'--all' cannot be used with '--json'"),
        (&["open", "x"], "unexpected argument 'x'"),
        (&["watch", "x"], "unexpected argument 'x'"),
        (&["url", "x"], "unexpected argument 'x'"),
        (&["doctor", "--nope"], "unexpected argument '--nope'"),
        (&["doctor", "--yes"], "required arguments were not provided"),
        (
            &["doctor", "--fix", "--json"],
            "'--fix' cannot be used with '--json'",
        ),
        (&["init", "--nope"], "unexpected argument '--nope'"),
        (&["setup", "x"], "unexpected argument 'x'"),
        (&["register", "x"], "invalid value 'x'"),
        (&["register", "65536"], "invalid value '65536'"),
        (&["register", "0"], "invalid value '0'"),
        (&["unregister", "0"], "invalid value '0'"),
        (&["port", "--take", "0"], "invalid value '0'"),
        (&["register", "1", "2"], "unexpected argument '2'"),
        (
            &["register", "3000", "--json"],
            "the argument '[PORT]' cannot be used with '--json'",
        ),
        (&["unregister", "-1"], "unexpected argument '-1'"),
        (
            &["unregister", "3000", "--all"],
            "the argument '[PORT]' cannot be used with '--all'",
        ),
        (&["port", "--take"], "a value is required for '--take <PORT>'"),
        (&["port", "--take", "http"], "invalid value 'http'"),
        (&["browser", "a", "b"], "unexpected argument 'b'"),
        (&["cors", "x"], "unexpected argument 'x'"),
        (&["logs", "-n", "many"], "invalid value 'many'"),
        (&["uninstall", "--nope"], "unexpected argument '--nope'"),
        (&["self-update", "now"], "unexpected argument 'now'"),
        (&["trust", "--nope"], "unexpected argument '--nope'"),
        (&["untrust", "x"], "unexpected argument 'x'"),
        (&["ca-cert", "x"], "unexpected argument 'x'"),
        (
            &["ca-env", "--shell"],
            "a value is required for '--shell <SHELL>'",
        ),
        (&["ca-env", "--shell", "tcsh"], "invalid value 'tcsh'"),
        (&["hosts"], "Usage: jiyu hosts <COMMAND>"),
        (&["hosts", "nope"], "unrecognized subcommand 'nope'"),
        (&["daemon"], "Usage: jiyu daemon <COMMAND>"),
        (&["daemon", "nope"], "unrecognized subcommand 'nope'"),
        (&["daemon", "status", "x"], "unexpected argument 'x'"),
        (&["notification-permission", "x"], "unexpected argument 'x'"),
        (&["run"], "<COMMAND>..."),
    ];
    for (args, said) in cases {
        let ran = machine.jiyu(args);
        assert_eq!(ran.code, Some(2), "jiyu {args:?}\n{ran:?}");
        assert!(ran.stderr.contains(said), "jiyu {args:?} says {said:?}\n{ran:?}");
        assert!(ran.stdout.is_empty(), "jiyu {args:?}\n{ran:?}");
    }
    assert!(
        machine.home_is_empty(),
        "a command line that does not parse does nothing"
    );
}

#[test]
fn commands_that_ask_the_daemon_fail_and_name_its_socket_when_none_runs() {
    let machine = Machine::new();
    let socket = machine.socket().display().to_string();
    for args in [
        &["ls"][..],
        &["ls", "--json"],
        &["open"],
        &["watch"],
        &["port"],
        &["cors"],
    ] {
        let ran = machine.jiyu(args);
        assert_eq!(ran.code, Some(1), "jiyu {args:?}\n{ran:?}");
        assert!(ran.stdout.is_empty(), "jiyu {args:?}\n{ran:?}");
        assert!(ran.stderr.contains(&socket), "jiyu {args:?}\n{ran:?}");
        assert!(ran.stderr.contains("Run `jiyu init`"), "jiyu {args:?}\n{ran:?}");
        assert!(
            !ran.stderr.contains("jiyu doctor --fix"),
            "jiyu {args:?}\n{ran:?}"
        );
        assert!(ran.stderr.starts_with("error: "), "jiyu {args:?}\n{ran:?}");
        assert!(!ran.stderr.contains("Caused by"), "jiyu {args:?}\n{ran:?}");
        assert!(!ran.stderr.contains("os error"), "jiyu {args:?}\n{ran:?}");
    }

    let debugged = Ran::from(machine.command(&["ls"]).env("JIYU_DEBUG", "1").output().unwrap());
    assert!(debugged.stderr.starts_with("error: "), "{debugged:?}");
    assert!(
        debugged.stderr.contains("Caused by"),
        "JIYU_DEBUG shows the whole chain\n{debugged:?}"
    );

    for args in [&["url"][..], &["url", "--wait=600"]] {
        let started = std::time::Instant::now();
        let ran = machine.jiyu(args);
        assert_eq!(ran.code, Some(3), "jiyu {args:?}\n{ran:?}");
        assert!(
            started.elapsed() < DEADLINE,
            "jiyu {args:?} waited for a daemon that is not there"
        );
        assert!(ran.stdout.is_empty(), "jiyu {args:?}\n{ran:?}");
        assert!(ran.stderr.contains(&socket), "jiyu {args:?}\n{ran:?}");
        assert!(ran.stderr.contains("Run `jiyu init`"), "jiyu {args:?}\n{ran:?}");
        assert!(
            !ran.stderr.contains("jiyu doctor --fix"),
            "jiyu {args:?}\n{ran:?}"
        );
        assert!(ran.stderr.starts_with("error: "), "jiyu {args:?}\n{ran:?}");
        assert!(!ran.stderr.contains("Caused by"), "jiyu {args:?}\n{ran:?}");
    }

    let logs = machine.jiyu(&["logs"]);
    assert_eq!(logs.code, Some(1), "{logs:?}");
    assert!(logs.stderr.starts_with("error: "), "{logs:?}");
    assert!(
        logs.stderr.contains(
            &machine
                .home
                .join(".local/state/jiyu/daemon.log")
                .display()
                .to_string()
        ),
        "the log's path is named for whoever opens it by hand\n{logs:?}"
    );

    let browser = machine.jiyu(&["browser"]);
    assert_eq!(browser.code, Some(1), "{browser:?}");
    assert!(browser.stderr.starts_with("error: "), "{browser:?}");
    assert!(browser.stderr.contains("Run `jiyu init`"), "{browser:?}");
    assert!(logs.stderr.contains("Run `jiyu init`"), "{logs:?}");
}

#[test]
fn daemon_start_and_reload_refuse_without_the_login_agent() {
    let machine = Machine::new();
    let start = machine.jiyu(&["daemon", "start"]);
    assert_eq!(start.code, Some(1), "{start:?}");
    assert!(start.stderr.contains("jiyu init"), "{start:?}");

    let reload = machine.jiyu(&["daemon", "reload"]);
    assert_eq!(reload.code, Some(1), "{reload:?}");
    assert!(reload.stderr.contains("LaunchAgent"), "{reload:?}");
}

#[test]
fn notification_permission_refuses_outside_the_app_bundle() {
    let machine = Machine::new();
    let ran = machine.jiyu(&["notification-permission"]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    assert!(ran.stderr.contains("jiyu.app"), "{ran:?}");
    assert!(ran.stdout.is_empty(), "{ran:?}");
}

#[test]
fn ca_cert_prints_the_root_it_keeps_under_home() {
    let machine = Machine::new();
    let first = machine.jiyu(&["ca-cert"]);
    assert_eq!(first.code, Some(0), "{first:?}");
    assert!(
        first.stderr.is_empty(),
        "making the CA is not told in log lines\n{first:?}"
    );
    assert!(
        first.stdout.starts_with("-----BEGIN CERTIFICATE-----\n"),
        "{first:?}"
    );
    let kept = std::fs::read_to_string(machine.data().join("ca/root.pem")).unwrap();
    assert_eq!(first.stdout, kept);
    assert_eq!(
        machine.jiyu(&["ca-cert"]).stdout,
        kept,
        "the CA is made once and kept"
    );

    let lan = machine.jiyu(&["ca-cert", "--lan"]);
    assert_eq!(lan.code, Some(0), "{lan:?}");
    assert_eq!(
        lan.stdout,
        std::fs::read_to_string(machine.data().join("network-ca/root.pem")).unwrap()
    );
    assert_ne!(lan.stdout, kept, "the local network has a CA of its own");
}

#[test]
fn ca_env_prints_code_for_the_shell_asked_for() {
    let machine = Machine::new();
    let root = machine.data().join("ca/root.pem").display().to_string();

    let zsh = machine.jiyu(&["ca-env", "--shell", "zsh"]);
    assert_eq!(zsh.code, Some(0), "{zsh:?}");
    assert!(
        zsh.stdout
            .contains(&format!("export NODE_EXTRA_CA_CERTS='{root}'")),
        "{zsh:?}"
    );
    assert!(
        zsh.stdout
            .lines()
            .all(|line| line.starts_with("export ") || line.starts_with("unset ")),
        "only shell code goes to stdout, which is eval'ed\n{zsh:?}"
    );
    assert!(
        zsh.stderr.contains("SSL_CERT_FILE"),
        "what is left out outside a named directory is said on stderr\n{zsh:?}"
    );
    assert!(
        !zsh.stderr.contains("created the local CA") && !zsh.stderr.contains('\u{1b}'),
        "no log lines among what is said\n{zsh:?}"
    );

    let fish = machine.jiyu(&["ca-env", "--shell", "fish"]);
    assert_eq!(fish.code, Some(0), "{fish:?}");
    assert!(
        fish.stdout
            .contains(&format!("set -gx NODE_EXTRA_CA_CERTS '{root}'")),
        "{fish:?}"
    );
}

#[test]
fn run_execs_the_command_with_jiyus_variables() {
    let machine = Machine::new();
    let root = machine.data().join("ca/root.pem").display().to_string();

    let env = machine.jiyu(&["run", "--", "/usr/bin/env"]);
    assert_eq!(env.code, Some(0), "{env:?}");
    let vars: Vec<&str> = env.stdout.lines().collect();
    assert!(vars.contains(&"JIYU_RUN=1"), "{env:?}");
    assert!(
        vars.contains(&format!("NODE_EXTRA_CA_CERTS={root}").as_str()),
        "{env:?}"
    );
    assert!(
        !vars.iter().any(|v| v.starts_with("JIYU_URL=")),
        "no daemon, so no name\n{env:?}"
    );
    #[cfg(target_os = "macos")]
    assert!(env.stderr.contains("JIYU_URL"), "{env:?}");

    let failing = machine.jiyu(&["run", "--", "/bin/sh", "-c", "exit 7"]);
    assert_eq!(
        failing.code,
        Some(7),
        "the command's exit code is jiyu's\n{failing:?}"
    );

    let missing = machine.jiyu(&["run", "--", "/nonexistent/dev-server"]);
    assert_eq!(missing.code, Some(1), "{missing:?}");
    assert!(missing.stderr.contains("/nonexistent/dev-server"), "{missing:?}");
    assert!(
        missing
            .stderr
            .lines()
            .any(|line| line.starts_with("error: running /nonexistent")),
        "{missing:?}"
    );
    assert!(!missing.stderr.contains("os error"), "{missing:?}");
}

#[test]
fn trust_refuses_while_the_config_keeps_the_ca_out() {
    let machine = Machine::new();
    let config = machine.home.join(".config/jiyu/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, "trust = false\n").unwrap();

    for args in [&["trust"][..], &["trust", "--renew"]] {
        let ran = machine.jiyu(args);
        assert_eq!(ran.code, Some(1), "jiyu {args:?}\n{ran:?}");
        assert!(ran.stderr.contains("trust = false"), "jiyu {args:?}\n{ran:?}");
        assert!(
            ran.stderr.contains(&config.display().to_string()),
            "jiyu {args:?}\n{ran:?}"
        );
    }
    assert!(
        !machine.data().join("ca").exists(),
        "nothing was made for a trust that was refused"
    );
}

#[test]
fn setup_shows_the_project_config_and_leaves_approving_to_a_terminal() {
    let machine = Machine::new();
    let none = machine.jiyu(&["setup"]);
    assert_eq!(none.code, Some(0), "{none:?}");
    assert!(
        none.stdout.contains(&machine.shop.display().to_string()),
        "{none:?}"
    );

    std::fs::write(machine.shop.join("jiyu.toml"), "[services]\nweb = 5173\n").unwrap();
    let scripted = machine.jiyu(&["setup"]);
    assert_eq!(scripted.code, Some(1), "{scripted:?}");
    assert!(scripted.stdout.contains("    web = 5173"), "{scripted:?}");
    assert!(
        !machine.data().join("approvals.json").exists(),
        "nothing approved without a person at a terminal"
    );
}

#[test]
fn unregister_without_a_daemon_reads_the_ties_on_disk() {
    let machine = Machine::new();
    let listed = machine.jiyu(&["register"]);
    assert_eq!(listed.code, Some(0), "{listed:?}");
    assert!(listed.stdout.contains("jiyu register <port>"), "{listed:?}");
    let json = machine.jiyu(&["register", "--json"]);
    assert_eq!(json.code, Some(0), "{json:?}");
    let parsed: serde_json::Value = serde_json::from_str(&json.stdout).expect("JSON on stdout");
    assert_eq!(parsed, serde_json::json!({ "ports": [] }), "{json:?}");

    let port = machine.jiyu(&["unregister", "5173"]);
    assert_eq!(port.code, Some(1), "{port:?}");
    assert!(port.stderr.contains("5173"), "{port:?}");

    let here = machine.jiyu(&["unregister"]);
    assert_eq!(here.code, Some(1), "{here:?}");
    assert!(
        here.stderr.contains(&machine.shop.display().to_string()),
        "{here:?}"
    );

    let all = machine.jiyu(&["unregister", "--all"]);
    assert_eq!(all.code, Some(1), "{all:?}");
    assert!(
        all.stderr.contains(&machine.shop.display().to_string()),
        "{all:?}"
    );
}

#[test]
fn unregister_unties_the_port_of_this_directory_and_asks_which_of_several() {
    let machine = Machine::new();
    let elsewhere = machine.home.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let ties = |ports: &[(u16, &Path)]| {
        let mut tied = jiyu_core::ports::Ports::default();
        for (port, dir) in ports {
            tied.add(*port, dir.to_path_buf());
        }
        std::fs::create_dir_all(machine.data()).unwrap();
        std::fs::write(
            machine.data().join("registered-ports.json"),
            serde_json::to_string(&tied).unwrap(),
        )
        .unwrap();
    };
    let left = || {
        let listed = machine.jiyu(&["register", "--json"]);
        let listed: serde_json::Value = serde_json::from_str(&listed.stdout).expect("JSON on stdout");
        let ports = listed["ports"].as_array().unwrap().iter();
        ports.map(|tie| tie["port"].as_u64().unwrap()).collect::<Vec<_>>()
    };

    ties(&[(5173, &machine.shop), (6006, &elsewhere)]);
    let ran = machine.jiyu(&["unregister"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert!(ran.stdout.contains("Port 5173 is no longer tied to"), "{ran:?}");
    assert!(!ran.stdout.contains("6006"), "{ran:?}");
    assert_eq!(left(), [6006]);

    ties(&[(5173, &machine.shop), (5174, &machine.shop), (6006, &elsewhere)]);
    let asked = machine.jiyu(&["unregister"]);
    assert_eq!(asked.code, Some(1), "{asked:?}");
    assert!(asked.stderr.contains("5173, 5174"), "{asked:?}");
    assert_eq!(left(), [5173, 5174, 6006]);
    let all = machine.jiyu(&["unregister", "--all"]);
    assert_eq!(all.code, Some(0), "{all:?}");
    assert_eq!(left(), [6006]);
}

#[test]
fn hosts_add_without_a_daemon_writes_nothing() {
    let machine = Machine::new();
    let ran = machine.jiyu(&["hosts", "add"]);
    match ran.code {
        Some(0) => assert!(ran.stdout.contains("/etc/hosts"), "{ran:?}"),
        Some(1) => assert!(
            ran.stderr.contains(&machine.socket().display().to_string()),
            "{ran:?}"
        ),
        _ => panic!("{ran:?}"),
    }
}

#[cfg(target_os = "macos")]
#[test]
fn doctor_reports_on_a_machine_without_a_daemon() {
    let machine = Machine::new();
    let ran = machine.jiyu(&["doctor"]);
    assert_eq!(ran.code, Some(1), "nothing runs, which is a failure\n{ran:?}");
    let first = ran.stdout.lines().next().unwrap_or_default();
    assert!(first.contains("Run `jiyu init`"), "{ran:?}");
    assert!(ran.stdout.lines().any(|line| line.contains("Daemon")), "{ran:?}");
    assert!(!ran.stdout.contains("jiyu doctor --fix"), "{ran:?}");
    assert!(!ran.stdout.contains("add-trusted-cert"), "{ran:?}");
}

#[test]
fn a_reader_that_hangs_up_ends_the_command_without_a_panic() {
    use std::os::unix::process::ExitStatusExt as _;

    let machine = Machine::new();
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let output = machine
        .command(&["doctor"])
        .stdout(writer)
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("panicked"), "{stderr}");
    assert_eq!(output.status.signal(), Some(libc::SIGPIPE), "{stderr}");
}

#[test]
fn doctor_json_prints_every_line_and_exits_as_the_report_does() {
    let machine = Machine::new();
    let ran = machine.jiyu(&["doctor", "--json"]);
    assert_eq!(ran.code, Some(1), "nothing runs, which is a failure\n{ran:?}");
    let parsed: serde_json::Value = serde_json::from_str(&ran.stdout).expect("JSON on stdout");
    let findings = parsed["findings"].as_array().expect("a list of findings");
    let daemon = findings
        .iter()
        .find(|f| f["title"] == "Daemon")
        .unwrap_or_else(|| panic!("{ran:?}"));
    assert_eq!(daemon["state"], "broken", "{ran:?}");
    assert_eq!(daemon["fix"], "jiyu doctor --fix", "{ran:?}");
    for finding in findings {
        let keys: Vec<_> = finding.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys, ["detail", "fix", "state", "title"], "{finding}");
        assert!(
            ["ok", "broken", "declined", "unknown"].contains(&finding["state"].as_str().unwrap()),
            "{finding}"
        );
    }
}

#[test]
fn doctor_says_a_ca_turned_off_in_the_config_is_not_registered() {
    let machine = Machine::new();
    let trust = || {
        let ran = machine.jiyu(&["doctor", "--json"]);
        let parsed: serde_json::Value = serde_json::from_str(&ran.stdout).expect("JSON on stdout");
        let findings = parsed["findings"].as_array().expect("a list of findings").clone();
        let title = jiyu_core::health::Item::Trust.title();
        findings
            .into_iter()
            .find(|finding| finding["title"] == title)
            .unwrap_or_else(|| panic!("{ran:?}"))
    };
    let said = trust();
    assert_eq!(
        said["state"] == "declined",
        !jiyu_platform::trust::is_supported(),
        "{said}"
    );

    let config = machine.home.join(".config/jiyu");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("config.toml"), "trust = false\n").unwrap();
    let said = trust();
    assert_eq!(said["state"], "declined", "{said}");
    assert!(
        said["detail"].as_str().unwrap().contains("trust = false"),
        "{said}"
    );
}

#[test]
fn doctor_starts_from_init_only_on_a_machine_never_set_up() {
    let machine = Machine::new();
    let doctor = machine.jiyu(&["doctor"]);
    assert!(doctor.stdout.starts_with(jiyu::silence::NOT_SET_UP), "{doctor:?}");

    std::fs::create_dir_all(machine.data()).unwrap();
    std::fs::write(
        machine.data().join("choices.json"),
        r#"{"declined":["autostart"]}"#,
    )
    .unwrap();
    let doctor = machine.jiyu(&["doctor"]);
    assert!(!doctor.stdout.contains(jiyu::silence::NOT_SET_UP), "{doctor:?}");
}

#[cfg(target_os = "macos")]
#[test]
fn a_machine_that_declined_start_at_login_is_sent_to_doctor_fix() {
    let machine = Machine::new();
    std::fs::create_dir_all(machine.data()).unwrap();
    std::fs::write(
        machine.data().join("choices.json"),
        r#"{"declined":["autostart","standard-ports"]}"#,
    )
    .unwrap();

    let ls = machine.jiyu(&["ls"]);
    assert_eq!(ls.code, Some(1), "{ls:?}");
    assert!(ls.stderr.contains("turned down starting jiyu at login"), "{ls:?}");
    assert!(ls.stderr.contains("no ports 80 and 443"), "{ls:?}");
    assert!(ls.stderr.contains("jiyu doctor --fix"), "{ls:?}");

    let doctor = machine.jiyu(&["doctor"]);
    assert!(!doctor.stdout.contains("Run `jiyu init`"), "{doctor:?}");
    assert!(doctor.stdout.contains("jiyu doctor --fix"), "{doctor:?}");
    let at = |title: &str| doctor.stdout.find(title).unwrap_or_else(|| panic!("{doctor:?}"));
    assert!(at("Daemon") < at("Clients"), "{doctor:?}");
    assert!(at("Clients") < at("Config"), "{doctor:?}");
    assert!(!doctor.stderr.contains("asking"), "{doctor:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn ls_url_and_open_answer_from_the_daemon() {
    let machine = Machine::new();
    let daemon = Daemon::start(&machine).await;

    let empty = machine.jiyu_async(&["ls"]).await;
    assert_eq!(empty.code, Some(0), "{empty:?}");
    assert!(!empty.stdout.contains("https://"), "{empty:?}");
    for args in [&["url"][..], &["url", "--wait=1"]] {
        let url = machine.jiyu_async(args).await;
        assert_eq!(url.code, Some(4), "jiyu {args:?}\n{url:?}");
        assert!(url.stdout.is_empty(), "jiyu {args:?}\n{url:?}");
    }
    let open = machine.jiyu_async(&["open"]).await;
    assert_eq!(open.code, Some(1), "nothing to open\n{open:?}");
    assert!(open.stdout.is_empty(), "{open:?}");

    let (waited, ()) = tokio::join!(machine.jiyu_async(&["url", "--wait", "8"]), async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        daemon.up(&machine.shop, 5173).await;
    });
    assert_eq!(waited.code, Some(0), "{waited:?}");
    assert_eq!(waited.stdout, "https://shop.localhost\n", "{waited:?}");
    let ls = machine.jiyu_async(&["ls"]).await;
    assert_eq!(ls.code, Some(0), "{ls:?}");
    let row = ls
        .stdout
        .lines()
        .find(|line| line.starts_with("https://shop.localhost"))
        .unwrap_or_else(|| panic!("{ls:?}"));
    assert!(row.contains("port 5173"), "{ls:?}");

    let json = machine.jiyu_async(&["ls", "--json"]).await;
    assert_eq!(json.code, Some(0), "{json:?}");
    let servers: jiyu_api::Servers = serde_json::from_str(&json.stdout).unwrap();
    assert_eq!(servers.running.len(), 1);
    assert_eq!(servers.running[0].url, "https://shop.localhost");
    assert_eq!(servers.running[0].port, 5173);

    for args in [&["url"][..], &["url", "--all"]] {
        let url = machine.jiyu_async(args).await;
        assert_eq!(url.code, Some(0), "jiyu {args:?}\n{url:?}");
        assert_eq!(url.stdout, "https://shop.localhost\n", "jiyu {args:?}");
    }

    daemon.failing(Item::StandardPorts).await;
    let url = machine.jiyu_async(&["url", "--wait"]).await;
    assert_eq!(
        url.code,
        Some(3),
        "a URL that reaches nothing is not handed out\n{url:?}"
    );
    assert!(url.stdout.is_empty(), "{url:?}");
    assert!(url.stderr.contains(Item::StandardPorts.name()), "{url:?}");
    let open = machine.jiyu_async(&["open"]).await;
    assert_eq!(open.code, Some(1), "{open:?}");
    assert!(open.stdout.is_empty(), "{open:?}");
    let ls = machine.jiyu_async(&["ls"]).await;
    assert_eq!(ls.code, Some(0), "{ls:?}");
    assert!(!ls.stdout.contains("https://shop.localhost"), "{ls:?}");

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn open_lists_several_urls_and_opens_none_without_a_terminal_to_choose_in() {
    let machine = Machine::new();
    std::fs::create_dir_all(machine.shop.join(".git")).unwrap();
    std::fs::write(machine.shop.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    let daemon = Daemon::start(&machine).await;
    for (dir, port) in [("api", 5173), ("web", 5174)] {
        let dir = machine.shop.join(dir);
        std::fs::create_dir_all(&dir).unwrap();
        daemon.up(&dir, port).await;
    }

    let open = machine.jiyu_async(&["open"]).await;
    assert_eq!(open.code, Some(1), "{open:?}");
    assert!(open.stdout.is_empty(), "{open:?}");
    let listed = |line: &str| open.stderr.lines().any(|said| said.trim() == line);
    assert!(listed("1. https://api.main.shop.localhost"), "{open:?}");
    assert!(listed("2. https://web.main.shop.localhost"), "{open:?}");
    assert!(open.stderr.contains("Run this in a terminal"), "{open:?}");
    assert!(!open.stderr.contains("Open which?"), "{open:?}");

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn register_and_unregister_tie_ports_through_the_daemon() {
    let machine = Machine::new();
    let daemon = Daemon::start(&machine).await;
    daemon.up(&machine.shop, 5173).await;

    let tied = machine.jiyu_async(&["register", "5173"]).await;
    assert_eq!(tied.code, Some(0), "{tied:?}");
    assert!(
        tied.stdout.contains(&machine.shop.display().to_string()),
        "{tied:?}"
    );
    assert!(
        tied.stdout.lines().any(|line| line == "https://shop.localhost"),
        "the URL is printed as soon as the daemon has it\n{tied:?}"
    );
    let ports = jiyu::client::ports(&machine.socket()).await.unwrap();
    assert_eq!(ports.len(), 1);
    assert_eq!(ports[0].port, 5173);
    assert_eq!(ports[0].dir, machine.shop);

    let listed = machine.jiyu_async(&["register"]).await;
    assert_eq!(listed.code, Some(0), "{listed:?}");
    assert!(
        listed
            .stdout
            .contains(&format!("5173\t{}", machine.shop.display())),
        "{listed:?}"
    );
    let json = machine.jiyu_async(&["register", "--json"]).await;
    assert_eq!(json.code, Some(0), "{json:?}");
    let parsed: serde_json::Value = serde_json::from_str(&json.stdout).expect("JSON on stdout");
    assert_eq!(
        parsed,
        serde_json::json!({ "ports": [{ "port": 5173, "dir": machine.shop }] }),
        "{json:?}"
    );

    let untied = machine.jiyu_async(&["unregister"]).await;
    assert_eq!(untied.code, Some(0), "{untied:?}");
    assert!(untied.stdout.contains("5173"), "{untied:?}");
    assert!(jiyu::client::ports(&machine.socket()).await.unwrap().is_empty());
    assert!(
        !machine.data().join("registered-ports.json").exists(),
        "the daemon keeps the ties, not the CLI"
    );

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn port_cors_and_browser_answer_from_a_daemon_started_by_hand() {
    let machine = Machine::new();
    let daemon = Daemon::start(&machine).await;

    let port = machine.jiyu_async(&["port"]).await;
    assert_eq!(port.code, Some(0), "{port:?}");
    assert!(!port.stdout.is_empty(), "{port:?}");

    let cors = machine.jiyu_async(&["cors"]).await;
    assert_eq!(cors.code, Some(0), "{cors:?}");

    let browser = machine.jiyu_async(&["browser"]).await;
    assert_eq!(browser.code, Some(1), "no proxy port, so no browser\n{browser:?}");
    assert!(browser.stderr.contains("jiyu doctor"), "{browser:?}");

    let logs = machine.jiyu_async(&["logs"]).await;
    assert_eq!(
        logs.code,
        Some(1),
        "a daemon started by hand keeps no log file\n{logs:?}"
    );
    assert!(logs.stdout.is_empty(), "{logs:?}");

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn logs_prints_the_end_of_the_daemons_log() {
    let machine = Machine::new();
    let log = machine.home.join("daemon.log");
    std::fs::write(&log, "first\n\u{1b}[33msecond\u{1b}[0m\nthird\n").unwrap();
    let daemon = Daemon::start_with(
        &machine,
        Own {
            log: Some(log),
            ..Own::default()
        },
    )
    .await;

    let all = machine.jiyu_async(&["logs"]).await;
    assert_eq!(all.code, Some(0), "{all:?}");
    assert_eq!(all.stdout, "first\nsecond\nthird\n");

    let two = machine.jiyu_async(&["logs", "-n", "2"]).await;
    assert_eq!(two.code, Some(0), "{two:?}");
    assert_eq!(two.stdout, "second\nthird\n");

    daemon.stop().await;
}

#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread")]
async fn run_hands_the_command_the_url_the_daemon_holds_for_it() {
    let machine = Machine::new();
    let daemon = Daemon::start(&machine).await;

    let env = machine.jiyu_async(&["run", "--", "/usr/bin/env"]).await;
    assert_eq!(env.code, Some(0), "{env:?}");
    assert!(
        env.stdout
            .lines()
            .any(|line| line == "JIYU_URL=https://shop.localhost"),
        "{env:?}"
    );

    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn watch_lists_then_follows_what_the_daemon_assigns() {
    let machine = Machine::new();
    let daemon = Daemon::start(&machine).await;
    let listening = daemon.handles.events.receiver_count();

    let mut child = tokio::process::Command::from(machine.command(&["watch"]))
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();

    tokio::time::timeout(DEADLINE, async {
        while daemon.handles.events.receiver_count() == listening {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("jiyu watch subscribes to the events");
    daemon.up(&machine.shop, 5173).await;

    let seen = tokio::time::timeout(DEADLINE, async {
        let mut seen = Vec::new();
        while let Some(line) = lines.next_line().await.unwrap() {
            let done = line.contains("https://shop.localhost");
            seen.push(line);
            if done {
                break;
            }
        }
        seen
    })
    .await
    .expect("the new URL is printed");
    assert!(
        seen.last()
            .is_some_and(|line| line.starts_with("[1] + https://shop.localhost")),
        "{seen:?}"
    );

    child.kill().await.unwrap();
    daemon.stop().await;
}

#[test]
fn help_says_where_to_start() {
    let machine = Machine::new();
    let ran = machine.jiyu(&["--help"]);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    let start = ran
        .stdout
        .find("Getting started")
        .expect("a getting-started note");
    assert!(ran.stdout[start..].contains("jiyu init"), "{ran:?}");
    assert!(ran.stdout[start..].contains("jiyu doctor"), "{ran:?}");

    let daemon = machine.jiyu(&["daemon", "--help"]);
    assert_eq!(daemon.code, Some(0), "{daemon:?}");
    assert!(daemon.stdout.contains("jiyu doctor"), "{daemon:?}");
    assert!(machine.home_is_empty(), "help writes nothing");
}

#[test]
fn daemon_status_fails_and_says_how_to_start_when_none_runs() {
    let machine = Machine::new();
    let ran = machine.jiyu(&["daemon", "status"]);
    assert_eq!(ran.code, Some(1), "{ran:?}");
    assert!(ran.stdout.contains("not running"), "{ran:?}");
    assert!(ran.stdout.contains("jiyu init"), "{ran:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn daemon_status_names_a_running_daemon() {
    let machine = Machine::new();
    let daemon = Daemon::start(&machine).await;

    let ran = machine.jiyu_async(&["daemon", "status"]).await;
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert!(ran.stdout.contains("is running, started by hand"), "{ran:?}");
    assert!(
        ran.stdout.contains(&format!("pid {}", std::process::id())),
        "{ran:?}"
    );
    assert!(
        ran.stdout
            .contains(&format!("jiyu {}", env!("CARGO_PKG_VERSION"))),
        "{ran:?}"
    );

    daemon.stop().await;
}

const STAYS_UP: Duration = Duration::from_secs(5);

struct Spawned {
    child: Child,
    log: PathBuf,
}

impl Spawned {
    fn start(machine: &Machine) -> Self {
        let config = machine.home.join(".config/jiyu");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(config.join("config.toml"), "[ports]\nhttp = 0\nhttps = 0\n").unwrap();
        let log = machine.home.join("daemon.stderr");
        let child = machine
            .command(&["daemon", "run"])
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log).unwrap())
            .spawn()
            .unwrap();
        Self { child, log }
    }

    fn exited(&mut self) -> Option<ExitStatus> {
        self.child.try_wait().unwrap()
    }

    fn log(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap_or_default()
    }

    async fn answering(&mut self, machine: &Machine) -> jiyu_api::Status {
        let started = Instant::now();
        loop {
            if let Some(exit) = self.exited() {
                panic!("the daemon exited during its start ({exit})\n{}", self.log());
            }
            let socket = machine.socket();
            let asked = tokio::time::timeout(Duration::from_secs(5), jiyu::client::status(&socket));
            if let Ok(Ok(status)) = asked.await {
                return status;
            }
            assert!(
                started.elapsed() < DEADLINE,
                "the control socket answered within {DEADLINE:?}\n{}",
                self.log()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn terminate(&mut self) -> ExitStatus {
        let sent = Command::new("kill")
            .args(["-TERM", &self.child.id().to_string()])
            .status()
            .unwrap();
        assert!(sent.success(), "kill -TERM {}", self.child.id());
        let started = Instant::now();
        loop {
            if let Some(exit) = self.exited() {
                return exit;
            }
            assert!(
                started.elapsed() < DEADLINE,
                "the daemon stopped within {DEADLINE:?} of SIGTERM\n{}",
                self.log()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

impl Drop for Spawned {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_daemon_binary_stays_up_answers_and_stops_on_sigterm() {
    let _one_daemon_at_a_time = DAEMON.lock().await;
    let machine = Machine::new();
    let browser_port = jiyu::browser::PORT;
    let intercepting = std::net::TcpListener::bind(("127.0.0.1", browser_port)).is_ok();
    assert!(
        intercepting || std::env::var_os("CI").is_none(),
        "port {browser_port} is free on CI, so the interception is part of the check"
    );
    let mut daemon = Spawned::start(&machine);

    let status = daemon.answering(&machine).await;
    assert_eq!(status.pid, Some(daemon.child.id()), "{}", daemon.log());
    if intercepting {
        let started = Instant::now();
        while daemon.answering(&machine).await.browser_proxy.is_none() {
            assert!(
                started.elapsed() < DEADLINE,
                "the daemon took port {browser_port} within {DEADLINE:?}\n{}",
                daemon.log()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    tokio::time::sleep(STAYS_UP).await;
    if let Some(exit) = daemon.exited() {
        panic!(
            "the daemon was still running {STAYS_UP:?} after it answered, but exited ({exit})\n{}",
            daemon.log()
        );
    }
    let status = daemon.answering(&machine).await;
    if intercepting {
        assert_eq!(
            status.browser_proxy,
            Some(format!("127.0.0.1:{browser_port}")),
            "{}",
            daemon.log()
        );
    }
    let said = machine.jiyu_async(&["daemon", "status"]).await;
    assert_eq!(said.code, Some(0), "{said:?}\n{}", daemon.log());
    assert!(said.stdout.contains("started by hand"), "{said:?}");
    assert!(
        said.stdout.contains(&format!("pid {}", daemon.child.id())),
        "{said:?}"
    );
    let ls = machine.jiyu_async(&["ls"]).await;
    assert_eq!(ls.code, Some(0), "{ls:?}\n{}", daemon.log());

    let exit = daemon.terminate().await;
    assert!(
        exit.success(),
        "SIGTERM ends the daemon with zero ({exit})\n{}",
        daemon.log()
    );
}

#[cfg(target_os = "linux")]
#[test]
fn uninstall_without_systemctl_still_removes_the_unit_and_the_copy() {
    let root = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(root.path()).unwrap();
    let (home, nobin) = (base.join("h"), base.join("nobin"));
    std::fs::create_dir_all(&nobin).unwrap();
    let unit = home.join(".config/systemd/user/jiyu.service");
    let copy = home.join(".local/share/jiyu/bin/jiyu");
    std::fs::create_dir_all(unit.parent().unwrap()).unwrap();
    std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
    std::fs::write(&unit, "[Service]\nExecStart=/x daemon run\n").unwrap();
    std::fs::write(&copy, b"binary").unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_jiyu"))
        .args(["uninstall", "--yes"])
        .current_dir(&base)
        .env_clear()
        .env("HOME", &home)
        .env("PATH", &nobin)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}{said}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!unit.exists(), "the unit is removed: {said}");
    assert!(
        !copy.exists(),
        "the copy that may bind ports 80 and 443 is removed: {said}"
    );
    assert!(
        said.contains("systemctl"),
        "the step that could not run is said: {said}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn uninstall_with_nobody_to_ask_keeps_the_settings() {
    let root = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(root.path()).unwrap();
    let (home, nobin) = (base.join("h"), base.join("nobin"));
    std::fs::create_dir_all(&nobin).unwrap();
    let uninstall = || {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_jiyu"))
            .args(["uninstall", "--yes"])
            .current_dir(&base)
            .env_clear()
            .env("HOME", &home)
            .env("PATH", &nobin)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let said = uninstall();
    assert!(!said.contains("your settings"), "there are none: {said}");

    let settings = home.join(".config/jiyu/config.toml");
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    std::fs::write(&settings, "").unwrap();
    let said = uninstall();
    assert!(said.contains("Kept your settings"), "{said}");
    assert!(settings.exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn daemons_refused_as_already_running_are_not_counted_as_crashes() {
    let _one_daemon_at_a_time = DAEMON.lock().await;
    let machine = Machine::new();
    let mut first = Spawned::start(&machine);
    first.answering(&machine).await;
    for _ in 0..3 {
        let refused = machine.jiyu_async(&["daemon", "run"]).await;
        assert_eq!(refused.code, Some(1), "{refused:?}");
        assert!(refused.stderr.contains("already running"), "{refused:?}");
    }
    first.terminate().await;

    let mut second = Spawned::start(&machine);
    second.answering(&machine).await;
    second.terminate().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_daemon_told_to_stop_while_it_starts_stops_cleanly() {
    let _one_daemon_at_a_time = DAEMON.lock().await;
    let machine = Machine::new();
    let mut daemon = Spawned::start(&machine);
    let started = Instant::now();
    while daemon.log().is_empty() {
        assert!(started.elapsed() < DEADLINE, "the daemon wrote its first line");
        tokio::time::sleep(Duration::from_millis(1)).await;
    }

    let exit = daemon.terminate().await;
    assert!(exit.success(), "{exit}\n{}", daemon.log());
    assert!(!machine.socket().exists(), "{}", daemon.log());
}

#[tokio::test(flavor = "multi_thread")]
async fn daemons_stopped_on_purpose_are_not_counted_as_crashes() {
    let _one_daemon_at_a_time = DAEMON.lock().await;
    let machine = Machine::new();
    for _ in 0..3 {
        let mut daemon = Spawned::start(&machine);
        daemon.answering(&machine).await;
        let exit = daemon.terminate().await;
        assert!(exit.success(), "{exit}\n{}", daemon.log());
        assert!(!daemon.log().contains("jiyu crashed"), "{}", daemon.log());
    }
}
