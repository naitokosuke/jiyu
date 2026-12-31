use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use jiyu::client;
use jiyu::daemon::{Api, ControlServer, Own};
use jiyu_api::{Event, PortChange, Streamed};
use jiyu_core::registry::Registry;
use jiyu_core::table::Table;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::sync::{broadcast, oneshot};
use tokio::task::JoinHandle;

const DEADLINE: Duration = Duration::from_secs(120);

struct Running {
    path: PathBuf,
    stop: oneshot::Sender<()>,
    task: JoinHandle<anyhow::Result<()>>,
    _dir: tempfile::TempDir,
}

impl Running {
    async fn start(api: Api) -> Self {
        let dir = tempfile::Builder::new().prefix("j").tempdir().unwrap();
        let path = dir.path().join("run").join("jiyu.sock");
        let server = ControlServer::bind(&path).await.unwrap();
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(server.serve(api, async {
            let _ = stopped.await;
        }));
        Self {
            path,
            stop,
            task,
            _dir: dir,
        }
    }

    async fn stop(self) {
        self.stop.send(()).unwrap();
        within("the daemon stopping", self.task).await.unwrap().unwrap();
    }
}

fn with_core() -> (Api, broadcast::Sender<Event>) {
    let handles =
        jiyu::daemon::state::spawn(Registry::new(Table::new()), jiyu_core::health::Health::default());
    let api = Api {
        servers: handles.view.clone(),
        events: handles.events.clone(),
        ports: handles.tied_ports.clone(),
        approvals: handles.approvals.clone(),
        configs: jiyu::daemon::projects::unread(),
        core: handles.tx.clone(),
        rejections: Arc::default(),
        refusals: Arc::default(),
        own: Own::default(),
    };
    (api, handles.events)
}

async fn within<T>(what: &str, work: impl Future<Output = T>) -> T {
    tokio::time::timeout(DEADLINE, work)
        .await
        .unwrap_or_else(|_| panic!("{what} did not finish within {DEADLINE:?}"))
}

async fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    within(what, async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
}

fn alive_tasks() -> usize {
    tokio::runtime::Handle::current().metrics().num_alive_tasks()
}

async fn exchange(path: &Path, request: &[u8]) -> String {
    let mut stream = UnixStream::connect(path).await.unwrap();
    let _ = stream.write_all(request).await;
    let mut answer = Vec::new();
    let _ = within("reading an answer", stream.read_to_end(&mut answer)).await;
    String::from_utf8_lossy(&answer).into_owned()
}

fn status_of(answer: &str) -> &str {
    answer.lines().next().unwrap_or_default()
}

