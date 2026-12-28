use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use std::sync::Arc;

use jiyu::client;
use jiyu::daemon::{Api, ControlServer};
use jiyu_api::{API_VERSION, Event, ExcludedServer, Servers, Streamed};
use jiyu_core::registry::Registry;
use jiyu_core::table::Table;
use tokio::sync::{broadcast, oneshot, watch};
use tokio::task::JoinHandle;

struct Running {
    stop: oneshot::Sender<()>,
    task: JoinHandle<anyhow::Result<()>>,
}

impl Running {
    async fn start(path: &Path) -> Self {
        Self::start_with(path, Api::empty()).await
    }

    async fn start_with(path: &Path, api: Api) -> Self {
        let server = ControlServer::bind(path).await.unwrap();
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(server.serve(api, async {
            let _ = stopped.await;
        }));
        Self { stop, task }
    }

    async fn stop(self) {
        self.stop.send(()).unwrap();
        self.task.await.unwrap().unwrap();
    }
}

fn socket_in(dir: &tempfile::TempDir) -> PathBuf {
    dir.path().join("run").join("jiyu.sock")
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[tokio::test]
async fn answers_status_with_its_versions() {
    let dir = tempfile::tempdir().unwrap();
    let path = socket_in(&dir);
    let daemon = Running::start(&path).await;

    let status = client::status(&path).await.unwrap();
    assert_eq!(status.api_version, API_VERSION);
    assert_eq!(status.daemon_version, env!("CARGO_PKG_VERSION"));

    daemon.stop().await;
}

#[tokio::test]
async fn answers_an_unknown_path_and_a_wrong_method() {
    use http_body_util::Empty;
    use hyper::body::Bytes;
    use hyper::{Method, Request, StatusCode};

    let dir = tempfile::tempdir().unwrap();
    let path = socket_in(&dir);
    let daemon = Running::start(&path).await;

    let send = async |method: Method, target: &str| {
        let stream = tokio::net::UnixStream::connect(&path).await.unwrap();
        let (mut sender, conn) = hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(stream))
            .await
            .unwrap();
        tokio::spawn(conn);
        let request = Request::builder()
            .method(method)
            .uri(format!("http://localhost{target}"))
            .header("host", "localhost")
            .body(Empty::<Bytes>::new())
            .unwrap();
        sender.send_request(request).await.unwrap().status()
    };

    assert_eq!(send(Method::GET, "/v1/status").await, StatusCode::OK);
    assert_eq!(send(Method::GET, "/v1/nope").await, StatusCode::NOT_FOUND);
    assert_eq!(
        send(Method::POST, "/v1/status").await,
        StatusCode::METHOD_NOT_ALLOWED
    );

    let routes = [
        (jiyu_api::STATUS_PATH, &[Method::GET][..]),
        (jiyu_api::SERVERS_PATH, &[Method::GET]),
        (jiyu_api::PORTS_PATH, &[Method::GET, Method::POST]),
        (jiyu_api::EVENTS_PATH, &[Method::GET]),
        (jiyu_api::LOG_PATH, &[Method::GET]),
        (jiyu_api::LOG_FOLLOW_PATH, &[Method::GET]),
        (jiyu_api::CHOICES_PATH, &[Method::POST]),
        (jiyu_api::RESERVE_PATH, &[Method::POST]),
        (jiyu_api::APPROVALS_PATH, &[Method::GET, Method::POST]),
        (jiyu_api::CORS_PATH, &[Method::GET]),
        (jiyu_api::TAKE_PATH, &[Method::POST]),
    ];
    for (target, allowed) in routes {
        for method in [
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::DELETE,
            Method::PATCH,
        ] {
            if allowed.contains(&method) {
                continue;
            }
            assert_eq!(
                send(method.clone(), target).await,
                StatusCode::METHOD_NOT_ALLOWED,
                "{method} {target}"
            );
        }
    }

    daemon.stop().await;
}

#[tokio::test]
async fn ties_are_made_and_undone_through_the_daemon() {
    use jiyu_api::PortChange;

    let dir = tempfile::tempdir().unwrap();
    let path = socket_in(&dir);
    let handles =
        jiyu::daemon::state::spawn(Registry::new(Table::new()), jiyu_core::health::Health::default());
    let daemon = Running::start_with(
        &path,
        Api {
            servers: handles.view.clone(),
            events: handles.events.clone(),
            ports: handles.tied_ports.clone(),
            approvals: handles.approvals.clone(),
            configs: jiyu::daemon::projects::unread(),
            core: handles.tx.clone(),
            rejections: Arc::default(),
            refusals: Arc::default(),
            own: jiyu::daemon::Own::default(),
        },
    )
    .await;

    assert!(client::ports(&path).await.unwrap().is_empty());

    let tied = client::tie_ports(
        &path,
        &PortChange::Tie {
            port: 5173,
            dir: "/src/shop".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(tied.len(), 1);
    assert_eq!(tied[0].port, 5173);
    assert_eq!(handles.tied_ports.borrow().ports.len(), 1);
    // And reading them back over the API says the same, which is what
    // `jiyu register` with no port prints.
    let listed = client::ports(&path).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].port, 5173);
    assert_eq!(listed[0].dir, std::path::Path::new("/src/shop"));

    let left = client::tie_ports(&path, &PortChange::Untie { port: 5173 })
        .await
        .unwrap();
    assert!(left.is_empty());
    assert!(client::ports(&path).await.unwrap().is_empty());

    daemon.stop().await;
}

