/// The longest head that the exposer looks at. What comes after it passes unseen.
const HEAD_CAP: usize = 400 * 1024;

/// The head of an answer, as far as it arrived. It tells whether the client sees by itself that a part of
/// this answer is not all of it. Each doubt counts as a no.
#[derive(Default)]
pub(super) struct AnswerHead {
    /// At most [`HEAD_CAP`] and 1 read.
    bytes: Vec<u8>,
}

impl AnswerHead {
    /// `None` while the head goes on. An interim head, such as a 100, comes before the one of the answer.
    pub(super) fn take(&mut self, read: &[u8]) -> Option<bool> {
        // The end of a head can lie across 2 reads.
        let mut from = self.bytes.len().saturating_sub(2);
        self.bytes.extend_from_slice(read);
        while let Some(end) = end_of_head(&self.bytes, from) {
            let head = &self.bytes[..end];
            if !is_interim(head) {
                return Some(shows_its_end(head));
            }
            self.bytes.drain(..end);
            from = 0;
        }
        (self.bytes.len() > HEAD_CAP).then_some(false)
    }

    /// Whether a client that gets no more than this knows that the answer is missing.
    pub(super) fn is_cut(&self) -> bool {
        self.bytes.is_empty() || self.bytes.starts_with(b"HTTP/1.")
    }
}

/// The index after the first empty line. A client can take a lone LF as the end of a line.
fn end_of_head(bytes: &[u8], from: usize) -> Option<usize> {
    (from..bytes.len()).find_map(|index| {
        let rest = &bytes[index..];
        if rest.starts_with(b"\n\n") {
            Some(index + 2)
        } else if rest.starts_with(b"\n\r\n") {
            Some(index + 3)
        } else {
            None
        }
    })
}

/// After a 101 no other head comes.
fn is_interim(head: &[u8]) -> bool {
    head.starts_with(b"HTTP/1.")
        && head.get(9) == Some(&b'1')
        && head.get(9..12) != Some(b"101".as_slice())
}

fn shows_its_end(head: &[u8]) -> bool {
    let Some(head) = head.strip_suffix(b"\n\r\n") else {
        return false;
    };
    let mut lines = head.split(|byte| *byte == b'\n');
    let status = lines.next().unwrap_or_default();
    let is_newest = status.starts_with(b"HTTP/1.1 ");
    let is_known = is_newest || status.starts_with(b"HTTP/1.0 ");
    if !is_known || !status.ends_with(b"\r") || status.get(9..12) == Some(b"101".as_slice()) {
        return false;
    }
    let mut chunked = None;
    let mut length = None;
    for line in lines {
        let Some((name, value)) = field(line) else {
            return false;
        };
        if name.eq_ignore_ascii_case(b"transfer-encoding") {
            chunked = Some(is_newest && ends_in_chunks(value));
        } else if name.eq_ignore_ascii_case(b"content-length") {
            length = Some(length.is_none() && is_number(value));
        }
    }
    chunked.or(length).unwrap_or(false)
}

/// `None` for a line that 2 readers can understand in 2 ways: a lone LF, a folded line, or a space in the
/// name.
fn field(line: &[u8]) -> Option<(&[u8], &[u8])> {
    let line = line.strip_suffix(b"\r")?;
    let colon = line.iter().position(|byte| *byte == b':')?;
    let (name, value) = (&line[..colon], &line[colon + 1..]);
    let is_name = !name.is_empty() && !name.iter().any(u8::is_ascii_whitespace);
    is_name.then(|| (name, value.trim_ascii()))
}

/// With another last coding, the body ends with its connection.
fn ends_in_chunks(codings: &[u8]) -> bool {
    let last = codings.rsplit(|byte| *byte == b',').next();
    last.is_some_and(|coding| coding.trim_ascii().eq_ignore_ascii_case(b"chunked"))
}

/// 18 digits fit in each integer type that a client counts with.
fn is_number(value: &[u8]) -> bool {
    (1..=18).contains(&value.len()) && value.iter().all(u8::is_ascii_digit)
}

#[cfg(kani)]
mod proofs;

#[cfg(test)]
mod tests {
    use super::{AnswerHead, HEAD_CAP};

    const OK: &str = "HTTP/1.1 200 OK\r\n";

    /// Whether the end shows, for an answer that starts with the status line of a 200 and these fields.
    const FIELDS: &[(&str, bool)] = &[
        ("Content-Length: 4\r\n", true),
        ("CONTENT-length:4\r\n", true),
        ("Content-Length: \t 4 \r\n", true),
        ("Content-Length: 0\r\n", true),
        ("Transfer-Encoding: chunked\r\n", true),
        ("TRANSFER-ENCODING:Chunked\r\n", true),
        ("Transfer-Encoding: gzip, chunked\r\n", true),
        (
            "Transfer-Encoding: gzip\r\nTransfer-Encoding: chunked\r\n",
            true,
        ),
        ("Transfer-Encoding: chunked\r\nContent-Length: 4\r\n", true),
        (
            "Content-Length: 4, 5\r\nTransfer-Encoding: chunked\r\n",
            true,
        ),
        ("", false),
        ("Content-Type: text/plain\r\n", false),
        // With another last coding, the end of the connection is the end of the body.
        ("Transfer-Encoding: gzip\r\n", false),
        ("Transfer-Encoding: chunked, gzip\r\n", false),
        (
            "Transfer-Encoding: chunked\r\nTransfer-Encoding: gzip\r\n",
            false,
        ),
        ("Transfer-Encoding: gzip\r\nContent-Length: 4\r\n", false),
        ("Transfer-Encoding: xchunked\r\n", false),
        ("Transfer-Encoding:\r\n", false),
        // Not 1 valid number.
        ("Content-Length: 4\r\nContent-Length: 5\r\n", false),
        ("Content-Length: 4\r\nContent-Length: 4\r\n", false),
        ("Content-Length: 4, 4\r\n", false),
        ("Content-Length: +4\r\n", false),
        ("Content-Length: -4\r\n", false),
        ("Content-Length: 4x\r\n", false),
        ("Content-Length:\r\n", false),
        ("Content-Length: 99999999999999999999\r\n", false),
        // Forms that 2 readers can understand in 2 ways.
        ("Content-Length: 4\n", false),
        ("X: 1\nContent-Length: 4\r\n", false),
        ("X: 1\r\n Content-Length: 4\r\n", false),
        ("Content-Length:\r\n 4\r\n", false),
        ("Content-Length : 4\r\n", false),
        ("X-Content-Length: 4\r\n", false),
        ("Content-Length\r\n", false),
    ];

