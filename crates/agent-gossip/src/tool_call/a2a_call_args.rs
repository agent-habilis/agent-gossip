#[cfg(feature = "host")]
use rmcp::schemars;
use serde::Deserialize;
use serde_json::{Map, Value};

use super::default_a2a_timeout_secs;

#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "host", derive(schemars::JsonSchema))]
pub(crate) struct A2aCallArgs {
    /// The peer to call: its bare nickname (a current peer).
    pub(crate) to: String,
    /// The A2A JSON-RPC method (default "`SendMessage`"). "`CancelTask`" (a task you're a party
    /// to) runs on your own daemon, which sends the peer the canceled leg. The peer serves a safe
    /// subset: "`GetTask`" (only for a task you're a party to),
    /// "`ListTasks`" (only the tasks you share with that peer),
    /// "mesh/state.get", "mesh/meta.get", and "`SendMessage`"
    /// directed at the peer (it ingests the message and returns the Task).
    #[serde(default = "default_method")]
    #[cfg_attr(feature = "host", schemars(extend("enum" = [
        "SendMessage",
        "SendStreamingMessage",
        "GetTask",
        "CancelTask",
        "ListTasks",
        "SubscribeToTask",
        "mesh/state.get",
        "mesh/meta.get"
    ])))]
    pub(crate) method: String,
    /// The task brief or follow-up text for "`SendMessage`": the server builds the A2A
    /// Message. Prefer it to `params`.
    #[serde(
        default,
        deserialize_with = "crate::tool_call::blank_is_absent::blank_is_absent"
    )]
    pub(crate) text: Option<String>,
    /// The task id (uuid): the follow-up target for "`SendMessage`" (omit to open a new
    /// task), or the task for "`GetTask`" / "`CancelTask`".
    #[serde(
        default,
        deserialize_with = "crate::tool_call::blank_is_absent::blank_is_absent"
    )]
    pub(crate) task_id: Option<String>,
    /// A one-line name for a new task, shown to both parties.
    #[serde(
        default,
        deserialize_with = "crate::tool_call::blank_is_absent::blank_is_absent"
    )]
    pub(crate) label: Option<String>,
    /// Set to true on a follow-up (`task_id`) that approves the worker's result in review: the
    /// worker's daemon completes the task, with no turn of the worker's agent. The `text` is then
    /// only a note for the record (default "approved"): an approval cannot ask for anything, so to
    /// ask for changes send a follow-up without it. Refused beside `params`.
    #[serde(default)]
    pub(crate) approve: bool,
    /// The raw JSON-RPC params object, only for what `text` / `task_id` / `label` cannot say.
    /// Overrides them. For "`SendMessage`": `{"message": {"messageId": "<uuid>", "role":
    /// "user", "parts": [{"kind": "text", "text": "..."}]}}`; for "`GetTask`": `{"id":
    /// "<task uuid>"}`. Leave it out otherwise: an empty object counts as left out.
    #[serde(
        default,
        deserialize_with = "crate::tool_call::object_arg::optional_object_or_json_text"
    )]
    pub(crate) params: Option<Map<String, Value>>,
    /// How long to wait for the peer's response, in seconds.
    #[serde(default = "default_a2a_timeout_secs")]
    pub(crate) timeout_secs: u64,
}

fn default_method() -> String {
    "SendMessage".to_owned()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::A2aCallArgs;

    #[test]
    fn params_sent_as_json_text_reads_as_the_object() {
        let args: A2aCallArgs = serde_json::from_value(json!({
            "to": "worker",
            "method": "GetTask",
            "params": "{\"id\": \"8881d618-5743-4c4b-ba68-7eb51c91f4ed\"}",
        }))
        .expect("a JSON text object is accepted");
        let params = args.params.expect("params are kept");
        assert_eq!(
            params["id"], "8881d618-5743-4c4b-ba68-7eb51c91f4ed",
            "the decoded object reaches the daemon"
        );
    }

    #[test]
    fn empty_params_never_override_the_text() {
        for params in [json!({}), json!("{}"), json!(""), json!("null")] {
            let args: A2aCallArgs = serde_json::from_value(json!({
                "to": "worker",
                "text": "compute 10!",
                "params": params,
            }))
            .expect("a filler params is accepted");
            assert!(args.params.is_none(), "{params} leaves the sugar in charge");
        }
    }

    /// A weak model fills each unused field with `""`. A method with no sugar refuses sugar, so
    /// a blank `text` must read as no text, as the blank `task_id` and `label` do.
    #[test]
    fn blank_sugar_reads_as_left_out() {
        let args: A2aCallArgs = serde_json::from_value(json!({
            "to": "worker",
            "method": "ListTasks",
            "text": "",
            "task_id": "",
            "label": " ",
        }))
        .expect("blank strings are accepted");
        assert!(
            args.text.is_none() && args.task_id.is_none() && args.label.is_none(),
            "every blank sugar field is left out: {args:?}"
        );
    }

    #[test]
    fn the_method_defaults_to_send_message() {
        let args: A2aCallArgs = serde_json::from_value(json!({ "to": "worker", "text": "hi" }))
            .expect("text alone is a call");
        assert_eq!(
            args.method, "SendMessage",
            "a call with no method opens a task"
        );
        assert!(
            args.params.is_none(),
            "the sugar builds the params, not the caller"
        );
    }
}
