use anyhow::Result;
use habilis_network::protocol::MeshId;

use super::a2a_call_sugar::A2aCallSugar;
use crate::a2a::status_update_params;

/// An `a2a call` request typed by method, so a task method cannot exist
/// without its task id.
pub(crate) enum A2aCallRequest<'caller> {
    SendMessage {
        mesh: &'caller MeshId,
        task_id: Option<&'caller crate::a2a::TaskId>,
        text: &'caller str,
        label: Option<&'caller str>,
    },
    TaskById {
        task_id: &'caller crate::a2a::TaskId,
    },
    /// A method the CLI has no sugar for; `--params` is its only input, so sugar given to it is
    /// refused rather than dropped: a misspelled `GetTask` would else send `{}`.
    Unsugared,
}

impl<'caller> A2aCallRequest<'caller> {
    pub(crate) fn parse(method: &str, sugar: &A2aCallSugar<'caller>) -> Result<Self> {
        let A2aCallSugar {
            mesh,
            text,
            task_id,
            label,
        } = *sugar;
        match method {
            "SendMessage" | "SendStreamingMessage" => Ok(Self::SendMessage {
                mesh,
                task_id,
                text: text.unwrap_or_default(),
                label,
            }),
            "GetTask" | "CancelTask" | "SubscribeToTask" => task_id
                .map(|task_id| Self::TaskById { task_id })
                .ok_or_else(|| anyhow::anyhow!(
                    "method {method} requires a task id (`--task-id` on the CLI, `task_id` in MCP)"
                )),
            _ if text.is_some() || task_id.is_some() || label.is_some() => Err(anyhow::anyhow!(
                "method {method} takes no text, task id or label: pass its params (`--params` on the CLI, `params` in MCP), or name a method that takes them (SendMessage, GetTask, CancelTask, SubscribeToTask)"
            )),
            _ => Ok(Self::Unsugared),
        }
    }

    pub(crate) fn params(&self) -> serde_json::Value {
        match *self {
            Self::SendMessage {
                mesh,
                task_id,
                text,
                label,
            } => {
                let message =
                    status_update_params::send_message_payload(mesh, task_id, text, label);
                serde_json::json!({ "message": message })
            }
            Self::TaskById { task_id } => serde_json::json!({ "id": task_id }),
            Self::Unsugared => serde_json::json!({}),
        }
    }
}
