use std::path::{Path, PathBuf};

use anyhow::Context;
use http_body_util::{BodyExt, Empty};
use hyper::Request;
use hyper::body::{Bytes, Incoming};
use hyper_util::rt::TokioIo;
use jiyu_api::{EVENTS_PATH, LAGGED_EVENT, SERVERS_PATH, STATUS_PATH, Servers, Status, Streamed};
use serde::de::DeserializeOwned;
use tokio::net::UnixStream;

pub async fn or_offline<T>(
    ask: impl Future<Output = anyhow::Result<T>>,
    offline: impl FnOnce() -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    match ask.await {
        Err(err) if err.is::<NoAnswer>() => offline(),
        answered => answered,
    }
}

pub async fn status(socket: &Path) -> anyhow::Result<Status> {
    get_json(socket, STATUS_PATH).await
}

pub async fn servers(socket: &Path) -> anyhow::Result<Servers> {
    get_json(socket, SERVERS_PATH).await
}

pub async fn ports(socket: &Path) -> anyhow::Result<Vec<jiyu_api::TiedPort>> {
    get_json(socket, jiyu_api::PORTS_PATH).await
}

pub async fn tie_ports(
    socket: &Path,
    change: &jiyu_api::PortChange,
) -> anyhow::Result<Vec<jiyu_api::TiedPort>> {
    post_json(socket, jiyu_api::PORTS_PATH, change).await
}

pub async fn cors(socket: &Path) -> anyhow::Result<Vec<jiyu_api::CorsRefusal>> {
    get_json(socket, jiyu_api::CORS_PATH).await
}

pub async fn approvals(socket: &Path) -> anyhow::Result<jiyu_core::approval::Approvals> {
    get_json(socket, jiyu_api::APPROVALS_PATH).await
}

pub async fn approve(
    socket: &Path,
    change: &jiyu_api::Approve,
) -> anyhow::Result<jiyu_core::approval::Standing> {
    post_json(socket, jiyu_api::APPROVALS_PATH, change).await
}

/// Asks the daemon to hold the name of the dev server this run is about to
/// start, against the mark it is about to leave (#148).
pub async fn reserve(socket: &Path, asked: &jiyu_api::Reserve) -> anyhow::Result<jiyu_api::Reserved> {
    post_json(socket, jiyu_api::RESERVE_PATH, asked).await
}

pub async fn take(socket: &Path, take: &jiyu_api::Take) -> anyhow::Result<jiyu_api::Taking> {
    post_json(socket, jiyu_api::TAKE_PATH, take).await
}

/// Tells the daemon what the user accepted or turned down, so that it stops
/// announcing a part they turned down without waiting for a restart.
pub async fn set_choices(socket: &Path, change: &jiyu_api::ChoiceChange) -> anyhow::Result<()> {
    let answer = send(socket, post(jiyu_api::CHOICES_PATH, change)?).await?;
    if !answer.status().is_success() {
        return Err(answered(answer.status(), jiyu_api::CHOICES_PATH));
    }
    Ok(())
}

pub async fn events(socket: &Path, on_event: impl FnMut(Streamed) -> bool) -> anyhow::Result<()> {
    stream(socket, EVENTS_PATH, read_events, on_event).await
}

pub async fn log(socket: &Path, lines: usize) -> anyhow::Result<jiyu_api::Log> {
    get_json(socket, &format!("{}?lines={lines}", jiyu_api::LOG_PATH)).await
}

pub async fn follow_log(socket: &Path, on_line: impl FnMut(String) -> bool) -> anyhow::Result<()> {
    stream(socket, jiyu_api::LOG_FOLLOW_PATH, parse_sse_block, on_line).await
}

async fn stream<T>(
    socket: &Path,
    path: &str,
    read: fn(&str) -> Vec<T>,
    mut on_item: impl FnMut(T) -> bool,
) -> anyhow::Result<()> {
    let mut body = request(socket, path).await?.into_body();
    let mut pending = Vec::new();
    while let Some(frame) = body.frame().await {
        let Ok(data) = frame?.into_data() else { continue };
        pending.extend_from_slice(&data);
        while let Some(block) = next_block(&mut pending) {
            for item in read(&block) {
                if !on_item(item) {
                    return Ok(());
                }
            }
        }
    }
    Ok(())
}

fn next_block(pending: &mut Vec<u8>) -> Option<String> {
    let end = pending.windows(2).position(|pair| pair == b"\n\n")?;
    let block: Vec<u8> = pending.drain(..end + 2).collect();
    Some(String::from_utf8_lossy(&block).into_owned())
}

fn read_events(block: &str) -> Vec<Streamed> {
    let lagged = block
        .lines()
        .filter_map(|line| line.strip_prefix("event:"))
        .any(|name| name.trim() == LAGGED_EVENT);
    if lagged {
        parse_sse_block(block).into_iter().map(Streamed::Lagged).collect()
    } else {
        parse_sse_block(block).into_iter().map(Streamed::Event).collect()
    }
}

