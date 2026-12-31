mod common;

use std::io::{BufRead, BufReader, Read};
use std::net::SocketAddr;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use common::HOST_NAME;
use jiyu_core::server::{Scheme, Upstream};
use jiyu_pki::{Authority, Resolver, ca};
use jiyu_proxy::routes::shared;
use jiyu_proxy::{DevConnections, Proxy, Route, Routes};
use rustls::RootCertStore;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

const STREAM_LIMIT: usize = 32;
const STREAMS_OPENED: u32 = 40;
const CHILD: &str = "JIYU_STREAMS_CHILD";
const CHILD_CA: &str = "JIYU_STREAMS_CA";
const CHILD_DEV: &str = "JIYU_STREAMS_DEV";
const CHILD_TEST: &str =
    "a_flood_of_streams_opens_no_more_than_the_dev_connections_it_shares_and_other_listeners_still_answer";
const CHILD_DEV_CONNECTIONS: usize = 4;
const SPARE_DESCRIPTORS: u64 = 16;

#[tokio::test]
async fn one_http2_connection_opens_no_more_dev_server_connections_than_its_stream_limit() {
    let (dev, held) = silent_dev_server().await;
    let dir = tempfile::tempdir().unwrap();
    ca::generate(dir.path(), &["localhost"]).unwrap();
    let proxy = proxy_over_tls(dir.path(), dev, DevConnections::default()).await;

    let _flood = open_never_ending_posts(proxy, dir.path(), STREAMS_OPENED).await;

    let reached = settle(&held, STREAM_LIMIT).await;
    assert_eq!(
        reached, STREAM_LIMIT,
        "the dev server was opened {reached} connections"
    );
}

#[test]
fn a_flood_of_streams_opens_no_more_than_the_dev_connections_it_shares_and_other_listeners_still_answer() {
    if std::env::var_os(CHILD).is_some() {
        return child();
    }
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let (dev, held) = silent_dev_server().await;
        let dir = tempfile::tempdir().unwrap();
        ca::generate(dir.path(), &["localhost"]).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", CHILD_TEST, "--no-capture", "--test-threads=1"])
            .env(CHILD, "1")
            .env(CHILD_CA, dir.path())
            .env(CHILD_DEV, dev.to_string())
            .env_remove("RUST_LOG")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stderr = child.stderr.take().unwrap();
        let log = std::thread::spawn(move || {
            let mut log = String::new();
            let _ = stderr.read_to_string(&mut log);
            log
        });
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let tls: SocketAddr = reply(&mut stdout, "tls=").parse().unwrap();
        let redirect: SocketAddr = reply(&mut stdout, "redirect=").parse().unwrap();

        let flood = open_never_ending_posts(tls, dir.path(), STREAMS_OPENED).await;
        let reached = settle(&held, CHILD_DEV_CONNECTIONS).await;
        let answer = redirect_answer(redirect).await;
        drop(flood);
        drop(child.stdin.take());
        finish(&mut child);
        let log = log.join().unwrap();

        assert_eq!(
            reached, CHILD_DEV_CONNECTIONS,
            "the dev server was opened {reached} connections\n{log}"
        );
        assert!(answer.starts_with("HTTP/1.1 307"), "{answer:?}\n{log}");
    });
}

#[allow(clippy::print_stdout, clippy::exit)]
fn child() {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_max_level(tracing::Level::INFO)
        .init();
    let ca_dir = std::env::var_os(CHILD_CA).unwrap();
    let dev: SocketAddr = std::env::var(CHILD_DEV).unwrap().parse().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let tls = proxy_over_tls(
            Path::new(&ca_dir),
            dev,
            DevConnections::new(CHILD_DEV_CONNECTIONS),
        )
        .await;
        let redirect = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let redirect_addr = redirect.local_addr().unwrap();
        tokio::spawn(jiyu_proxy::serve_redirect(
            redirect,
            jiyu_proxy::Limits::default(),
        ));
        std::thread::spawn(|| {
            for line in std::io::stdin().lines() {
                if line.is_err() {
                    break;
                }
            }
            std::process::exit(0);
        });
        lower_descriptor_limit();
        println!("tls={tls}");
        println!("redirect={redirect_addr}");
        std::future::pending::<()>().await;
    });
}

fn lower_descriptor_limit() {
    let lowest_free = std::fs::File::open("/dev/null").unwrap();
    let limit = u64::try_from(lowest_free.as_raw_fd()).unwrap() + SPARE_DESCRIPTORS;
    drop(lowest_free);
    jiyu_platform::limit_open_files(limit).unwrap();
}

