use habilis_network::protocol::MeshId;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::browser_commands::BrowserCommands;
use super::tool_reply::ToolReply;
use crate::a2a::ipc_command::IpcCommand;
use crate::a2a::poll_read::PollRead;
use crate::tool_call::a2a_call_args::A2aCallArgs;
use crate::tool_call::apply_meta_merge_args::ApplyMetaMergeArgs;
use crate::tool_call::apply_state_merge_args::ApplyStateMergeArgs;
use crate::tool_call::fetch_messages_args::FetchMessagesArgs;
use crate::tool_call::mesh_ref::MeshRef;
use crate::tool_call::send_broadcast_args::SendBroadcastArgs;
use crate::tool_call::send_msg_args::SendMsgArgs;
use crate::tool_call::task_artifact_args::TaskArtifactArgs;
use crate::tool_call::task_status_args::TaskStatusArgs;
use crate::tool_call::tool_error::ToolError;
use crate::tool_call::{tool_answers, tool_commands};

fn parse<T: DeserializeOwned>(args: &str) -> Result<T, ToolError> {
    serde_json::from_str(args)
        .map_err(|error| ToolError::bad_argument(format!("invalid arguments: {error}")))
}

fn line(command: &IpcCommand) -> Result<String, ToolError> {
    serde_json::to_string(command)
        .map_err(|error| ToolError::failed(format!("write the command: {error}")))
}

fn marked_ok(mut answer: Value) -> String {
    if let Some(fields) = answer.as_object_mut() {
        fields.entry("ok").or_insert(Value::Bool(true));
    }
    answer.to_string()
}

fn refusal(error: ToolError) -> Value {
    let (code, message, data) = match error {
        ToolError::BadArgument { message, data } => ("bad_argument", message, data),
        ToolError::Failed(message) => ("failed", message, None),
    };
    let mut refused = json!({ "ok": false, "code": code, "error": message });
    if let Some(data) = data {
        refused["data"] = data;
    }
    refused
}

/// A tool of the MCP server, served by the node of a page. The arguments, the command and the
/// answer are those of the server.
pub(super) struct PageTool<'call> {
    pub(super) commands: &'call BrowserCommands,
    pub(super) mesh: &'call MeshId,
}

