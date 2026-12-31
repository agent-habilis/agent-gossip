use std::collections::VecDeque;
use std::pin::Pin;
use std::task::{Context, Poll};

use http_body_util::BodyExt;
use hyper::body::{Body, Bytes, Frame, Incoming, SizeHint};

use super::answer_plan::MAX_CARD_BYTES;

/// A body of which the first frames were read to look for a card. It gives them again, and then the
/// rest, so a body that is no card keeps its frames.
pub(super) struct HeldBody {
    /// Holds at most [`MAX_CARD_BYTES`] and the 1 frame that passes it.
    front: VecDeque<Frame<Bytes>>,
    rest: Incoming,
    size: SizeHint,
}

impl HeldBody {
    /// Read `body` to its end, or until it is too large for a card. The bytes are `None` in that
    /// second case.
    ///
    /// # Errors
    /// The origin broke off.
    pub(super) async fn read(body: Incoming) -> hyper::Result<(Self, Option<Vec<u8>>)> {
        let size = body.size_hint();
        let mut held = Self {
            front: VecDeque::new(),
            rest: body,
            size,
        };
        let mut bytes = Vec::new();
        while let Some(frame) = held.rest.frame().await {
            let frame = frame?;
            if let Some(data) = frame.data_ref() {
                bytes.extend_from_slice(data);
            }
            held.front.push_back(frame);
            if bytes.len() as u64 > MAX_CARD_BYTES {
                return Ok((held, None));
            }
        }
        Ok((held, Some(bytes)))
    }
}

impl Body for HeldBody {
    type Data = Bytes;
    type Error = hyper::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<hyper::Result<Frame<Bytes>>>> {
        match self.front.pop_front() {
            Some(frame) => Poll::Ready(Some(Ok(frame))),
            None => Pin::new(&mut self.rest).poll_frame(context),
        }
    }

    fn size_hint(&self) -> SizeHint {
        self.size.clone()
    }
}
