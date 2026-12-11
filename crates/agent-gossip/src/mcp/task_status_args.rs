use rmcp::schemars;
use serde::Deserialize;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub(crate) struct TaskStatusArgs {
    /// Target gossip id or unique prefix. Omit when only one gossip daemon is active.
    #[serde(default, deserialize_with = "super::blank_is_absent::blank_is_absent")]
    pub(crate) gossip: Option<String>,
    /// The task id (UUID) you're serving.
    pub(crate) task_id: String,
    /// The A2A task state: "working", "input-required" (a question, or
    /// "please review" after an artifact), "completed", "failed", "canceled", "rejected".
    #[schemars(extend("enum" = [
        "working",
        "input-required",
        "completed",
        "failed",
        "canceled",
        "rejected"
    ]))]
    pub(crate) state: String,
    /// The status message: a question, a completion summary, a failure
    /// reason. Required with state "working" (what changed since the last
    /// check-in).
    #[serde(default, deserialize_with = "super::blank_is_absent::blank_is_absent")]
    pub(crate) note: Option<String>,
    /// Percent done, a whole number from 0 to 100. Required with state
    /// "working", rejected with any other state.
    #[serde(default)]
    #[schemars(range(min = 0, max = 100))]
    pub(crate) progress: Option<u8>,
    /// Set to true when the task waits on your own user. Only valid with state "working";
    /// the next check-in clears it.
    #[serde(default)]
    pub(crate) waiting_on_user: bool,
}

#[cfg(test)]
mod tests {
    use super::TaskStatusArgs;

    /// A blank note says nothing: the leg is sent with no status message, and a `working` leg is
    /// refused for the missing note as when it is left out.
    #[test]
    fn a_blank_note_reads_as_left_out() {
        let args: TaskStatusArgs = serde_json::from_value(serde_json::json!({
            "task_id": "8881d618-5743-4c4b-ba68-7eb51c91f4ed",
            "state": "completed",
            "note": "",
        }))
        .expect("a string is a valid note, whatever it holds");
        assert_eq!(
            args.note, None,
            "a leg with an empty status message must not be sent"
        );
    }
}
