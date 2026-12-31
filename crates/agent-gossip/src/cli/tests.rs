use habilis_network::protocol::MeshId;
use serde_json::json;

use crate::a2a::TaskId;
use crate::tool_call::a2a_call_request::A2aCallRequest;
use crate::tool_call::a2a_call_sugar::A2aCallSugar;

const MESH: &str = "test";
const TASK: &str = "913f33fd-ef60-4dff-82f2-37bc1fd48bfe";

fn params(
    method: &str,
    text: Option<&str>,
    task_id: Option<&str>,
    label: Option<&str>,
) -> anyhow::Result<serde_json::Value> {
    let mesh = MeshId::from(MESH);
    let task_id: Option<TaskId> = task_id.map(|raw| raw.parse().expect("the test literal parses"));
    let request = A2aCallRequest::parse(
        method,
        &A2aCallSugar {
            mesh: &mesh,
            text,
            task_id: task_id.as_ref(),
            label,
            approve: false,
        },
    )?;
    Ok(request.params())
}

#[test]
fn a_task_method_with_a_task_id_sends_only_the_id() {
    for method in ["GetTask", "CancelTask", "SubscribeToTask"] {
        let sent = params(method, None, Some(TASK), None).expect("the test arguments are valid");
        assert_eq!(sent, json!({ "id": TASK }), "{method}");
    }
}

#[test]
fn a_task_method_without_a_task_id_is_an_error() {
    for method in ["GetTask", "CancelTask", "SubscribeToTask"] {
        let error = params(method, None, None, None)
            .expect_err("this method needs a task id")
            .to_string();
        assert_eq!(
            error,
            format!(
                "method {method} requires a task id (`--task-id` on the CLI, `task_id` in MCP)"
            ),
            "a method that needs a task id names the flag it needs"
        );
    }
}

#[test]
fn send_message_carries_text_task_id_and_label() {
    let sent = params("SendMessage", Some("hi"), Some(TASK), Some("name"))
        .expect("the test arguments are valid");
    let message = &sent["message"];
    assert_eq!(
        message["parts"][0]["text"], "hi",
        "the text becomes the message part"
    );
    assert_eq!(
        message["taskId"], TASK,
        "the task id is carried on the message"
    );
    assert_eq!(
        message["contextId"],
        MeshId::from(MESH).as_str(),
        "the context id is the mesh id"
    );
    assert_eq!(
        sent.as_object()
            .expect("the JSON value is an object in this test")
            .len(),
        1,
        "only the message is sent"
    );
}

#[test]
fn a_method_without_sugar_sends_an_empty_object() {
    let sent = params("ListTasks", None, None, None).expect("the test arguments are valid");
    assert_eq!(sent, json!({}), "an empty request sends an empty object");
}

/// A misspelled method (`get_task`) has no sugar, so its task id would be dropped and `{}` sent.
#[test]
fn sugar_given_to_a_method_without_sugar_is_refused() {
    for (text, task_id, label) in [
        (Some("hi"), None, None),
        (None, Some(TASK), None),
        (None, None, Some("label")),
    ] {
        let error = params("get_task", text, task_id, label)
            .expect_err("a method that takes no sugar must not drop it");
        assert!(
            error.to_string().contains("get_task"),
            "the error names the method: {error}"
        );
    }
}

/// The sugar of an approval: `method` with `text` on `task_id`, marked as approving.
fn approval(
    method: &str,
    text: Option<&str>,
    task_id: Option<&str>,
) -> anyhow::Result<serde_json::Value> {
    let mesh = MeshId::from(MESH);
    let task_id: Option<TaskId> = task_id.map(|raw| raw.parse().expect("the test literal parses"));
    let request = A2aCallRequest::parse(
        method,
        &A2aCallSugar {
            mesh: &mesh,
            text,
            task_id: task_id.as_ref(),
            label: None,
            approve: true,
        },
    )?;
    Ok(request.params())
}

/// An approval is a follow-up that carries `mesh:approve`; its text is a note for the record, and a
/// blank one says "approved".
#[test]
fn an_approval_is_a_marked_follow_up_whose_text_defaults_to_approved() {
    let sent = approval("SendMessage", None, Some(TASK))
        .expect("approving a named task is the case the flag is for");
    let message = &sent["message"];
    assert_eq!(message["metadata"]["mesh:approve"], true, "got: {sent}");
    assert_eq!(
        message["taskId"], TASK,
        "the worker finds the result to close by this id"
    );
    assert_eq!(
        message["parts"][0]["text"], "approved",
        "a blank approval says approved: {sent}"
    );
    let noted = approval("SendMessage", Some("ship it"), Some(TASK))
        .expect("a note rides along for the record");
    assert_eq!(
        noted["message"]["parts"][0]["text"], "ship it",
        "the record keeps what the initiator wrote"
    );
}

/// An approval closes a task, so it needs one, and it is a `SendMessage`, never a read.
#[test]
fn an_approval_needs_a_task_id_and_a_send_message() {
    let error = approval("SendMessage", Some("ok"), None)
        .expect_err("nothing names the result to close")
        .to_string();
    assert!(error.contains("needs the task id"), "got: {error}");
    let read_error = approval("GetTask", None, Some(TASK))
        .expect_err("GetTask only reads, so it has nothing to approve")
        .to_string();
    assert!(
        read_error.contains("approve is a follow-up of SendMessage"),
        "got: {read_error}"
    );
}
