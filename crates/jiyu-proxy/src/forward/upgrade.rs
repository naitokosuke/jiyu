use hyper::Response;
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use tokio::sync::watch;

use super::Body;
use super::body::empty;
use super::headers::strip_hop_by_hop;
use super::listen::until_closed;

pub(crate) fn splice(
    client: hyper::upgrade::OnUpgrade,
    mut res: Response<Incoming>,
    closed: watch::Receiver<bool>,
    failed: impl FnOnce(hyper::Error) + Send + 'static,
) -> Response<Body> {
    let upstream = hyper::upgrade::on(&mut res);
    tokio::spawn(until_closed(
        async move {
            match tokio::try_join!(client, upstream) {
                Ok((client, upstream)) => {
                    let mut client = TokioIo::new(client);
                    let mut upstream = TokioIo::new(upstream);
                    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
                }
                Err(err) => failed(err),
            }
        },
        closed,
    ));
    strip_hop_by_hop(res.headers_mut(), true);
    let (parts, _) = res.into_parts();
    Response::from_parts(parts, empty())
}