fn parse_sse_block<T: DeserializeOwned>(block: &str) -> Vec<T> {
    block
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .filter_map(|data| serde_json::from_str(data.trim()).ok())
        .collect()
}

/// The control socket did not answer.
///
/// Its own type, so that a caller can tell it from a daemon that answered
/// something unwelcome, and say why there is no daemon
/// ([`crate::silence::explained`]). Working that out here would put launchd
/// in the crate's plumbing, and would spend a `launchctl print` on every
/// refusal — including the ones `jiyu daemon start` and `jiyu uninstall`
/// collect while they poll this socket every 200 milliseconds waiting for a
/// daemon to come up or go down.
#[derive(Debug)]
pub struct NoAnswer {
    socket: PathBuf,
    source: std::io::Error,
}

impl NoAnswer {
    pub(crate) fn new(socket: &Path, source: std::io::Error) -> Self {
        Self {
            socket: socket.to_path_buf(),
            source,
        }
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }
}

impl std::fmt::Display for NoAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "connecting to the jiyu daemon at {}", self.socket.display())
    }
}

impl std::error::Error for NoAnswer {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

async fn connect<B>(socket: &Path) -> anyhow::Result<hyper::client::conn::http1::SendRequest<B>>
where
    B: hyper::body::Body + Send + 'static,
    B::Data: Send,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let stream = UnixStream::connect(socket)
        .await
        .map_err(|source| NoAnswer::new(socket, source))?;
    let (sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
    tokio::spawn(conn);
    Ok(sender)
}

async fn send(
    socket: &Path,
    req: Request<http_body_util::Full<Bytes>>,
) -> anyhow::Result<hyper::Response<Incoming>> {
    Ok(connect(socket).await?.send_request(req).await?)
}

fn post(path: &str, value: &impl serde::Serialize) -> anyhow::Result<Request<http_body_util::Full<Bytes>>> {
    let body = serde_json::to_vec(value)?;
    Ok(Request::post(path)
        .header("host", "jiyu")
        .header("content-type", "application/json")
        .body(http_body_util::Full::new(Bytes::from(body)))?)
}

async fn post_json<T: DeserializeOwned>(
    socket: &Path,
    path: &str,
    value: &impl serde::Serialize,
) -> anyhow::Result<T> {
    let answer = send(socket, post(path, value)?).await?;
    if !answer.status().is_success() {
        return Err(answered(answer.status(), path));
    }
    let body = answer.into_body().collect().await?.to_bytes();
    decode(&body, path)
}

async fn get_json<T: DeserializeOwned>(socket: &Path, path: &str) -> anyhow::Result<T> {
    let body = request(socket, path)
        .await?
        .into_body()
        .collect()
        .await?
        .to_bytes();
    decode(&body, path)
}

fn decode<T: DeserializeOwned>(body: &[u8], path: &str) -> anyhow::Result<T> {
    serde_json::from_slice(body)
        .with_context(|| format!("reading the jiyu daemon's answer to {path}; {ANOTHER_VERSION}"))
}

const ANOTHER_VERSION: &str = "the daemon may be another version of jiyu than this one: \
                               `jiyu doctor` compares the two, and `jiyu doctor --fix` restarts it";

fn answered(status: hyper::StatusCode, path: &str) -> anyhow::Error {
    let next = if status.is_server_error() {
        "`jiyu logs` shows what went wrong in it"
    } else {
        ANOTHER_VERSION
    };
    anyhow::anyhow!("the jiyu daemon answered {status} to {path}; {next}")
}

async fn request(socket: &Path, path: &str) -> anyhow::Result<hyper::Response<Incoming>> {
    let mut sender = connect(socket).await?;
    let req = Request::get(path)
        .header("host", "jiyu")
        .body(Empty::<Bytes>::new())?;
    let res = sender.send_request(req).await?;
    if !res.status().is_success() {
        return Err(answered(res.status(), path));
    }
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiyu_api::Event;

    #[test]
    fn reads_events_and_skips_keep_alives() {
        let block = ": keep-alive\ndata: {\"kind\":\"stopped\",\"url\":\"https://main.shop.localhost\"}\n\n";
        assert_eq!(
            parse_sse_block::<Event>(block),
            [Event::Stopped {
                url: "https://main.shop.localhost".into()
            }]
        );
        assert!(parse_sse_block::<Event>(":\n\n").is_empty());
    }

    #[test]
    fn tells_a_lagged_stream_from_an_event() {
        assert_eq!(
            read_events("event: lagged\ndata: {\"missed\":7}\n\n"),
            [Streamed::Lagged(jiyu_api::Lagged { missed: 7 })]
        );
        assert_eq!(
            read_events("data: {\"kind\":\"reclaimed\",\"url\":\"https://main.shop.localhost\"}\n\n"),
            [Streamed::Event(Event::Reclaimed {
                url: "https://main.shop.localhost".into()
            })]
        );
    }

    #[test]
    fn an_unknown_request_points_at_a_daemon_of_another_version() {
        let said = answered(hyper::StatusCode::NOT_FOUND, SERVERS_PATH).to_string();
        assert!(
            said.starts_with("the jiyu daemon answered 404 Not Found to /v1/servers"),
            "{said}"
        );
        assert!(said.contains("`jiyu doctor --fix`"), "{said}");
        let said = format!("{:#}", decode::<Status>(b"{}", STATUS_PATH).unwrap_err());
        assert!(said.contains(STATUS_PATH), "{said}");
        assert!(said.contains("`jiyu doctor`"), "{said}");
    }

    #[test]
    fn a_block_is_taken_only_once_it_has_all_arrived() {
        let mut pending = "data: \"起動しました\"\n\ndata: \"次\"".as_bytes()[..8].to_vec();
        assert_eq!(next_block(&mut pending), None);
        pending.extend_from_slice(&"data: \"起動しました\"\n\ndata: \"次\"".as_bytes()[8..]);
        assert_eq!(
            next_block(&mut pending).as_deref(),
            Some("data: \"起動しました\"\n\n")
        );
        assert_eq!(next_block(&mut pending), None);
        assert_eq!(pending, "data: \"次\"".as_bytes());
    }

    #[tokio::test]
    async fn a_log_line_split_inside_a_character_arrives_whole() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("jiyu.sock");
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            let _ = stream.read(&mut request).await.unwrap();
            let event = "data: \"起動しました\"\n\n".as_bytes();
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n{:x}\r\n",
                event.len()
            );
            stream.write_all(head.as_bytes()).await.unwrap();
            stream.write_all(&event[..8]).await.unwrap();
            stream.flush().await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            stream.write_all(&event[8..]).await.unwrap();
            stream.write_all(b"\r\n0\r\n\r\n").await.unwrap();
            stream.flush().await.unwrap();
        });

        let mut lines = Vec::new();
        follow_log(&socket, |line| {
            lines.push(line);
            true
        })
        .await
        .unwrap();
        assert_eq!(lines, ["起動しました"]);
    }

    #[test]
    fn a_failing_daemon_points_at_its_log() {
        let said = answered(hyper::StatusCode::INTERNAL_SERVER_ERROR, STATUS_PATH).to_string();
        assert!(said.contains("`jiyu logs`"), "{said}");
    }
}

