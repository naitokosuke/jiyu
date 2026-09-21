use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use std::sync::Arc;

use jiyu::client;
use jiyu::daemon::{Api, ControlServer};
use jiyu_api::{API_VERSION, Event, ExcludedServer, Servers};
use jiyu_core::registry::Registry;
use jiyu_core::table::{DEFAULT_LIMIT, Table};
use tokio::sync::{oneshot, watch};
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

/// The CLI and the daemon are versioned together, but a CLI from another
/// version may ask for a path this daemon does not serve, or ask the wrong
/// way. Both get an answer rather than a hung connection.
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

    daemon.stop().await;
}

/// Ties go through the daemon, so that two `jiyu register` commands at
/// once cannot each write over what the other wrote (ADR 0024).
#[tokio::test]
async fn ties_are_made_and_undone_through_the_daemon() {
    use jiyu_api::PortChange;

    let dir = tempfile::tempdir().unwrap();
    let path = socket_in(&dir);
    let handles = jiyu::daemon::state::spawn(
        Registry::new(Table::new(DEFAULT_LIMIT)),
        jiyu_core::health::Health::default(),
    );
    let daemon = Running::start_with(
        &path,
        Api {
            servers: handles.view.clone(),
            events: handles.events.clone(),
            ports: handles.tied_ports.clone(),
            core: Some(handles.tx.clone()),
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
    // The core's own copy changed, which is what detection reads.
    assert_eq!(handles.tied_ports.borrow().ports.len(), 1);

    let left = client::tie_ports(&path, &PortChange::Untie { port: 5173 })
        .await
        .unwrap();
    assert!(left.is_empty());
    assert!(client::ports(&path).await.unwrap().is_empty());

    daemon.stop().await;
}

/// A part the user turns down stops being announced at once, rather than
/// at the next restart.
#[tokio::test]
async fn a_part_turned_down_is_told_to_the_running_daemon() {
    use jiyu_core::health::Item;

    let dir = tempfile::tempdir().unwrap();
    let path = socket_in(&dir);
    let handles = jiyu::daemon::state::spawn(
        Registry::new(Table::new(DEFAULT_LIMIT)),
        jiyu_core::health::Health::default(),
    );
    let mut choices = handles.choices.clone();
    let daemon = Running::start_with(
        &path,
        Api {
            servers: handles.view.clone(),
            events: handles.events.clone(),
            ports: handles.tied_ports.clone(),
            core: Some(handles.tx.clone()),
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

#[tokio::test]
async fn serves_the_latest_view_of_servers() {
    let dir = tempfile::tempdir().unwrap();
    let path = socket_in(&dir);
    let (tx, servers) = watch::channel(Arc::new(Servers::default()));
    let events = Api::empty().events;
    let (_ports_tx, ports) = tokio::sync::watch::channel(Arc::new(jiyu::registered::Ports::default()));
    let daemon = Running::start_with(
        &path,
        Api {
            servers,
            events,
            ports,
            core: None,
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
        }],
        ..Servers::default()
    };
    tx.send_replace(Arc::new(view.clone()));
    assert_eq!(client::servers(&path).await.unwrap(), view);

    daemon.stop().await;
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
    // Send only once the reader is subscribed.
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
    assert_eq!(received, [first, second]);
    daemon.stop().await;
}
