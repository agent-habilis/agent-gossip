use habilis_network::protocol::MeshId;

use super::a2a_call_args::A2aCallArgs;
use super::a2a_call_request::A2aCallRequest;
use super::a2a_call_sugar::A2aCallSugar;
use super::tool_error::ToolError;

/// The JSON-RPC params of an `a2a_call`: the raw `params` when given, else the ones the
/// `text` / `task_id` / `label` sugar builds, as `agent-gossip a2a call` builds them. `approve`
/// is sugar too, so it is refused beside raw `params`, which would send it as a request for
/// changes.
pub(crate) fn a2a_call_params(
    mesh: &MeshId,
    args: &A2aCallArgs,
) -> Result<serde_json::Value, ToolError> {
    if let Some(params) = &args.params {
        if args.approve {
            return Err(ToolError::bad_argument(
                "`approve` works with `text` and `task_id`, not with raw `params`: leave `params` out",
            ));
        }
        return Ok(serde_json::Value::Object(params.clone()));
    }
    let task_id = args
        .task_id
        .as_deref()
        .map(|text| {
            crate::a2a::TaskId::from_uuid_str(text).ok_or_else(|| {
                ToolError::bad_argument(format!("task_id must be a task uuid, not {text:?}"))
            })
        })
        .transpose()?;
    let sugar = A2aCallSugar {
        mesh,
        text: args.text.as_deref(),
        task_id: task_id.as_ref(),
        label: args.label.as_deref(),
        approve: args.approve,
    };
    let request = A2aCallRequest::parse(&args.method, &sugar)
        .map_err(|error| ToolError::bad_argument(format!("{error:#}")))?;
    if matches!(request, A2aCallRequest::SendMessage { text, .. } if text.trim().is_empty()) {
        return Err(ToolError::bad_argument(blank_send_message(args)));
    }
    Ok(request.params())
}

/// Why a `SendMessage` with no `text` is refused: a blank task leg is never sent. A call with only a
/// `task_id` most likely meant to read that task.
fn blank_send_message(args: &A2aCallArgs) -> String {
    let hint = if args.task_id.is_some() {
        " To read that task instead, pass method \"GetTask\" with the task_id."
    } else {
        ""
    };
    format!(
        "{} needs a non-blank `text`: the brief of a new task, or the follow-up on `task_id`.{hint}",
        args.method
    )
}

#[cfg(test)]
mod tests {
    use habilis_network::protocol::MeshId;
    use serde_json::json;

    use super::{A2aCallArgs, a2a_call_params};

    fn args(value: serde_json::Value) -> A2aCallArgs {
        serde_json::from_value(value).expect("the test args are well formed")
    }

    #[test]
    fn a_send_message_without_text_is_refused_and_hints_get_task_when_a_task_id_came() {
        let mesh = MeshId::from("test");
        let error = a2a_call_params(&mesh, &args(json!({ "to": "worker" })))
            .expect_err("a blank task leg is never sent");
        assert!(error.text().contains("`text`"), "{}", error.text());
        let hinted = a2a_call_params(
            &mesh,
            &args(json!({ "to": "worker", "task_id": "8881d618-5743-4c4b-ba68-7eb51c91f4ed" })),
        )
        .expect_err("a task id alone opens no leg");
        assert!(
            hinted.text().contains("GetTask"),
            "a model that only gave a task id most likely meant to read it: {}",
            hinted.text()
        );
    }

    #[test]
    fn approve_beside_raw_params_is_refused() {
        let error = a2a_call_params(
            &MeshId::from("test"),
            &args(json!({
                "to": "worker",
                "task_id": "8881d618-5743-4c4b-ba68-7eb51c91f4ed",
                "approve": true,
                "params": { "message": { "role": "ROLE_USER" } },
            })),
        )
        .expect_err("the raw params would carry no approval");
        assert!(error.text().contains("`approve`"), "{}", error.text());
    }

    #[test]
    fn the_text_sugar_builds_an_a2a_message() {
        let params = a2a_call_params(
            &MeshId::from("test"),
            &args(json!({ "to": "worker", "text": "compute 10!", "label": "10!", "params": {} })),
        )
        .expect("text is a complete brief");
        assert!(
            params["message"]["messageId"].is_string(),
            "the server mints the message id the model would get wrong: {params}"
        );
    }
}