#[tokio::test]
async fn holds_a_name_for_a_run_that_has_not_started_its_dev_server() {
    let dir = tempfile::tempdir().unwrap();
    let path = socket_in(&dir);
    let handles =
        jiyu::daemon::state::spawn(Registry::new(Table::new()), jiyu_core::health::Health::default());
    let daemon = Running::start_with(
        &path,
        Api {
            servers: handles.view.clone(),
            events: handles.events.clone(),
            ports: handles.tied_ports.clone(),
            approvals: handles.approvals.clone(),
            configs: jiyu::daemon::projects::unread(),
            core: handles.tx.clone(),
            rejections: Arc::default(),
            refusals: Arc::default(),
            own: jiyu::daemon::Own::default(),
        },
    )
    .await;

    let project = dir.path().join("laravel");
    std::fs::create_dir_all(&project).unwrap();
    let asked = jiyu_api::Reserve {
        process: jiyu_core::table::Process {
            pid: 8100,
            started_at: 1_789_000_000_000_000,
        },
        dir: project,
        command: "pnpm dev".to_owned(),
    };
    let reserved = client::reserve(&path, &asked).await.unwrap();
    assert_eq!(reserved.host, "laravel.localhost");
    assert_eq!(reserved.url, "https://laravel.localhost");

    // The URL the run was given exists before anything listens on it, and
    // the list says so: it leads to the guide page rather than to nothing,
    // and a name `jiyu ls --all` denied would be one the user is holding.
    let servers = client::servers(&path).await.unwrap();
    assert!(servers.running.is_empty());
    let stopped: Vec<&str> = servers.stopped.iter().map(|name| name.url.as_str()).collect();
    assert_eq!(stopped, [reserved.url]);

    // It is this daemon's promise to one process, so it is not among the
    // rows kept on disk for the next one.
    assert!(handles.records.borrow().is_empty());

    daemon.stop().await;
}

#[tokio::test]
async fn a_run_is_told_why_no_name_was_held_for_it() {
    use jiyu_core::health::{Check, Health, Item};

    let dir = tempfile::tempdir().unwrap();
    let path = socket_in(&dir);
    let mut health = Health::default();
    health.report(
        Item::StandardPorts,
        Check::Failing {
            cause: "443 is taken".into(),
        },
    );
    let handles = jiyu::daemon::state::spawn(Registry::new(Table::new()), health);
    let daemon = Running::start_with(
        &path,
        Api {
            servers: handles.view.clone(),
            events: handles.events.clone(),
            ports: handles.tied_ports.clone(),
            approvals: handles.approvals.clone(),
            configs: jiyu::daemon::projects::unread(),
            core: handles.tx.clone(),
            rejections: Arc::default(),
            refusals: Arc::default(),
            own: jiyu::daemon::Own::default(),
        },
    )
    .await;

    let asked = jiyu_api::Reserve {
        process: jiyu_core::table::Process {
            pid: 8100,
            started_at: 1_789_000_000_000_000,
        },
        dir: dir.path().to_path_buf(),
        command: "pnpm dev".to_owned(),
    };
    let refused = client::reserve(&path, &asked).await.unwrap_err();
    assert_eq!(refused.to_string(), "jiyu does not have ports 80 and 443");
    let servers = client::servers(&path).await.unwrap();
    assert!(servers.running.is_empty() && servers.stopped.is_empty());

    daemon.stop().await;
}

#[tokio::test]
async fn a_part_turned_down_is_told_to_the_running_daemon() {
    use jiyu_core::health::Item;

    let dir = tempfile::tempdir().unwrap();
    let path = socket_in(&dir);
    let handles =
        jiyu::daemon::state::spawn(Registry::new(Table::new()), jiyu_core::health::Health::default());
    let mut choices = handles.choices.clone();
    let daemon = Running::start_with(
        &path,
        Api {
            servers: handles.view.clone(),
            events: handles.events.clone(),
            ports: handles.tied_ports.clone(),
            approvals: handles.approvals.clone(),
            configs: jiyu::daemon::projects::unread(),
            core: handles.tx.clone(),
            rejections: Arc::default(),
            refusals: Arc::default(),
            own: jiyu::daemon::Own::default(),
        },
    )
    .await;

    client::set_choices(
        &path,
        &jiyu_api::ChoiceChange {
            items: vec![Item::Notifications],
            declined: true,
        },
    )
    .await
    .unwrap();

    choices.changed().await.unwrap();
    assert!(choices.borrow().contains(&Item::Notifications));

    daemon.stop().await;
}

#[tokio::test]
async fn keeps_the_socket_private_to_its_owner() {
    let dir = tempfile::tempdir().unwrap();
    let path = socket_in(&dir);
    let daemon = Running::start(&path).await;

    assert_eq!(mode(path.parent().unwrap()), 0o700);
    assert_eq!(mode(&path), 0o600);

    daemon.stop().await;
}