async fn silent_dev_server() -> (SocketAddr, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let held = Arc::new(AtomicUsize::new(0));
    let counter = held.clone();
    tokio::spawn(async move {
        let mut streams = Vec::new();
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            counter.fetch_add(1, Ordering::Relaxed);
            streams.push(stream);
        }
    });
    (addr, held)
}

async fn proxy_over_tls(ca_dir: &Path, dev: SocketAddr, connections: DevConnections) -> SocketAddr {
    let authority = Authority::load(ca_dir).unwrap();
    let resolver = Resolver::new(authority, "localhost", |host| host == HOST_NAME);
    let upstream = Upstream {
        addr: dev,
        scheme: Scheme::Http,
    };
    let routes: Routes = [(HOST_NAME.to_owned(), Route::Running { upstream, pid: 1 })]
        .into_iter()
        .collect();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let proxy = Proxy::new(shared(routes)).sharing(connections);
    tokio::spawn(jiyu_proxy::serve_tls(
        listener,
        Arc::new(proxy),
        jiyu_proxy::tls_config(Arc::new(resolver)),
    ));
    addr
}

async fn open_never_ending_posts(proxy: SocketAddr, ca_dir: &Path, streams: u32) -> TlsStream<TcpStream> {
    let mut roots = RootCertStore::empty();
    roots
        .add(Authority::load(ca_dir).unwrap().root().clone())
        .unwrap();
    let mut config =
        rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
    config.alpn_protocols = vec![b"h2".to_vec()];
    let tcp = TcpStream::connect(proxy).await.unwrap();
    let mut tls = TlsConnector::from(Arc::new(config))
        .connect(ServerName::try_from(HOST_NAME).unwrap(), tcp)
        .await
        .unwrap();
    assert_eq!(tls.get_ref().1.alpn_protocol(), Some(&b"h2"[..]));

    let mut bytes = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
    bytes.extend(frame(FRAME_SETTINGS, 0, 0, &[]));
    let head: Vec<u8> = [
        (":method", "POST"),
        (":scheme", "https"),
        (":path", "/upload"),
        (":authority", HOST_NAME),
    ]
    .into_iter()
    .flat_map(|(name, value)| literal(name, value))
    .collect();
    for stream in 0..streams {
        bytes.extend(frame(FRAME_HEADERS, FLAG_END_HEADERS, stream * 2 + 1, &head));
    }
    tls.write_all(&bytes).await.unwrap();
    tls.flush().await.unwrap();
    tls
}

const FRAME_HEADERS: u8 = 0x1;
const FRAME_SETTINGS: u8 = 0x4;
const FLAG_END_HEADERS: u8 = 0x4;

fn frame(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let length = u32::try_from(payload.len()).unwrap().to_be_bytes();
    let mut frame = length[1..].to_vec();
    frame.extend([kind, flags]);
    frame.extend(stream.to_be_bytes());
    frame.extend(payload);
    frame
}

fn literal(name: &str, value: &str) -> Vec<u8> {
    let mut field = vec![0x00, u8::try_from(name.len()).unwrap()];
    field.extend(name.as_bytes());
    field.push(u8::try_from(value.len()).unwrap());
    field.extend(value.as_bytes());
    field
}

async fn settle(held: &AtomicUsize, expected: usize) -> usize {
    let deadline = Instant::now() + Duration::from_secs(20);
    while held.load(Ordering::Relaxed) < expected && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    held.load(Ordering::Relaxed)
}

async fn redirect_answer(addr: SocketAddr) -> String {
    let ask = async {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream
            .write_all(format!("GET / HTTP/1.1\r\nHost: {HOST_NAME}\r\nConnection: close\r\n\r\n").as_bytes())
            .await
            .unwrap();
        let mut answer = Vec::new();
        let _ = stream.read_to_end(&mut answer).await;
        String::from_utf8_lossy(&answer).into_owned()
    };
    tokio::time::timeout(Duration::from_secs(10), ask)
        .await
        .unwrap_or_default()
}

fn reply(stdout: &mut BufReader<std::process::ChildStdout>, prefix: &str) -> String {
    let mut line = String::new();
    loop {
        line.clear();
        assert_ne!(stdout.read_line(&mut line).unwrap(), 0, "the child ended early");
        if let Some((_, value)) = line.trim_end().split_once(prefix) {
            return value.to_owned();
        }
    }
}

fn finish(child: &mut Child) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("the child did not end once its stdin closed");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