    const HEADS: &[(&str, bool)] = &[
        ("HTTP/1.0 200 OK\r\nContent-Length: 4\r\n\r\n", true),
        (
            "HTTP/1.0 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n",
            false,
        ),
        ("HTTP/1.1 304 Not Modified\r\n\r\n", false),
        ("HTTP/1.1 200 OK\nContent-Length: 4\n\n", false),
        ("HTTP/1.1 101 Switching\r\nContent-Length: 4\r\n\r\n", false),
        (
            "HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 413 No\r\nContent-Length: 3\r\n\r\n",
            true,
        ),
        (
            "HTTP/1.1 100 Continue\r\nContent-Length: 3\r\n\r\nHTTP/1.1 200 OK\r\n\r\n",
            false,
        ),
        ("\r\nHTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\n", false),
        ("not HTTP\r\nContent-Length: 4\r\n\r\n", false),
    ];

    /// The verdict comes with the last byte of the head, however the head is cut into reads.
    #[test]
    fn a_length_or_chunks_show_the_end_of_an_answer() {
        let of_a_200 = FIELDS
            .iter()
            .map(|(fields, shows)| (format!("{OK}{fields}\r\n"), *shows));
        let whole = HEADS
            .iter()
            .map(|(head, shows)| ((*head).to_owned(), *shows));
        for (text, shows) in of_a_200.chain(whole) {
            for split in 0..text.len() {
                let (first, last) = text.as_bytes().split_at(split);
                let mut head = AnswerHead::default();
                assert_eq!(head.take(first), None, "{split} bytes of {text:?}");
                assert_eq!(head.take(last), Some(shows), "{text:?} cut at {split}");
            }
            let mut head = AnswerHead::default();
            let verdict = text.bytes().fold(None, |_, byte| head.take(&[byte]));
            assert_eq!(verdict, Some(shows), "1 byte at a time: {text:?}");
        }
    }

    /// Digits in 1 piece, with space around them. A LF would end the line.
    fn is_a_number_in_space(value: &[u8]) -> bool {
        let first = value.iter().position(u8::is_ascii_digit);
        let last = value.iter().rposition(u8::is_ascii_digit);
        first.zip(last).is_some_and(|(first, last)| {
            let mut around = value[..first].iter().chain(&value[last + 1..]);
            value[first..=last].iter().all(u8::is_ascii_digit)
                && around.all(|byte| b" \t\r\x0c".contains(byte))
        })
    }

    /// Every pair of bytes, and each of them with a digit behind it. A wrong yes hides a break of the
    /// origin, and a wrong no cuts the answer of a slow client.
    #[test]
    fn only_a_number_is_a_length() {
        for pair in 0..=u16::MAX {
            let [first, second] = pair.to_be_bytes();
            for value in [[first, second].as_slice(), &[first, second, b'7']] {
                let head = [b"HTTP/1.1 200 OK\r\nContent-Length:", value, b"\r\n\r\n"].concat();
                let is_length = is_a_number_in_space(value);
                assert_eq!(super::shows_its_end(&head), is_length, "{value:?}");
            }
        }
    }

    #[test]
    fn the_body_does_not_count_as_a_head() {
        let mut head = AnswerHead::default();
        let answer = format!("{OK}\r\nContent-Length: 4\r\n\r\n");
        assert_eq!(head.take(answer.as_bytes()), Some(false), "{answer:?}");
    }

    #[test]
    fn a_head_with_no_end_is_not_kept_for_ever() {
        let mut head = AnswerHead::default();
        let line = [b'x'; 1024];
        let reads = (1..=10 * HEAD_CAP / line.len()).find(|_| head.take(&line).is_some());
        assert_eq!(
            reads,
            Some(HEAD_CAP / line.len() + 1),
            "the cap is the limit"
        );
    }

    #[test]
    fn a_client_misses_an_answer_whose_head_is_cut() {
        for (bytes, is_cut) in [
            ("", true),
            ("HTTP/1.1 200 OK\r\nContent-Type: te", true),
            ("HTTP/1.1 100 Continue\r\n\r\n", true),
            ("raw", false),
        ] {
            let mut head = AnswerHead::default();
            assert_eq!(
                head.take(bytes.as_bytes()),
                None,
                "no head ends in {bytes:?}"
            );
            assert_eq!(head.is_cut(), is_cut, "{bytes:?}");
        }
    }
}