#[tokio::test]
async fn removes_the_socket_on_shutdown() {
    let dir = tempfile::tempdir().unwrap();
    let path = socket_in(&dir);
    Running::start(&path).await.stop().await;

    assert!(!path.exists());
}

#[tokio::test]
async fn replaces_a_socket_left_by_a_dead_daemon() {
    let dir = tempfile::tempdir().unwrap();
    let path = socket_in(&dir);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
    assert!(path.exists());

    let daemon = Running::start(&path).await;
    assert!(client::status(&path).await.is_ok());

    daemon.stop().await;
}

#[tokio::test]
async fn refuses_to_start_while_another_daemon_answers() {
    let dir = tempfile::tempdir().unwrap();
    let path = socket_in(&dir);
    let daemon = Running::start(&path).await;

    let err = ControlServer::bind(&path)
        .await
        .err()
        .expect("second bind must fail");
    assert!(err.to_string().contains("already running"), "{err}");
    assert!(client::status(&path).await.is_ok());

    daemon.stop().await;
}

/// Two daemons that both found a stale socket both went on to remove it
/// and bind. The order that lost one: the first bound, then the second
/// removed the socket the first had just made. Taken here a step at a
/// time, because the real window is a few microseconds wide.
#[tokio::test]
async fn a_second_daemon_stops_even_where_the_first_ones_socket_was_removed() {
    let dir = tempfile::tempdir().unwrap();
    let path = socket_in(&dir);
    let first = ControlServer::bind(&path).await.unwrap();
    std::fs::remove_file(&path).unwrap();

    let err = ControlServer::bind(&path)
        .await
        .err()
        .expect("the first daemon still owns the path");
    assert!(err.to_string().contains("already running"), "{err}");
    drop(first);
}

#[tokio::test]
async fn serves_the_latest_view_of_servers() {
    let dir = tempfile::tempdir().unwrap();
    let path = socket_in(&dir);
    let (tx, servers) = watch::channel(Arc::new(Servers::default()));
    let daemon = Running::start_with(
        &path,
        Api {
            servers,
            ..Api::empty()
        },
    )
    .await;

    assert_eq!(client::servers(&path).await.unwrap(), Servers::default());

    let view = Servers {
        excluded: vec![ExcludedServer {
            pid: 9,
            port: 5432,
            process_name: "postgres".into(),
            reason: "known non-HTTP service (postgres)".into(),
            whose: jiyu_api::Whose::System,
        }],
        ..Servers::default()
    };
    tx.send_replace(Arc::new(view.clone()));
    assert_eq!(client::servers(&path).await.unwrap(), view);

    daemon.stop().await;
}

#[tokio::test]
async fn a_host_check_rejection_rides_along_with_its_dev_server() {
    use jiyu_proxy::compat;

    let dir = tempfile::tempdir().unwrap();
    let path = socket_in(&dir);
    let rejection = compat::detect(
        403,
        b"Blocked request. This host is not allowed. Add it to `server.allowedHosts`.",
    )
    .expect("a Vite rejection");
    let rejections = Arc::new(compat::Rejections::default());
    let host = "main.shop.localhost".to_owned();
    rejections.note(
        &host,
        compat::Turned { rejection, pid: 7 },
        std::slice::from_ref(&host),
    );

    let view = Servers {
        running: vec![running_server(&host, 7)],
        ..Servers::default()
    };
    let (tx, servers) = watch::channel(Arc::new(view));
    let api = Api {
        servers,
        rejections: Arc::clone(&rejections),
        ..Api::empty()
    };
    let daemon = Running::start_with(&path, api).await;

    let listed = client::servers(&path).await.unwrap();
    let check = listed.running[0]
        .rejected
        .as_ref()
        .expect("the rejection is beside the server");
    assert_eq!(check.framework, "Vite");
    assert!(check.file.starts_with("vite.config.ts"));
    assert!(check.diff.contains("allowedHosts"));

    // The dev server was started again, so the process that rejected is
    // gone and nothing it answered is held against the new one.
    tx.send_replace(Arc::new(Servers {
        running: vec![running_server(&host, 8)],
        ..Servers::default()
    }));
    let listed = client::servers(&path).await.unwrap();
    assert!(listed.running[0].rejected.is_none());

    daemon.stop().await;
}

#[tokio::test]
async fn a_refused_websocket_rides_along_with_its_dev_server() {
    use jiyu_proxy::compat;

    let dir = tempfile::tempdir().unwrap();
    let path = socket_in(&dir);
    let refusals = Arc::new(compat::Refusals::default());
    let host = "rails.main.shop.localhost".to_owned();
    refusals.note(
        &host,
        compat::RefusedUpgrade { status: 404, pid: 7 },
        std::slice::from_ref(&host),
    );

    let view = Servers {
        running: vec![running_server(&host, 7)],
        ..Servers::default()
    };
    let (tx, servers) = watch::channel(Arc::new(view));
    let api = Api {
        servers,
        refusals: Arc::clone(&refusals),
        own: jiyu::daemon::Own::default(),
        ..Api::empty()
    };
    let daemon = Running::start_with(&path, api).await;

    let listed = client::servers(&path).await.unwrap();
    let refused = listed.running[0]
        .refused_upgrade
        .expect("the refusal is beside the server");
    assert_eq!(refused.status, 404);
    assert!(listed.running[0].rejected.is_none());

    // The dev server was started again, so the process that refused is
    // gone and nothing it answered is held against the new one.
    tx.send_replace(Arc::new(Servers {
        running: vec![running_server(&host, 8)],
        ..Servers::default()
    }));
    let listed = client::servers(&path).await.unwrap();
    assert!(listed.running[0].refused_upgrade.is_none());

    daemon.stop().await;
}

