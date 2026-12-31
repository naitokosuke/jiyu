use std::pin::Pin;
use std::task::{Context, Poll, ready};

use hyper::body::{Body, Bytes, Frame, SizeHint};

pub(super) struct Observed<B, F: FnOnce(&[u8], bool)> {
    body: B,
    seen: Vec<u8>,
    limit: usize,
    judge: Option<F>,
}

impl<B, F: FnOnce(&[u8], bool)> Observed<B, F> {
    pub(super) fn new(body: B, limit: usize, judge: F) -> Self {
        Self {
            body,
            seen: Vec::new(),
            limit,
            judge: Some(judge),
        }
    }

    fn conclude(&mut self, whole: bool) {
        if let Some(judge) = self.judge.take() {
            judge(&self.seen, whole);
            self.seen = Vec::new();
        }
    }
}

impl<B, F> Body for Observed<B, F>
where
    B: Body<Data = Bytes> + Unpin,
    F: FnOnce(&[u8], bool) + Unpin,
{
    type Data = Bytes;
    type Error = B::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, B::Error>>> {
        let this = self.get_mut();
        let next = ready!(Pin::new(&mut this.body).poll_frame(cx));
        match &next {
            Some(Ok(frame)) => {
                if this.judge.is_some()
                    && let Some(data) = frame.data_ref()
                {
                    this.seen.extend_from_slice(data);
                    if this.seen.len() > this.limit {
                        this.conclude(false);
                    } else if this.body.is_end_stream() {
                        this.conclude(true);
                    }
                }
            }
            Some(Err(_)) => this.conclude(false),
            None => this.conclude(true),
        }
        Poll::Ready(next)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

impl<B, F: FnOnce(&[u8], bool)> Drop for Observed<B, F> {
    fn drop(&mut self) {
        self.conclude(false);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::convert::Infallible;
    use std::rc::Rc;

    use http_body_util::{BodyExt as _, Full, StreamBody};

    use super::*;

    type Judged = Rc<RefCell<Vec<(Vec<u8>, bool)>>>;

    fn noting(judged: &Judged) -> impl FnOnce(&[u8], bool) + Unpin + use<> {
        let judged = Rc::clone(judged);
        move |seen, whole| judged.borrow_mut().push((seen.to_vec(), whole))
    }

    fn chunks(parts: &[&'static str]) -> impl Body<Data = Bytes, Error = Infallible> + Unpin + use<> {
        let frames: Vec<_> = parts
            .iter()
            .map(|part| Ok(Frame::data(Bytes::from_static(part.as_bytes()))))
            .collect();
        StreamBody::new(tokio_stream::iter(frames))
    }

    #[tokio::test]
    async fn a_body_passes_through_unchanged_and_is_judged_once() {
        for (limit, seen, whole) in [(7, "one two", true), (6, "one two", false), (2, "one", false)] {
            let judged = Judged::default();
            let body = Observed::new(chunks(&["one", " two"]), limit, noting(&judged));
            assert_eq!(body.collect().await.unwrap().to_bytes(), "one two");
            assert_eq!(*judged.borrow(), [(seen.into(), whole)], "{limit}");
        }
    }

    #[tokio::test]
    async fn a_body_of_known_length_is_judged_with_its_last_frame() {
        let judged = Judged::default();
        let mut body = Observed::new(Full::new(Bytes::from_static(b"one")), 10, noting(&judged));
        assert_eq!(body.size_hint().exact(), Some(3));
        body.frame().await.unwrap().unwrap();
        assert!(body.is_end_stream());
        assert_eq!(*judged.borrow(), [(b"one".to_vec(), true)]);
    }

    #[tokio::test]
    async fn a_body_left_half_read_is_judged_by_what_was_read() {
        let judged = Judged::default();
        let mut body = Observed::new(chunks(&["one", "two"]), 10, noting(&judged));
        body.frame().await.unwrap().unwrap();
        assert!(judged.borrow().is_empty());
        drop(body);
        assert_eq!(*judged.borrow(), [(b"one".to_vec(), false)]);
    }
}
