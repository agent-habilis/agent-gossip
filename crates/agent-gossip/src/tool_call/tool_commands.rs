use habilis_network::protocol::{MeshId, MessageBody};
use serde_json::Value;

use super::a2a_call_args::A2aCallArgs;
use super::a2a_call_params::a2a_call_params;
use super::fetch_messages_args::FetchMessagesArgs;
use super::parse_peer::parse_peer;
use super::parse_task_id::parse_task_id;
use super::parse_task_state::parse_task_state;
use super::send_broadcast_args::SendBroadcastArgs;
use super::send_msg_args::SendMsgArgs;
use super::task_artifact_args::TaskArtifactArgs;
use super::task_status_args::TaskStatusArgs;
use super::tool_error::ToolError;
use super::worker_leg_message::worker_leg_message;
use crate::a2a::broadcast_params::FilePath;
use crate::a2a::ipc_command::IpcCommand;
use crate::a2a::poll_read::PollRead;
use crate::a2a::status_update_params::Progress;
use crate::a2a::{Waiting, WorkerLeg};

fn message_body(text: &str) -> Result<MessageBody, ToolError> {
    MessageBody::try_new(text).map_err(|error| ToolError::bad_argument(error.to_string()))
}

pub(crate) fn broadcast(mesh: &MeshId, args: &SendBroadcastArgs) -> Result<IpcCommand, ToolError> {
    Ok(IpcCommand::Broadcast {
        mesh: mesh.clone(),
        body: message_body(&args.text)?,
    })
}

pub(crate) fn private_message(mesh: &MeshId, args: &SendMsgArgs) -> Result<IpcCommand, ToolError> {
    let body = message_body(&args.text)?;
    Ok(IpcCommand::Msg {
        mesh: mesh.clone(),
        to: parse_peer(&args.to)?,
        body,
    })
}

pub(crate) fn task_status(mesh: &MeshId, args: TaskStatusArgs) -> Result<IpcCommand, ToolError> {
    let task_id = parse_task_id(&args.task_id)?;
    let state = parse_task_state(&args.state)?;
    let progress = args
        .progress
        .map(Progress::try_from)
        .transpose()
        .map_err(ToolError::bad_argument)?;
    let named: Option<Waiting> = args
        .waiting_on
        .as_deref()
        .map(Waiting::parse_on)
        .transpose()
        .map_err(|_| ToolError::bad_argument(r#"waiting_on is "user" or "initiator""#))?;
    let leg = WorkerLeg::parse(state, args.note, progress, named.unwrap_or_default())
        .map_err(|error| ToolError::bad_argument(worker_leg_message(error)))?;
    Ok(IpcCommand::A2aStatus {
        mesh: mesh.clone(),
        task_id,
        leg,
    })
}

/// `file` is the file of `args` as the caller resolved it: only a caller with a file system has one.
pub(crate) fn task_artifact(
    mesh: &MeshId,
    args: TaskArtifactArgs,
    file: Option<FilePath>,
) -> Result<IpcCommand, ToolError> {
    let task_id = parse_task_id(&args.task_id)?;
    if args.text.trim().is_empty() && file.is_none() {
        return Err(ToolError::bad_argument(
            "an artifact needs a text or a file",
        ));
    }
    Ok(IpcCommand::A2aArtifact {
        mesh: mesh.clone(),
        task_id,
        text: args.text,
        file,
        file_name: args.file_name,
        file_mime: args.file_mime,
    })
}

pub(crate) fn a2a_call(mesh: &MeshId, args: A2aCallArgs) -> Result<IpcCommand, ToolError> {
    let to = parse_peer(&args.to)?;
    let params = a2a_call_params(mesh, &args)?;
    Ok(IpcCommand::A2aCall {
        mesh: mesh.clone(),
        to,
        method: args.method,
        params,
        timeout_secs: args.timeout_secs,
        file: None,
        file_name: None,
        file_mime: None,
    })
}

pub(crate) fn state_merge(mesh: &MeshId, merge: Value) -> IpcCommand {
    IpcCommand::StateMerge {
        mesh: mesh.clone(),
        merge,
    }
}

pub(crate) fn meta_merge(mesh: &MeshId, merge: Value) -> IpcCommand {
    IpcCommand::MetaMerge {
        mesh: mesh.clone(),
        merge,
    }
}

/// Only the agent's own cursor-less read moves the read cursor: a replay or a peek must not confirm
/// a batch that a plugin still has to deliver.
pub(crate) fn poll_read(args: &FetchMessagesArgs) -> PollRead {
    match (args.after, args.peek) {
        (None, false) if args.long => PollRead::Pull { id: rand::random() },
        (after, peek) => PollRead::new(after, args.long, peek),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::poll_read;
    use crate::a2a::poll_read::PollRead;

    /// The page commits its own reads, so it tests its rule against the same cases.
    #[test]
    fn only_a_long_read_from_the_cursor_is_committed() {
        let cases: Vec<Value> = serde_json::from_str(include_str!(
            "../../../../packages/web/webapp/lib/committing_reads.json"
        ))
        .expect("the file of the page is valid");
        for case in cases {
            let args = serde_json::from_value(case["input"].clone()).expect("each input parses");
            let commits = matches!(poll_read(&args), PollRead::Pull { .. });
            assert_eq!(Value::Bool(commits), case["commits"], "{}", case["input"]);
        }
    }
}