#[tokio::test]
async fn the_branch_a_worktree_is_on_now_comes_from_the_daemon() {
    let dir = tempfile::tempdir().unwrap();
    let path = socket_in(&dir);
    let worktree = dir.path().join("shop");
    std::fs::create_dir_all(worktree.join(".git")).unwrap();
    std::fs::write(worktree.join(".git").join("HEAD"), "ref: refs/heads/main\n").unwrap();

    // A URL named for fix/cart, serving a worktree that is now on main: the
    // row looks right and is not (#95).
    let mut server = running_server("fix-cart.shop.localhost", 7);
    server.place.worktree = Some(worktree.display().to_string());
    server.place.branch = Some("fix/cart".into());
    let (tx, servers) = watch::channel(Arc::new(Servers {
        running: vec![server.clone()],
        ..Servers::default()
    }));
    let daemon = Running::start_with(
        &path,
        Api {
            servers,
            ..Api::empty()
        },
    )
    .await;

    let listed = client::servers(&path).await.unwrap();
    assert_eq!(
        listed.running[0].branch_now,
        Some(jiyu_api::BranchNow::Branch { name: "main".into() }),
        "the daemon read the worktree as it answered"
    );

    std::fs::write(worktree.join(".git").join("HEAD"), "ref: refs/heads/fix/cart\n").unwrap();
    let listed = client::servers(&path).await.unwrap();
    assert_eq!(
        listed.running[0].branch_now, None,
        "the answer is as fresh as the request, not as the last view the core published"
    );

    // A server outside Git has no branch in its URL for a branch to differ
    // from, and nothing is read for it.
    let mut outside = running_server("scratch.localhost", 8);
    outside.place.worktree = None;
    outside.place.repo = None;
    outside.place.branch = None;
    tx.send_replace(Arc::new(Servers {
        running: vec![outside],
        ..Servers::default()
    }));
    assert_eq!(client::servers(&path).await.unwrap().running[0].branch_now, None);

    daemon.stop().await;
}

fn running_server(host: &str, pid: u32) -> jiyu_api::RunningServer {
    jiyu_api::RunningServer {
        url: format!("https://{host}"),
        collides_with: None,
        branch_now: None,
        rejected: None,
        refused_upgrade: None,
        network_url: None,
        place: jiyu_api::Place {
            worktree: Some("/src/shop".into()),
            repo: Some("shop".into()),
            branch: Some("main".into()),
            dir: "/src/shop".into(),
        },
        pid,
        pids: vec![pid],
        port: 5173,
        process_name: "node".into(),
    }
}

#[tokio::test]
async fn streams_events_as_they_happen() {
    let dir = tempfile::tempdir().unwrap();
    let path = socket_in(&dir);
    let api = Api::empty();
    let sender = api.events.clone();
    let daemon = Running::start_with(&path, api).await;

    let reader = tokio::spawn({
        let path = path.clone();
        async move {
            let mut received = Vec::new();
            client::events(&path, |event| {
                received.push(event);
                received.len() < 2
            })
            .await
            .unwrap();
            received
        }
    });
    while sender.receiver_count() == 0 {
        tokio::task::yield_now().await;
    }
    let first = Event::Assigned {
        url: "https://main.shop.localhost".into(),
        first: true,
    };
    let second = Event::Stopped {
        url: "https://main.shop.localhost".into(),
    };
    sender.send(first.clone()).unwrap();
    sender.send(second.clone()).unwrap();

    let received = tokio::time::timeout(std::time::Duration::from_secs(5), reader)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(received, [Streamed::Event(first), Streamed::Event(second)]);
    daemon.stop().await;
}

