/// What a tool of the page answers, and what commits its read.
#[derive(Debug)]
#[non_exhaustive]
pub struct ToolReply {
    /// The JSON the agent gets.
    pub answer: String,
    /// The command that marks what a long read gave as read. The page runs it once the agent has
    /// the answer, so that a call that is dropped before consumes nothing.
    pub confirm: Option<String>,
}
