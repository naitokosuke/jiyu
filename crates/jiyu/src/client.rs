use std::path::{Path, PathBuf};

use anyhow::bail;
use http_body_util::{BodyExt, Empty};
use hyper::Request;
use hyper::body::{Bytes, Incoming};
use hyper_util::rt::TokioIo;
use jiyu_api::{EVENTS_PATH, Event, SERVERS_PATH, STATUS_PATH, Servers, Status};
use serde::de::DeserializeOwned;
use tokio::net::UnixStream;

pub async fn status(socket: &Path) -> anyhow::Result<Status> {
    get_json(socket, STATUS_PATH).await
}

pub async fn servers(socket: &Path) -> anyhow::Result<Servers> {
    get_json(socket, SERVERS_PATH).await
}

/// The ports tied to a directory by hand, as the daemon holds them.
pub async fn ports(socket: &Path) -> anyhow::Result<Vec<jiyu_api::TiedPort>> {
    get_json(socket, jiyu_api::PORTS_PATH).await
}

/// Asks the daemon to tie or untie a port, and returns the ties that remain.
pub async fn tie_ports(
    socket: &Path,
    change: &jiyu_api::PortChange,
) -> anyhow::Result<Vec<jiyu_api::TiedPort>> {
    post_json(socket, jiyu_api::PORTS_PATH, change).await
}

/// Asks the daemon to hold the name of the dev server this run is about to
/// start, against the mark it is about to leave (#148).
pub async fn reserve(socket: &Path, asked: &jiyu_api::Reserve) -> anyhow::Result<jiyu_api::Reserved> {
    post_json(socket, jiyu_api::RESERVE_PATH, asked).await
}

/// Tells the daemon what the user accepted or turned down, so that it stops
/// announcing a part they turned down without waiting for a restart.
pub async fn set_choices(socket: &Path, change: &jiyu_api::ChoiceChange) -> anyhow::Result<()> {
    let answer = send(socket, post(jiyu_api::CHOICES_PATH, change)?).await?;
    if !answer.status().is_success() {
        bail!("the daemon refused the choice ({})", answer.status());
    }
    Ok(())
}

/// Calls `on_event` for each event the daemon sends, until the daemon closes
/// the stream or `on_event` returns false.
pub async fn events(socket: &Path, on_event: impl FnMut(Event) -> bool) -> anyhow::Result<()> {
    stream(socket, EVENTS_PATH, on_event).await
}

/// The end of the daemon's own log: the last `lines` lines (#202).
pub async fn log(socket: &Path, lines: usize) -> anyhow::Result<jiyu_api::Log> {
    get_json(socket, &format!("{}?lines={lines}", jiyu_api::LOG_PATH)).await
}

/// Calls `on_line` for each line the daemon writes to its log from now on,
/// until the daemon closes the stream or `on_line` returns false.
pub async fn follow_log(socket: &Path, on_line: impl FnMut(String) -> bool) -> anyhow::Result<()> {
    stream(socket, jiyu_api::LOG_FOLLOW_PATH, on_line).await
}

/// Reads Server-Sent Events from `path` and hands each `data:` line's
/// JSON to `on_item`, until the daemon closes the stream or `on_item`
/// returns false.
async fn stream<T: DeserializeOwned>(
    socket: &Path,
    path: &str,
    mut on_item: impl FnMut(T) -> bool,
) -> anyhow::Result<()> {
    let answer = request(socket, path).await?;
    if !answer.status().is_success() {
        bail!("the jiyu daemon answered {} to {path}", answer.status());
    }
    let mut body = answer.into_body();
    let mut pending = String::new();
    while let Some(frame) = body.frame().await {
        let Ok(data) = frame?.into_data() else { continue };
        pending.push_str(&String::from_utf8_lossy(&data));
        // Server-Sent Events end each event with a blank line.
        while let Some(end) = pending.find("\n\n") {
            let block: String = pending.drain(..end + 2).collect();
            for item in parse_sse_block(&block) {
                if !on_item(item) {
                    return Ok(());
                }
            }
        }
    }
    Ok(())
}

/// The items in one Server-Sent Events block; comments (keep-alives) and
/// unknown data are skipped.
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

/// A connection to the daemon, ready to carry one request.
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

/// Sends a request that carries a body and returns the answer whatever its
/// status; the caller decides what a refusal means.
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
        bail!("the jiyu daemon answered {} to {path}", answer.status());
    }
    let body = answer.into_body().collect().await?.to_bytes();
    Ok(serde_json::from_slice(&body)?)
}

async fn get_json<T: DeserializeOwned>(socket: &Path, path: &str) -> anyhow::Result<T> {
    let body = request(socket, path)
        .await?
        .into_body()
        .collect()
        .await?
        .to_bytes();
    Ok(serde_json::from_slice(&body)?)
}

async fn request(socket: &Path, path: &str) -> anyhow::Result<hyper::Response<Incoming>> {
    let mut sender = connect(socket).await?;
    let req = Request::get(path)
        .header("host", "jiyu")
        .body(Empty::<Bytes>::new())?;
    let res = sender.send_request(req).await?;
    if !res.status().is_success() {
        bail!("the jiyu daemon answered {} to {path}", res.status());
    }
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