#[tokio::test(flavor = "current_thread")]
async fn a_subscriber_that_falls_behind_is_told_and_the_watcher_lists_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = socket_in(&dir);
    let (_tx, servers) = watch::channel(Arc::new(Servers {
        running: vec![running_server("main.shop.localhost", 7)],
        ..Servers::default()
    }));
    let (sender, _) = broadcast::channel(16);
    let api = Api {
        servers,
        events: sender.clone(),
        ..Api::empty()
    };
    let daemon = Running::start_with(&path, api).await;

    let reader = tokio::spawn({
        let path = path.clone();
        async move {
            let mut received = Vec::new();
            client::events(&path, |streamed| {
                received.push(streamed);
                received.len() < 2
            })
            .await
            .unwrap();
            received
        }
    });
    while sender.receiver_count() == 0 {
        tokio::task::yield_now().await;
    }
    for n in 0..20 {
        sender
            .send(Event::Stopped {
                url: format!("https://{n}.shop.localhost"),
            })
            .unwrap();
    }

    let received = tokio::time::timeout(std::time::Duration::from_secs(5), reader)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        received,
        [
            Streamed::Lagged(jiyu_api::Lagged { missed: 4 }),
            Streamed::Event(Event::Stopped {
                url: "https://4.shop.localhost".into()
            }),
        ]
    );

    let mut picks = jiyu::watch::Picks::default();
    let shown = jiyu::commands::watch_output(&received[0], &path, &mut picks)
        .await
        .unwrap();
    assert!(shown.starts_with("Fell behind and missed 4 events"), "{shown}");
    assert!(shown.contains("https://main.shop.localhost"), "{shown}");
    daemon.stop().await;
}

