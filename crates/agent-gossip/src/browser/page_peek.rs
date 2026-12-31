/// One read of the page's own reader.
#[derive(Debug)]
pub struct PagePeek {
    /// The events, as the JSON array of a read. A chat line has no body in it, only `body_at`.
    pub events: String,
    /// The chat bodies, each at the `body_at` of its line.
    pub bodies: Vec<String>,
}