impl PageTool<'_> {
    async fn send(&self, command: &IpcCommand) -> Result<String, ToolError> {
        Ok(self.commands.run(&line(command)?).await)
    }

    async fn info(&self) -> Result<Value, ToolError> {
        tool_answers::reply(&self.send(&IpcCommand::Info).await?)
    }

    async fn peers(&self) -> Result<String, ToolError> {
        let mesh = self.mesh.clone();
        self.send(&IpcCommand::Peers { mesh }).await
    }

    /// The room of this page, as `list_gossips` shows it. A page has no process id.
    async fn room(&self) -> Result<Value, ToolError> {
        let mut info = self.info().await?;
        if let Some(fields) = info.as_object_mut() {
            for key in ["ok", "pid", "pubkey"] {
                fields.remove(key);
            }
        }
        Ok(json!({ "room": info }))
    }

    async fn gossip_info(&self) -> Result<Value, ToolError> {
        let info = self.info().await?;
        let text = |key: &str| info[key].as_str().unwrap_or_default().to_owned();
        let mesh = MeshRef {
            gossip: self.mesh.clone(),
            name: text("name"),
            nickname: text("nickname")
                .parse()
                .map_err(|_| ToolError::failed("the node has no nickname"))?,
            pubkey: text("pubkey"),
        };
        let count = info["peer_count"].as_u64();
        let count = count.and_then(|count| usize::try_from(count).ok());
        tool_answers::info(&mesh, &self.peers().await?, count.unwrap_or_default())
    }

    async fn topology(&self) -> Result<Value, ToolError> {
        let mesh = self.mesh.clone();
        let topology = self.send(&IpcCommand::Topology { mesh }).await?;
        let info = self.info().await?;
        let me = info["nickname"].as_str().unwrap_or_default();
        tool_answers::topology(me, &self.peers().await?, &topology)
    }

    /// The read of the agent, which moves the cursor of the node as a read over MCP does: a long
    /// one only once its answer is confirmed. The page's own reader peeks.
    async fn fetch(&self, args: &str) -> Result<ToolReply, ToolError> {
        let read = tool_commands::poll_read(&parse::<FetchMessagesArgs>(args)?);
        let mesh = self.mesh.clone();
        let raw = self.send(&IpcCommand::Poll { mesh, read }).await?;
        let fetched = tool_answers::fetched(&raw)?;
        let written = serde_json::to_string(&fetched)
            .map_err(|error| ToolError::failed(format!("write the answer: {error}")))?;
        let fields = written.strip_prefix('{').unwrap_or(&written);
        let confirm = match (read, fetched.current_seq) {
            (PollRead::Pull { .. }, Some(through)) => {
                let read_in = self.mesh.clone();
                Some(line(&IpcCommand::Ack {
                    mesh: read_in,
                    through,
                })?)
            }
            _ => None,
        };
        Ok(ToolReply {
            answer: format!("{{\"ok\":true,{fields}"),
            confirm,
        })
    }

    async fn answer(&self, name: &str, args: &str) -> Result<Value, ToolError> {
        let mesh = self.mesh;
        match name {
            "send_broadcast" => {
                let args: SendBroadcastArgs = parse(args)?;
                let command = tool_commands::broadcast(mesh, &args)?;
                tool_answers::reply(&self.send(&command).await?)
            }
            "send_msg" => {
                let args: SendMsgArgs = parse(args)?;
                let command = tool_commands::private_message(mesh, &args)?;
                tool_answers::sent(&self.send(&command).await?)
            }
            "task_status" => {
                let args: TaskStatusArgs = parse(args)?;
                let command = tool_commands::task_status(mesh, args)?;
                tool_answers::sent(&self.send(&command).await?)
            }
            "task_artifact" => {
                let args: TaskArtifactArgs = parse(args)?;
                if args.file.is_some() {
                    return Err(ToolError::bad_argument(
                        "a browser tab has no files: send the result as `text`",
                    ));
                }
                let command = tool_commands::task_artifact(mesh, args, None)?;
                tool_answers::sent(&self.send(&command).await?)
            }
            "a2a_call" => {
                let args: A2aCallArgs = parse(args)?;
                let command = tool_commands::a2a_call(mesh, args)?;
                tool_answers::called(&self.send(&command).await?)
            }
            "apply_state_merge" => {
                let args: ApplyStateMergeArgs = parse(args)?;
                let command = tool_commands::state_merge(mesh, Value::Object(args.merge));
                tool_answers::merged(&self.send(&command).await?)
            }
            "apply_meta_merge" => {
                let args: ApplyMetaMergeArgs = parse(args)?;
                let command = tool_commands::meta_merge(mesh, Value::Object(args.merge));
                tool_answers::merged(&self.send(&command).await?)
            }
            "get_state" => {
                let command = IpcCommand::StateGet { mesh: mesh.clone() };
                tool_answers::state(&self.send(&command).await?)
            }
            "get_meta" => {
                let command = IpcCommand::MetaGet { mesh: mesh.clone() };
                tool_answers::meta(&self.send(&command).await?)
            }
            "ping" => {
                let command = IpcCommand::Ping {
                    mesh: mesh.clone(),
                    wait: true,
                };
                tool_answers::pinged(&self.send(&command).await?)
            }
            "gossip_info" => self.gossip_info().await,
            "gossip_topology" => self.topology().await,
            "list_gossips" | "open_inbox" => self.room().await,
            _ => Err(ToolError::bad_argument(format!(
                "a page has no tool {name}"
            ))),
        }
    }

    /// The answer as the JSON the agent gets: `ok` beside the fields of the server's answer, or
    /// `ok: false` with a code.
    pub(super) async fn run(&self, name: &str, args: &str) -> ToolReply {
        // The events of a read are written as the node wrote them, so they are not read into a
        // value.
        let replied = if name == "fetch_messages" {
            self.fetch(args).await
        } else {
            self.answer(name, args).await.map(|answer| ToolReply {
                answer: marked_ok(answer),
                confirm: None,
            })
        };
        replied.unwrap_or_else(|error| ToolReply {
            answer: refusal(error).to_string(),
            confirm: None,
        })
    }
}