fn post(path: &str, body: &[u8]) -> Vec<u8> {
    let mut request = format!(
        "POST {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    request.extend_from_slice(body);
    request
}

async fn open_event_stream(path: &Path) -> UnixStream {
    let mut stream = UnixStream::connect(path).await.unwrap();
    stream
        .write_all(b"GET /v1/events HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .await
        .unwrap();
    let mut head = Vec::new();
    within("the event stream's head", async {
        while !head.windows(4).any(|w| w == b"\r\n\r\n") {
            let mut byte = [0; 1];
            assert_eq!(
                stream.read(&mut byte).await.unwrap(),
                1,
                "the stream closed early"
            );
            head.push(byte[0]);
        }
    })
    .await;
    assert!(
        head.starts_with(b"HTTP/1.1 200"),
        "{}",
        String::from_utf8_lossy(&head)
    );
    stream
}

async fn well_behaved_clients_are_answered(path: &Path) {
    within("a well-behaved client", async {
        for _ in 0..5 {
            client::status(path).await.unwrap();
            client::servers(path).await.unwrap();
            client::ports(path).await.unwrap();
        }
    })
    .await;
}

fn stopped(i: usize) -> Event {
    Event::Stopped {
        url: format!("https://stress-{i}.localhost"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_clients_at_once_are_all_answered_and_agree() {
    const WATCHERS: usize = 8;
    const WRITERS: u16 = 24;
    const READERS: usize = 24;
    const SENT: usize = 5;

    let (api, events) = with_core();
    let daemon = Running::start(api).await;
    let receivers_before = events.receiver_count();
    let tasks_before = alive_tasks();

    let watchers: Vec<JoinHandle<Vec<Event>>> = (0..WATCHERS)
        .map(|_| {
            let path = daemon.path.clone();
            tokio::spawn(async move {
                let mut received = Vec::new();
                client::events(&path, |streamed| {
                    if let Streamed::Event(event) = streamed
                        && matches!(&event, Event::Stopped { url } if url.starts_with("https://stress-"))
                    {
                        received.push(event);
                    }
                    received.len() < SENT
                })
                .await
                .unwrap();
                received
            })
        })
        .collect();
    eventually("every watcher subscribing", || {
        events.receiver_count() == receivers_before + WATCHERS
    })
    .await;

    let writers: Vec<JoinHandle<()>> = (0..WRITERS)
        .map(|i| {
            let path = daemon.path.clone();
            tokio::spawn(async move {
                let port = 6000 + i;
                let tie = PortChange::Tie {
                    port,
                    dir: format!("/src/p{i}").into(),
                };
                let tied = client::tie_ports(&path, &tie).await.unwrap();
                assert!(tied.iter().any(|t| t.port == port), "{tied:?}");
                if i % 2 == 0 {
                    let left = client::tie_ports(&path, &PortChange::Untie { port })
                        .await
                        .unwrap();
                    assert!(left.iter().all(|t| t.port != port), "{left:?}");
                }
            })
        })
        .collect();
    let readers: Vec<JoinHandle<()>> = (0..READERS)
        .map(|_| {
            let path = daemon.path.clone();
            tokio::spawn(async move {
                for _ in 0..5 {
                    client::status(&path).await.unwrap();
                    client::servers(&path).await.unwrap();
                    for tied in client::ports(&path).await.unwrap() {
                        assert!((6000..6000 + WRITERS).contains(&tied.port), "{tied:?}");
                        assert_eq!(tied.dir, PathBuf::from(format!("/src/p{}", tied.port - 6000)));
                    }
                }
            })
        })
        .collect();
    for i in 0..SENT {
        events.send(stopped(i)).unwrap();
        tokio::task::yield_now().await;
    }

    within("every writer and reader", async {
        for task in writers.into_iter().chain(readers) {
            task.await.unwrap();
        }
    })
    .await;
    let expected: Vec<Event> = (0..SENT).map(stopped).collect();
    for watcher in watchers {
        assert_eq!(within("a watcher", watcher).await.unwrap(), expected);
    }

    let mut ports: Vec<u16> = client::ports(&daemon.path)
        .await
        .unwrap()
        .iter()
        .map(|t| t.port)
        .collect();
    ports.sort_unstable();
    let odd: Vec<u16> = (0..WRITERS).filter(|i| i % 2 == 1).map(|i| 6000 + i).collect();
    assert_eq!(ports, odd);

    eventually("the watchers' subscriptions ending", || {
        events.receiver_count() == receivers_before
    })
    .await;
    eventually("every connection's task ending", || alive_tasks() <= tasks_before).await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_client_stalled_mid_request_holds_up_no_one_else() {
    let (api, _events) = with_core();
    let daemon = Running::start(api).await;
    let tasks_before = alive_tasks();

    let mut in_head = UnixStream::connect(&daemon.path).await.unwrap();
    in_head
        .write_all(b"GET /v1/status HTTP/1.1\r\nHost: loc")
        .await
        .unwrap();
    let mut in_body = UnixStream::connect(&daemon.path).await.unwrap();
    in_body
        .write_all(
            b"POST /v1/ports HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n\
              Content-Length: 100\r\n\r\n{\"do\":\"tie\"",
        )
        .await
        .unwrap();
    let idle = UnixStream::connect(&daemon.path).await.unwrap();

    well_behaved_clients_are_answered(&daemon.path).await;
    let tie = PortChange::Tie {
        port: 7000,
        dir: "/src/shop".into(),
    };
    let tied = within(
        "a write beside the stalled ones",
        client::tie_ports(&daemon.path, &tie),
    )
    .await
    .unwrap();
    assert_eq!(tied.len(), 1);

    let mut nothing = [0; 1];
    assert!(
        tokio::time::timeout(Duration::from_millis(50), in_head.read(&mut nothing))
            .await
            .is_err(),
        "half a head was answered"
    );
    drop((in_head, in_body, idle));

    eventually("the stalled clients' tasks ending", || {
        alive_tasks() <= tasks_before
    })
    .await;
    let ports = client::ports(&daemon.path).await.unwrap();
    assert_eq!(ports.len(), 1, "the half-sent tie changed something: {ports:?}");
    daemon.stop().await;
}

#[tokio::test]
async fn a_client_gone_mid_event_stream_is_let_go() {
    const GONE: usize = 10;

    let api = Api::empty();
    let events = api.events.clone();
    let daemon = Running::start(api).await;
    let tasks_before = alive_tasks();

    let mut streams = Vec::new();
    for _ in 0..GONE {
        streams.push(open_event_stream(&daemon.path).await);
    }
    eventually("every stream subscribing", || events.receiver_count() == GONE).await;
    events.send(stopped(0)).unwrap();
    for stream in &mut streams {
        let mut seen = Vec::new();
        within("the first event on a stream", async {
            while !seen.windows(5).any(|w| w == b"data:") {
                let mut chunk = [0; 256];
                let read = stream.read(&mut chunk).await.unwrap();
                assert!(read > 0, "the stream closed early");
                seen.extend_from_slice(&chunk[..read]);
            }
        })
        .await;
    }
    drop(streams);

    eventually("the gone clients' subscriptions ending", || {
        events.receiver_count() == 0
    })
    .await;
    eventually("the gone clients' tasks ending", || alive_tasks() <= tasks_before).await;

    let reader = tokio::spawn({
        let path = daemon.path.clone();
        async move {
            let mut received = None;
            client::events(&path, |event| {
                received = Some(event);
                false
            })
            .await
            .unwrap();
            received
        }
    });
    eventually("a new watcher subscribing", || events.receiver_count() == 1).await;
    events.send(stopped(999)).unwrap();
    assert_eq!(
        within("the new watcher", reader).await.unwrap(),
        Some(Streamed::Event(stopped(999)))
    );
    well_behaved_clients_are_answered(&daemon.path).await;
    daemon.stop().await;
}

#[tokio::test]
async fn malformed_and_oversized_requests_are_turned_away() {
    let (api, _events) = with_core();
    let daemon = Running::start(api).await;
    let tasks_before = alive_tasks();

    let huge_header = format!(
        "GET /v1/status HTTP/1.1\r\nHost: localhost\r\nX-Big: {}\r\n\r\n",
        "a".repeat(1024 * 1024)
    );
    let over_limit = {
        let filler = "x".repeat(64 * 1024);
        format!("{{\"do\":\"tie\",\"port\":7001,\"dir\":\"/src/{filler}\"}}")
    };
    let mut declared_huge = b"POST /v1/ports HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\
        Content-Type: application/json\r\nContent-Length: 1073741824\r\n\r\n"
        .to_vec();
    declared_huge.extend_from_slice(&[b' '; 1024]);
    let mut chunked = b"POST /v1/ports HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\
        Content-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n100000\r\n"
        .to_vec();
    chunked.extend_from_slice(&vec![b' '; 0x10_0000]);
    chunked.extend_from_slice(b"\r\n0\r\n\r\n");

    let cases: [(&str, Vec<u8>, &str); 11] = [
        (
            "binary noise",
            b"\x00\x01\x02\xff not http\r\n\r\n".to_vec(),
            "HTTP/1.1 400",
        ),
        ("a request line alone", b"GET\r\n\r\n".to_vec(), "HTTP/1.1 400"),
        (
            "a header without a colon",
            b"GET /v1/status HTTP/1.1\r\nHost: localhost\r\nno colon\r\n\r\n".to_vec(),
            "HTTP/1.1 400",
        ),
        ("a megabyte of header", huge_header.into_bytes(), "HTTP/1.1 431"),
        (
            "JSON that does not parse",
            post("/v1/ports", b"{not json"),
            "HTTP/1.1 400",
        ),
        (
            "JSON of the wrong shape",
            post("/v1/ports", br#"{"do":"tie","port":"many"}"#),
            "HTTP/1.1 400",
        ),
        (
            "bytes that are not UTF-8",
            post("/v1/ports", b"\"\xff\xfe\""),
            "HTTP/1.1 400",
        ),
        ("an empty body", post("/v1/approvals", b""), "HTTP/1.1 400"),
        (
            "a body over the limit",
            post("/v1/ports", over_limit.as_bytes()),
            "HTTP/1.1 400",
        ),
        (
            "a gigabyte declared, a kilobyte sent",
            declared_huge,
            "HTTP/1.1 400",
        ),
        ("a megabyte chunked", chunked, "HTTP/1.1 400"),
    ];
    for (what, request, expected) in cases {
        let answer = exchange(&daemon.path, &request).await;
        assert!(
            status_of(&answer).starts_with(expected),
            "{what}: expected {expected}, got {:?}",
            status_of(&answer)
        );
        within(what, client::status(&daemon.path)).await.unwrap();
    }

    assert!(client::ports(&daemon.path).await.unwrap().is_empty());
    well_behaved_clients_are_answered(&daemon.path).await;
    eventually("the malformed clients' tasks ending", || {
        alive_tasks() <= tasks_before
    })
    .await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_client_sending_a_byte_at_a_time_is_answered_and_holds_up_no_one() {
    let (api, _events) = with_core();
    let daemon = Running::start(api).await;
    let tasks_before = alive_tasks();

    let slow = |request: Vec<u8>, gate: oneshot::Receiver<()>| {
        let path = daemon.path.clone();
        tokio::spawn(async move {
            let mut stream = UnixStream::connect(&path).await.unwrap();
            let (first, rest) = request.split_at(request.len() / 2);
            for byte in first {
                stream.write_all(&[*byte]).await.unwrap();
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            gate.await.unwrap();
            for byte in rest {
                stream.write_all(&[*byte]).await.unwrap();
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
            let mut answer = Vec::new();
            stream.read_to_end(&mut answer).await.unwrap();
            String::from_utf8_lossy(&answer).into_owned()
        })
    };
    let (open_read, read_gate) = oneshot::channel();
    let (open_write, write_gate) = oneshot::channel();
    let reading = slow(
        b"GET /v1/status HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n".to_vec(),
        read_gate,
    );
    let writing = slow(
        post("/v1/ports", br#"{"do":"tie","port":7002,"dir":"/src/slow"}"#),
        write_gate,
    );

    well_behaved_clients_are_answered(&daemon.path).await;
    assert!(!reading.is_finished() && !writing.is_finished());
    open_read.send(()).unwrap();
    open_write.send(()).unwrap();

    let read = within("the slow read", reading).await.unwrap();
    assert!(status_of(&read).starts_with("HTTP/1.1 200"), "{read}");
    assert!(read.contains("\"api_version\""), "{read}");
    let written = within("the slow write", writing).await.unwrap();
    assert!(status_of(&written).starts_with("HTTP/1.1 200"), "{written}");
    let ports = client::ports(&daemon.path).await.unwrap();
    assert_eq!(ports.len(), 1);
    assert_eq!(ports[0].port, 7002);
    assert_eq!(ports[0].dir, PathBuf::from("/src/slow"));

    eventually("the slow clients' tasks ending", || alive_tasks() <= tasks_before).await;
    daemon.stop().await;
}
