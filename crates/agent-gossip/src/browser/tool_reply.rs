/// What a tool of the page answers, and what commits its read.
#[derive(Debug)]
#[non_exhaustive]
pub struct ToolReply {
    /// The JSON the agent gets.
    pub answer: String,
    /// The command that marks what a long read gave as read. The page runs it once it could read
    /// the answer, so that a call that fails before that consumes nothing. A page learns of no
    /// cancel, so a call that the agent gave up on is committed all the same.
    pub confirm: Option<String>,
}
