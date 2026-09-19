use std::path::Path;

use anyhow::{Context, bail};
use http_body_util::{BodyExt, Empty};
use hyper::Request;
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use jiyu_api::{STATUS_PATH, Status};
use tokio::net::UnixStream;

pub async fn status(socket: &Path) -> anyhow::Result<Status> {
    let body = get(socket, STATUS_PATH).await?;
    Ok(serde_json::from_slice(&body)?)
}

async fn get(socket: &Path, path: &str) -> anyhow::Result<Bytes> {
    let stream = UnixStream::connect(socket)
        .await
        .with_context(|| format!("connecting to the jiyu daemon at {}", socket.display()))?;
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
    tokio::spawn(conn);

    let req = Request::get(path)
        .header("host", "jiyu")
        .body(Empty::<Bytes>::new())?;
    let res = sender.send_request(req).await?;
    if !res.status().is_success() {
        bail!("the jiyu daemon answered {} to {path}", res.status());
    }
    Ok(res.into_body().collect().await?.to_bytes())
}
