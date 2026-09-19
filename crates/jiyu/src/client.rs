use std::path::Path;

use anyhow::{Context, bail};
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

/// Calls `on_event` for each event the daemon sends, until the daemon closes
/// the stream or `on_event` returns false.
pub async fn events(socket: &Path, mut on_event: impl FnMut(Event) -> bool) -> anyhow::Result<()> {
    let mut body = request(socket, EVENTS_PATH).await?.into_body();
    let mut pending = String::new();
    while let Some(frame) = body.frame().await {
        let Ok(data) = frame?.into_data() else { continue };
        pending.push_str(&String::from_utf8_lossy(&data));
        // Server-Sent Events end each event with a blank line.
        while let Some(end) = pending.find("\n\n") {
            let block: String = pending.drain(..end + 2).collect();
            for event in parse_sse_block(&block) {
                if !on_event(event) {
                    return Ok(());
                }
            }
        }
    }
    Ok(())
}

/// The events in one Server-Sent Events block; comments (keep-alives) and
/// unknown data are skipped.
fn parse_sse_block(block: &str) -> Vec<Event> {
    block
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .filter_map(|data| serde_json::from_str(data.trim()).ok())
        .collect()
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
    let stream = UnixStream::connect(socket).await.with_context(|| {
        format!(
            "connecting to the jiyu daemon at {} (is it running? `jiyu doctor` tells)",
            socket.display()
        )
    })?;
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
    tokio::spawn(conn);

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
            parse_sse_block(block),
            [Event::Stopped {
                url: "https://main.shop.localhost".into()
            }]
        );
        assert!(parse_sse_block(":\n\n").is_empty());
    }
}
