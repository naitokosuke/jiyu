use std::time::Duration;

use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::{Bytes, Frame, Incoming};
use hyper::header::{self, HeaderValue};
use hyper::{Response, StatusCode};
use tokio_stream::StreamExt as _;

use super::Body;

pub(super) enum Read {
    Whole(Bytes),
    Streaming { prefix: Bytes, body: Body },
}

pub(super) async fn read_capped(
    body: Incoming,
    cap: usize,
    patience: Duration,
) -> Result<Read, hyper::Error> {
    let deadline = tokio::time::Instant::now() + patience;
    let mut stream = http_body_util::BodyStream::new(body);
    let mut frames: Vec<Frame<Bytes>> = Vec::new();
    let mut read = 0;
    loop {
        let next = tokio::time::timeout_at(deadline, stream.next()).await;
        let frame = match next {
            Ok(Some(frame)) => frame?,
            Ok(None) => break,
            Err(_) => return Ok(streaming(frames, read, stream)),
        };
        read += frame.data_ref().map_or(0, Bytes::len);
        frames.push(frame);
        if read > cap {
            return Ok(streaming(frames, read, stream));
        }
    }
    let mut whole = Vec::with_capacity(read);
    for frame in frames {
        if let Some(data) = frame.data_ref() {
            whole.extend_from_slice(data);
        }
    }
    Ok(Read::Whole(Bytes::from(whole)))
}

fn streaming(frames: Vec<Frame<Bytes>>, read: usize, rest: http_body_util::BodyStream<Incoming>) -> Read {
    let mut prefix = Vec::with_capacity(read);
    for frame in &frames {
        if let Some(data) = frame.data_ref() {
            prefix.extend_from_slice(data);
        }
    }
    let buffered = tokio_stream::iter(frames.into_iter().map(Ok));
    Read::Streaming {
        prefix: Bytes::from(prefix),
        body: StreamBody::new(buffered.chain(rest)).boxed(),
    }
}

pub(crate) fn text(status: StatusCode, body: &str) -> Response<Body> {
    let mut res = Response::new(full(body.to_owned()));
    *res.status_mut() = status;
    res.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    res
}

pub(crate) fn empty() -> Body {
    full(Bytes::new())
}

pub(crate) fn full(body: impl Into<Bytes>) -> Body {
    Full::new(body.into()).map_err(|never| match never {}).boxed()
}