#[tokio::test]
async fn name_resolution_reaches_the_table_the_cli_reads() {
    use jiyu_core::health::Item;

    let dir = tempfile::tempdir().unwrap();
    let path = socket_in(&dir);
    let handles =
        jiyu::daemon::state::spawn(Registry::new(Table::new()), jiyu_core::health::Health::default());
    let daemon = Running::start_with(
        &path,
        Api {
            servers: handles.view.clone(),
            events: handles.events.clone(),
            ports: handles.tied_ports.clone(),
            approvals: handles.approvals.clone(),
            configs: jiyu::daemon::projects::unread(),
            core: handles.tx.clone(),
            rejections: Arc::default(),
            refusals: Arc::default(),
            own: jiyu::daemon::Own::default(),
        },
    )
    .await;

    // No error from `dns::start`: on this machine nothing points at jiyu's
    // DNS, so no socket was ever asked for.
    let watcher = tokio::spawn(jiyu::daemon::health::watch_name_resolution(
        None,
        jiyu::tld::Tld::default(),
        handles.routes.clone(),
        handles.tx.clone(),
    ));
    let named = Item::NameResolution.name();
    let row = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            let health = client::servers(&path).await.unwrap().health;
            if let Some(row) = health.into_iter().find(|row| row.item == named) {
                return row;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the first tick is immediate, so the row is there without waiting out an interval");
    // Whatever the machine answered, a row the user can act on: a failing
    // one carries its cause and the command that fixes it.
    assert_eq!(row.ok, row.cause.is_none());
    assert_eq!(row.ok, row.fix.is_none());

    watcher.abort();
    daemon.stop().await;
}

#[tokio::test]
async fn names_that_do_not_resolve_leave_jiyu_no_url_for_an_agent() {
    use jiyu_core::health::{Check, Item, Reach};

    let dir = tempfile::tempdir().unwrap();
    let path = socket_in(&dir);
    let handles =
        jiyu::daemon::state::spawn(Registry::new(Table::new()), jiyu_core::health::Health::default());
    let daemon = Running::start_with(
        &path,
        Api {
            servers: handles.view.clone(),
            events: handles.events.clone(),
            ports: handles.tied_ports.clone(),
            approvals: handles.approvals.clone(),
            configs: jiyu::daemon::projects::unread(),
            core: handles.tx.clone(),
            rejections: Arc::default(),
            refusals: Arc::default(),
            own: jiyu::daemon::Own::default(),
        },
    )
    .await;

    let cause = "*.localhost does not resolve to loopback; Safari, curl, and SSR reach no URL of \
                 jiyu's";
    jiyu::daemon::health::report(
        &handles.tx,
        Item::NameResolution,
        Check::Failing {
            cause: cause.to_owned(),
        },
    )
    .await;

    let servers = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let servers = client::servers(&path).await.unwrap();
            if servers.health.iter().any(|row| !row.ok) {
                return servers;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the core publishes the row it was just told about");

    let blocked = jiyu::cli::unreachable(&servers)
        .expect("`jiyu url` must not hand an agent a URL that reaches nothing");
    assert_eq!(blocked.reach, Reach::OwnResolverBrowsers);
    assert!(blocked.with_cause.contains(cause), "{blocked:?}");
    assert!(
        jiyu::ls::ls(&servers, false).contains("Only Chrome, Firefox, and Edge reach these URLs"),
        "the list says who reaches the names it prints"
    );

    daemon.stop().await;
}

#[tokio::test]
async fn the_log_is_read_and_followed_through_the_daemon() {
    use std::io::Write as _;

    let dir = tempfile::tempdir().unwrap();
    let path = socket_in(&dir);
    let log = dir.path().join("daemon.log");
    std::fs::write(&log, "one\ntwo\nthree\n").unwrap();
    std::fs::write(dir.path().join("daemon.log.1"), "older\n").unwrap();
    let daemon = Running::start_with(
        &path,
        Api {
            own: jiyu::daemon::Own {
                reserved: jiyu::daemon::reserve::Reservations::default(),
                log: Some(log.clone()),
                ports_explanation: None,
                network: None,
                browser_proxy: None,
                cors: None,
            },
            ..Api::empty()
        },
    )
    .await;

    let tail = client::log(&path, 2).await.unwrap();
    assert_eq!(tail.lines, ["two", "three"]);
    assert_eq!(tail.path.as_deref(), Some(log.to_str().unwrap()));
    assert_eq!(tail.previous, None, "two lines were asked for and two shown");

    let short = client::log(&path, 5).await.unwrap();
    assert_eq!(short.lines.len(), 3);
    assert!(short.previous.is_some_and(|p| p.ends_with("daemon.log.1")));

    let mut file = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
    file.write_all(b"between\n").unwrap();
    let mut got = Vec::new();
    client::follow_log(&path, tail.end, |line| {
        got.push(line);
        false
    })
    .await
    .unwrap();
    assert_eq!(got, ["between"], "written between the two requests");

    let follower = tokio::spawn({
        let path = path.clone();
        async move {
            let mut got = Vec::new();
            client::follow_log(&path, None, |line| {
                got.push(line);
                got.len() < 2
            })
            .await
            .unwrap();
            got
        }
    });
    while !follower.is_finished() {
        file.write_all(b"four\nfive\n").unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(follower.await.unwrap(), ["four", "five"]);

    daemon.stop().await;
}

#[tokio::test]
async fn a_daemon_without_a_log_file_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let path = socket_in(&dir);
    let daemon = Running::start(&path).await;

    let log = client::log(&path, 10).await.unwrap();
    assert_eq!(log.path, None);
    assert!(log.lines.is_empty());
    assert!(client::follow_log(&path, None, |_| true).await.is_err());

    daemon.stop().await;
}

#[tokio::test]
async fn the_missing_ports_row_carries_why_when_asked() {
    fn why() -> String {
        "ports 80 and 443 held by caddy (pid 4210), a process of yours".to_owned()
    }

    let dir = tempfile::tempdir().unwrap();
    let path = socket_in(&dir);
    let view = Servers {
        health: vec![jiyu_api::HealthStatus {
            item: "standard ports".to_owned(),
            ok: false,
            cause: Some("launchd did not hand over ports 80 and 443".to_owned()),
            fix: Some("jiyu doctor --fix".to_owned()),
            declined: false,
            lost: false,
        }],
        ..Servers::default()
    };
    let (_tx, servers) = watch::channel(Arc::new(view));
    let daemon = Running::start_with(
        &path,
        Api {
            servers,
            own: jiyu::daemon::Own {
                reserved: jiyu::daemon::reserve::Reservations::default(),
                log: None,
                ports_explanation: Some(why),
                network: None,
                browser_proxy: None,
                cors: None,
            },
            ..Api::empty()
        },
    )
    .await;

    let servers = client::servers(&path).await.unwrap();
    assert_eq!(
        servers.health[0].cause.as_deref(),
        Some(
            "launchd did not hand over ports 80 and 443; ports 80 and 443 held by caddy (pid 4210), a process of yours"
        )
    );

    daemon.stop().await;
}

#[tokio::test]
async fn what_is_left_to_do_after_a_new_ca_depends_on_the_daemon() {
    let dir = tempfile::tempdir().unwrap();
    let path = socket_in(&dir);

    let none = jiyu::commands::takes_up_the_new_ca(&path).await;
    assert!(none.contains("No daemon is running"), "{none}");

    let daemon = Running::start(&path).await;
    let running = jiyu::commands::takes_up_the_new_ca(&path).await;
    assert!(
        running.contains("takes it up within a few seconds"),
        "a daemon of this version needs nothing doing: {running}"
    );
    assert!(!running.contains("restart"), "{running}");
    daemon.stop().await;
}

async fn read_configs(handles: &jiyu::daemon::state::Handles) -> jiyu::daemon::projects::Watched {
    let (configs, following) = jiyu::daemon::projects::follow_with(
        Arc::new(jiyu::approval::read),
        std::time::Duration::from_millis(20),
        handles.view.clone(),
        handles.approvals.clone(),
    )
    .await;
    tokio::spawn(following);
    configs
}

async fn read_as(configs: &mut jiyu::daemon::projects::Watched, root: &Path) {
    let now = jiyu::approval::read(root)
        .expect("the project has a config")
        .project;
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        configs.wait_for(|read| read.get(root).is_some_and(|config| config.project == now)),
    )
    .await
    .expect("the daemon reads the config as it is now")
    .unwrap();
}

#[tokio::test]
async fn a_config_changed_since_it_was_approved_is_listed_until_it_is_approved_again() {
    use jiyu::daemon::state::{Msg, Seen};
    use jiyu_api::{Approve, Reapprove};
    use jiyu_core::approval::Standing;
    use jiyu_core::server::{Scheme, ServerId, Upstream};

    let dir = tempfile::tempdir().unwrap();
    let path = socket_in(&dir);
    let root = std::fs::canonicalize(dir.path()).unwrap().join("shop");
    std::fs::create_dir(&root).unwrap();
    let config = root.join("jiyu.toml");
    std::fs::write(&config, "[cors]\nallow = [\"api\"]\n").unwrap();

    let handles =
        jiyu::daemon::state::spawn(Registry::new(Table::new()), jiyu_core::health::Health::default());
    let mut configs = read_configs(&handles).await;
    let daemon = Running::start_with(
        &path,
        Api {
            servers: handles.view.clone(),
            events: handles.events.clone(),
            ports: handles.tied_ports.clone(),
            approvals: handles.approvals.clone(),
            configs: configs.clone(),
            core: handles.tx.clone(),
            rejections: Arc::default(),
            refusals: Arc::default(),
            own: jiyu::daemon::Own::default(),
        },
    )
    .await;
    let mut view = handles.view.clone();
    handles
        .tx
        .send(
            Msg::Up {
                id: ServerId { pid: 1, port: 5173 },
                seen: Box::new(Seen {
                    placement: jiyu_detect::git::place(&root),
                    upstream: Upstream {
                        addr: ([127, 0, 0, 1], 5173).into(),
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
    view.wait_for(|servers| !servers.running.is_empty())
        .await
        .unwrap();

    let file = jiyu::approval::read(&root).expect("the project has a config");
    read_as(&mut configs, &root).await;
    let setup = Approve {
        project: file.project.clone(),
        rewritten_from: None,
    };
    assert_eq!(client::approve(&path, &setup).await.unwrap(), Standing::Approved);
    assert!(client::approvals(&path).await.unwrap().approves(&file.project));
    assert!(client::servers(&path).await.unwrap().reapprove.is_empty());

    std::fs::write(&config, "[cors]\nallow = [\"api\", \"auth\"]\n").unwrap();
    read_as(&mut configs, &root).await;
    let servers = client::servers(&path).await.unwrap();
    assert_eq!(
        servers.reapprove,
        [Reapprove {
            root: root.display().to_string(),
            file: config.display().to_string(),
        }]
    );
    let listed = jiyu::ls::ls(&servers, false);
    assert!(
        listed.contains(&format!(
            "{} changed since it was approved, so what it sets that needs approval is off  → run `jiyu setup` in {}",
            config.display(),
            root.display()
        )),
        "{listed}"
    );
    assert!(jiyu::approval::approved(&handles.approvals.borrow(), &root).is_none());

    // Approved again, and then changed by one of jiyu's own commands, which
    // asks nothing more.
    let edited = jiyu::approval::read(&root).unwrap();
    let again = Approve {
        project: edited.project.clone(),
        rewritten_from: None,
    };
    assert_eq!(client::approve(&path, &again).await.unwrap(), Standing::Approved);
    std::fs::write(&config, "[cors]\nallow = [\"api\", \"auth\", \"web\"]\n").unwrap();
    read_as(&mut configs, &root).await;
    let by_jiyu = Approve {
        project: jiyu::approval::read(&root).unwrap().project,
        rewritten_from: Some(edited.project.digest.clone()),
    };
    assert_eq!(
        client::approve(&path, &by_jiyu).await.unwrap(),
        Standing::Approved
    );
    assert!(client::servers(&path).await.unwrap().reapprove.is_empty());
    assert_eq!(
        jiyu::approval::approved(&handles.approvals.borrow(), &root).map(|file| file.file().text.clone()),
        Some("[cors]\nallow = [\"api\", \"auth\", \"web\"]\n".to_owned())
    );

    daemon.stop().await;
}

#[tokio::test]
async fn a_config_that_sets_what_needs_approval_asks_for_it_until_it_is_approved() {
    use jiyu::daemon::state::{Msg, Seen};
    use jiyu_api::{Approve, Reapprove};
    use jiyu_core::server::{Scheme, ServerId, Upstream};

    let dir = tempfile::tempdir().unwrap();
    let path = socket_in(&dir);
    let canonical = std::fs::canonicalize(dir.path()).unwrap();
    let handles =
        jiyu::daemon::state::spawn(Registry::new(Table::new()), jiyu_core::health::Health::default());
    let mut watched = read_configs(&handles).await;
    let daemon = Running::start_with(
        &path,
        Api {
            servers: handles.view.clone(),
            events: handles.events.clone(),
            ports: handles.tied_ports.clone(),
            approvals: handles.approvals.clone(),
            configs: watched.clone(),
            core: handles.tx.clone(),
            rejections: Arc::default(),
            refusals: Arc::default(),
            own: jiyu::daemon::Own::default(),
        },
    )
    .await;
    let configs = [
        (
            "shop",
            "[unified_origin]\norigin = \"http://localhost:3000\"\npaths = [\"/api\"]\n",
        ),
        ("blog", "[services]\nweb = 5174\n"),
    ];
    for (port, (name, text)) in (5173..).zip(configs) {
        let root = canonical.join(name);
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("jiyu.toml"), text).unwrap();
        let up = Msg::Up {
            id: ServerId { pid: 1, port },
            seen: Box::new(Seen {
                placement: jiyu_detect::git::place(&root),
                upstream: Upstream {
                    addr: ([127, 0, 0, 1], port).into(),
                    scheme: Scheme::Http,
                },
                process_name: "node".to_owned(),
                process: None,
                run: None,
            }),
            announce: false,
        };
        handles.tx.send(up.into()).await.unwrap();
    }
    let mut view = handles.view.clone();
    view.wait_for(|servers| servers.running.len() == 2).await.unwrap();

    let shop = canonical.join("shop");
    let config = shop.join("jiyu.toml");
    read_as(&mut watched, &shop).await;
    let servers = client::servers(&path).await.unwrap();
    assert_eq!(
        servers.unapproved,
        [Reapprove {
            root: shop.display().to_string(),
            file: config.display().to_string(),
        }],
        "only the config approving would change something for"
    );
    let listed = jiyu::ls::ls(&servers, false);
    assert!(
        listed.contains(&format!(
            "{} sets what needs approval, so it is off until you approve it  → run `jiyu setup` in {}",
            config.display(),
            shop.display()
        )),
        "{listed}"
    );

    let setup = Approve {
        project: jiyu::approval::read(&shop).unwrap().project,
        rewritten_from: None,
    };
    client::approve(&path, &setup).await.unwrap();
    let servers = client::servers(&path).await.unwrap();
    assert!(servers.unapproved.is_empty(), "{:?}", servers.unapproved);
    assert!(servers.reapprove.is_empty());

    daemon.stop().await;
}

#[tokio::test]
async fn the_status_says_where_the_browser_sends_its_https() {
    let dir = tempfile::tempdir().unwrap();
    let path = socket_in(&dir);
    let (taken, browser_proxy) = watch::channel(None);
    let daemon = Running::start_with(
        &path,
        Api {
            own: jiyu::daemon::Own {
                browser_proxy: Some(browser_proxy),
                ..jiyu::daemon::Own::default()
            },
            ..Api::empty()
        },
    )
    .await;
    let status = client::status(&path).await.unwrap();
    assert_eq!(status.browser_proxy, None, "another program holds the port");
    // Taken later, at one of the row's checks (ADR 0042).
    taken.send_replace(Some("127.0.0.1:8481".to_owned()));
    let status = client::status(&path).await.unwrap();
    assert_eq!(status.browser_proxy.as_deref(), Some("127.0.0.1:8481"));
    daemon.stop().await;
}

#[tokio::test]
async fn taking_a_port_no_project_declares_takes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = socket_in(&dir);
    let daemon = Running::start(&path).await;

    let taking = client::take(
        &path,
        &jiyu_api::Take {
            port: 3000,
            stop: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(taking, jiyu_api::Taking::Undeclared);

    daemon.stop().await;
}

/// The holder recorded at the daemon's start may have exited since, and
/// another process may have the port now: the answer names the one that
/// has it when asked (requirements: 予約ポート).
#[tokio::test]
async fn a_taken_port_names_whoever_has_it_when_asked() {
    let now = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = now.local_addr().unwrap().port();
    let dir = tempfile::tempdir().unwrap();
    let path = socket_in(&dir);
    let recorded = jiyu_api::ReservedPort {
        port,
        project: "shop".into(),
        standing: jiyu_api::Standing::Taken {
            by: Some(jiyu_api::Holder {
                pid: u32::MAX,
                process_name: "gone".into(),
            }),
        },
    };
    let daemon = Running::start_with(
        &path,
        Api {
            own: jiyu::daemon::Own {
                reserved: jiyu::daemon::reserve::Reservations::new(
                    vec![recorded],
                    jiyu::daemon::reserve::no_proxy(),
                ),
                log: None,
                ports_explanation: None,
                network: None,
                browser_proxy: None,
                cors: None,
            },
            ..Api::empty()
        },
    )
    .await;

    let servers = client::servers(&path).await.unwrap();
    let jiyu_api::Standing::Taken { by: Some(by) } = &servers.reserved[0].standing else {
        panic!("someone listens on it: {:?}", servers.reserved);
    };
    assert_eq!(by.pid, std::process::id(), "not the holder that exited");

    daemon.stop().await;
}

#[tokio::test]
async fn the_cors_refusals_the_proxy_suspects_are_on_the_api() {
    let dir = tempfile::tempdir().unwrap();
    let path = socket_in(&dir);
    let refusals = Arc::new(jiyu_proxy::cors::Refusals::default());
    let request = hyper::Request::get("/v1/cart?x=1")
        .header("origin", "https://main.shop.localhost")
        .header("sec-fetch-mode", "cors")
        .body(())
        .unwrap();
    let asked = jiyu_proxy::cors::Asked::of(&request, &request.headers()["origin"], |_| true).unwrap();
    let mut answer = hyper::HeaderMap::new();
    answer.insert(
        "access-control-allow-origin",
        "http://localhost:3000".parse().unwrap(),
    );
    refusals.judge("api.main.shop.localhost", &asked, hyper::StatusCode::OK, &answer);
    let daemon = Running::start_with(
        &path,
        Api {
            own: jiyu::daemon::Own {
                cors: Some(refusals),
                ..jiyu::daemon::Own::default()
            },
            ..Api::empty()
        },
    )
    .await;

    let seen = client::cors(&path).await.unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].api_url(), "https://api.main.shop.localhost");
    assert_eq!(seen[0].allowed, ["http://localhost:3000"]);
    assert!(jiyu::cors::shown(&seen).contains("The API allows: http://localhost:3000"));

    daemon.stop().await;
}
