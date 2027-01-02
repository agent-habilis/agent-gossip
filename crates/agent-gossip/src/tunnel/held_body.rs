use std::pin::Pin;
use std::task::{Context, Poll};

use http_body_util::BodyExt;
use hyper::body::{Body, Bytes, Frame, Incoming, SizeHint};

use super::answer_plan::MAX_CARD_BYTES;

/// A body of which the first bytes were read to look for a card. It gives them again, and then the
/// rest, so a body that is no card loses nothing.
pub(super) struct HeldBody {
    /// At most [`MAX_CARD_BYTES`] and the 1 frame that passes it. In 1 piece, because a frame for each
    /// small chunk takes much more memory than its bytes.
    data: Option<Bytes>,
    trailers: Option<Frame<Bytes>>,
    rest: Incoming,
    size: SizeHint,
}

impl HeldBody {
    /// Read `rest` to its end, or until it is too large for a card. The bytes are `None` in that
    /// second case.
    ///
    /// # Errors
    /// The origin broke off.
    pub(super) async fn read(mut rest: Incoming) -> hyper::Result<(Self, Option<Bytes>)> {
        let size = rest.size_hint();
        let mut data = Vec::new();
        let mut trailers = None;
        while data.len() as u64 <= MAX_CARD_BYTES
            && let Some(frame) = rest.frame().await
        {
            let frame = frame?;
            match frame.into_data() {
                Ok(part) => data.extend_from_slice(&part),
                Err(last) => trailers = Some(last),
            }
        }
        let is_whole = data.len() as u64 <= MAX_CARD_BYTES;
        let data = Bytes::from(data);
        let whole = is_whole.then(|| data.clone());
        let held = Self {
            data: Some(data),
            trailers,
            rest,
            size,
        };
        Ok((held, whole))
    }
}

impl Body for HeldBody {
    type Data = Bytes;
    type Error = hyper::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<hyper::Result<Frame<Bytes>>>> {
        let data = self.data.take().map(Frame::data);
        match data.or_else(|| self.trailers.take()) {
            Some(frame) => Poll::Ready(Some(Ok(frame))),
            None => Pin::new(&mut self.rest).poll_frame(context),
        }
    }

    fn size_hint(&self) -> SizeHint {
        self.size.clone()
    }
}

#[cfg(test)]
mod tests {
    use http_body_util::{BodyExt, Empty};
    use hyper::body::{Bytes, Incoming};
    use hyper::client::conn::http1;
    use hyper::{Request, Response};
    use hyper_util::rt::TokioIo;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::HeldBody;

    /// The answer of an origin that sends `count` chunks of `size` bytes and 1 trailer.
    async fn chunked(size: usize, count: usize) -> Response<Incoming> {
        let (near, mut origin) = tokio::io::duplex(1 << 16);
        let connected = http1::handshake(TokioIo::new(near)).await;
        let (mut sender, connection) = connected.expect("a handshake of HTTP/1 sends nothing");
        tokio::spawn(connection);
        tokio::spawn(async move {
            let _ = origin.read(&mut [0; 1024]).await;
            let chunk = format!("{size:x}\r\n{}\r\n", "x".repeat(size));
            let head = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
            let answer = format!("{head}{}0\r\nLate: yes\r\n\r\n", chunk.repeat(count));
            let _ = origin.write_all(answer.as_bytes()).await;
        });
        let request = Request::new(Empty::<Bytes>::new());
        let answer = sender.send_request(request).await;
        answer.expect("the origin answers")
    }

    /// 1 MiB in chunks of 1 byte would be 1 million frames, and each one takes about 100 bytes.
    #[tokio::test]
    async fn small_chunks_are_held_in_1_piece() {
        let answer = chunked(1, 1000).await;
        let read = HeldBody::read(answer.into_body()).await;
        let (mut held, whole) = read.expect("the origin sends the last chunk");
        assert_eq!(
            whole.map(|bytes| bytes.len()),
            Some(1000),
            "a small body is read to its end"
        );
        let first = held.frame().await.expect("the body has data");
        let first = first.expect("the data is here already").into_data();
        assert_eq!(
            first.expect("the data comes before the trailers").len(),
            1000,
            "the bridge held a frame for each chunk"
        );
    }

    #[tokio::test]
    async fn a_held_body_loses_nothing() {
        for (size, count, fits) in [(1, 1000, true), (1 << 16, 16, true), (1 << 16, 40, false)] {
            let answer = chunked(size, count).await;
            let read = HeldBody::read(answer.into_body()).await;
            let (held, whole) = read.expect("the origin sends the last chunk");
            assert_eq!(whole.is_some(), fits, "{count} chunks of {size} bytes");
            let all = held.collect().await.expect("the rest arrives too");
            let late = all.trailers().and_then(|all| all.get("late")).is_some();
            assert!(
                late,
                "the trailer of {count} chunks of {size} bytes is gone"
            );
            assert_eq!(all.to_bytes().len(), size * count, "bytes are gone");
        }
    }
}
