/// The most of a response body that the check reads. A real answer is about
/// 100 bytes; a server that sends more is not ours.
pub(super) const MAX_BODY_BYTES: usize = 4096;

/// The body of `response`, or `None` when it is longer than
/// [`MAX_BODY_BYTES`]. The cap is enforced while reading: a declared length
/// over it is refused before a byte is read, and a body with no length stops
/// at the first chunk that passes it. `bytes()` would buffer the whole body
/// first, and so would defeat the cap.
pub(super) async fn read_capped_body(mut response: reqwest::Response) -> Option<Vec<u8>> {
    if response
        .content_length()
        .is_some_and(|length| length > MAX_BODY_BYTES as u64)
    {
        return None;
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if body.len() + chunk.len() > MAX_BODY_BYTES {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    Some(body)
}
