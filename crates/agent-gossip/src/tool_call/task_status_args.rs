#[cfg(feature = "host")]
use rmcp::schemars;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "host", derive(schemars::JsonSchema))]
pub(crate) struct TaskStatusArgs {
    /// The task id (UUID) you're serving.
    pub(crate) task_id: String,
    /// The A2A task state: "working", "input-required" (a question for the initiator, never
    /// after `task_artifact`: the artifact already puts the task in review), "completed",
    /// "failed", "canceled", "rejected". While your result waits on review, send no
    /// "working" or "input-required": the initiator approves it or follows up.
    #[cfg_attr(feature = "host", schemars(extend("enum" = [
        "working",
        "input-required",
        "completed",
        "failed",
        "canceled",
        "rejected"
    ])))]
    pub(crate) state: String,
    /// The status message: a question, a completion summary, a failure
    /// reason. Required with state "working" (what changed since the last
    /// check-in).
    #[serde(
        default,
        deserialize_with = "crate::tool_call::blank_is_absent::blank_is_absent"
    )]
    pub(crate) note: Option<String>,
    /// Percent done, a whole number from 0 to 100. Required with state
    /// "working", rejected with any other state.
    #[serde(default)]
    #[cfg_attr(feature = "host", schemars(range(min = 0, max = 100)))]
    pub(crate) progress: Option<u8>,
    /// Whom the task waits on: "user" (your own user), or "initiator" to park it until the
    /// initiator's next leg when nothing is owed to it (a standing role, or no work until the
    /// initiator sends more; a question is state "input-required" instead). Only valid with state
    /// "working"; the next check-in clears it.
    #[serde(
        default,
        deserialize_with = "crate::tool_call::blank_is_absent::blank_is_absent"
    )]
    #[cfg_attr(feature = "host", schemars(extend("enum" = ["user", "initiator"])))]
    pub(crate) waiting_on: Option<String>,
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