#[cfg(test)]
mod properties {
    use jiyu_api::Event;
    use proptest::prelude::*;

    use super::*;

    fn event() -> impl Strategy<Value = Event> {
        prop_oneof![
            ("\\PC{0,20}", any::<bool>()).prop_map(|(url, first)| Event::Assigned { url, first }),
            "\\PC{0,20}".prop_map(|url| Event::Stopped { url }),
            "\\PC{0,20}".prop_map(|url| Event::Reclaimed { url }),
            ("\\PC{0,10}", "\\PC{0,20}").prop_map(|(item, cause)| Event::Problem { item, cause }),
            "\\PC{0,10}".prop_map(|item| Event::Recovered { item }),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]

        #[test]
        fn every_event_sent_is_read_and_comments_between_them_are_skipped(
            events in prop::collection::vec((event(), proptest::option::of(": [ -~]{0,10}"), any::<bool>()), 0..5),
        ) {
            let mut block = String::new();
            for (event, comment, spaced) in &events {
                if let Some(comment) = comment {
                    block.push_str(comment);
                    block.push('\n');
                }
                block.push_str(if *spaced { "data: " } else { "data:" });
                block.push_str(&serde_json::to_string(event).unwrap());
                block.push('\n');
            }
            block.push('\n');
            let sent: Vec<Event> = events.into_iter().map(|(event, _, _)| event).collect();
            prop_assert_eq!(parse_sse_block::<Event>(&block), sent);
        }

        #[test]
        fn events_split_at_any_bytes_are_read_as_sent(
            urls in prop::collection::vec("\\PC{0,12}", 1..4),
            cuts in prop::collection::vec(any::<prop::sample::Index>(), 0..6),
        ) {
            let sent: Vec<Event> = urls.into_iter().map(|url| Event::Stopped { url }).collect();
            let bytes: Vec<u8> = sent
                .iter()
                .flat_map(|event| format!("data: {}\n\n", serde_json::to_string(event).unwrap()).into_bytes())
                .collect();
            let mut at: Vec<usize> = cuts.iter().map(|cut| cut.index(bytes.len() + 1)).collect();
            at.push(0);
            at.push(bytes.len());
            at.sort_unstable();
            let mut pending = Vec::new();
            let mut read = Vec::new();
            for pair in at.windows(2) {
                pending.extend_from_slice(&bytes[pair[0]..pair[1]]);
                while let Some(block) = next_block(&mut pending) {
                    read.extend(parse_sse_block::<Event>(&block));
                }
            }
            prop_assert_eq!(read, sent);
            prop_assert!(pending.is_empty());
        }

        #[test]
        fn any_block_is_read_without_panicking(block in "(\\PC|\\n){0,80}") {
            let _ = parse_sse_block::<Event>(&block);
            let _ = parse_sse_block::<String>(&block);
        }
    }
}
