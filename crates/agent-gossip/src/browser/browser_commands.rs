use habilis_network::protocol::{MeshId, MeshName, MessageBody, Nickname};
use tokio::sync::{mpsc, oneshot};

use super::page_peek::PagePeek;
use super::page_tool::PageTool;
use super::tool_reply::ToolReply;
use crate::a2a::ipc_command::IpcCommand;
use crate::a2a::session_request::SessionRequest;
use crate::a2a::{page_reply, surfaced_event};

/// Sends the commands of a page to its node.
#[derive(Clone, Debug)]
pub struct BrowserCommands {
    sender: mpsc::Sender<SessionRequest>,
    name: MeshName,
    mesh: MeshId,
}

impl BrowserCommands {
    pub(super) fn new(sender: mpsc::Sender<SessionRequest>, name: MeshName, mesh: MeshId) -> Self {
        Self { sender, name, mesh }
    }

    /// Run 1 tool of the MCP server, with its arguments as JSON, and answer with its JSON. Each
    /// failure is an answer with `"ok": false`.
    pub async fn tool(&self, name: &str, args: &str) -> ToolReply {
        let tool = PageTool {
            commands: self,
            mesh: &self.mesh,
        };
        tool.run(name, args).await
    }

    /// The nicknames of the other members, as the roster of this node lists them. It asks no peer,
    /// so a page can call it on each tick.
    pub async fn roster(&self) -> impl Iterator<Item = Nickname> {
        let (response, answer) = oneshot::channel();
        let request = SessionRequest::Peers { response };
        let sent = self.sender.send(request).await;
        let snapshot = match sent {
            Ok(()) => answer.await.ok(),
            Err(_) => None,
        };
        let peers = snapshot.into_iter().flat_map(|snapshot| snapshot.peers);
        peers.map(|entry| entry.nickname)
    }

    /// Run 1 command, given as the JSON line that the CLI sends its daemon, and answer with the
    /// JSON of the daemon. Each failure is an answer with `"ok": false`.
    pub async fn run(&self, line: &str) -> String {
        match serde_json::from_str(line) {
            Ok(command) => self.dispatch(command).await,
            Err(error) => page_reply::json_error(&why_refused(line, &error)),
        }
    }

    /// What is past `after`, or past the cursor of the node, for the page's own reader, which
    /// marks nothing read: the JSON array of the events, with each chat body out of its line and
    /// in the list beside it, at the line's `body_at`.
    ///
    /// # Errors
    /// The node is gone.
    pub async fn peek(&self, after: Option<u64>) -> Result<PagePeek, String> {
        let (response, answer) = oneshot::channel();
        let request = SessionRequest::PagePeek { after, response };
        if self.sender.send(request).await.is_err() {
            return Err("this client has left the gossip".to_owned());
        }
        let batch = answer
            .await
            .map_err(|_| "this client left the gossip before it answered".to_owned())?;
        let (events, bodies) = surfaced_event::render_beside_bodies(&batch);
        Ok(PagePeek { events, bodies })
    }

    /// Broadcast `text` for the person at the page. The answer is the JSON `{id}`, with
    /// `waits_for_peer` when no peer is there yet and `not_reached` when peers gained nothing.
    /// The record of the message is not in it: the page has the text, and writing a large one as
    /// JSON holds the page for long.
    ///
    /// # Errors
    /// The reason why the message was not accepted.
    pub async fn broadcast(&self, text: &str) -> Result<String, String> {
        let body = MessageBody::try_new(text).map_err(|error| error.to_string())?;
        let (response, answer) = oneshot::channel();
        let request = SessionRequest::Broadcast { body, response };
        if self.sender.send(request).await.is_err() {
            return Err("this client has left the gossip".to_owned());
        }
        let accepted = answer
            .await
            .map_err(|_| "this client left the gossip before it answered".to_owned())?
            .map_err(|error| error.to_string())?;
        let mut receipt = serde_json::json!({ "id": accepted.id });
        if accepted.waits_for_peer {
            receipt["waits_for_peer"] = true.into();
        }
        if !accepted.not_reached.is_empty() {
            receipt["not_reached"] = serde_json::json!(accepted.not_reached);
        }
        Ok(receipt.to_string())
    }

    /// Run 1 command that is already built. It is not written as JSON and read again, which holds
    /// the page for long when the command carries a large body.
    pub(super) async fn dispatch(&self, command: IpcCommand) -> String {
        let (response, answer) = oneshot::channel();
        let request = SessionRequest::Command {
            command,
            name: self.name.clone(),
            response,
        };
        if self.sender.send(request).await.is_err() {
            return page_reply::json_error("this client has left the gossip");
        }
        answer.await.unwrap_or_else(|_| {
            page_reply::json_error("this client left the gossip before it answered")
        })
    }
}

/// A command whose text is refused says why the text is, as the CLI does. A line that is no command
/// says that first.
fn why_refused(line: &str, error: &serde_json::Error) -> String {
    let parsed: Option<serde_json::Value> = serde_json::from_str(line).ok();
    let body = parsed
        .as_ref()
        .and_then(|value| value.get("body")?.as_str());
    let refused_text = body.and_then(|text| MessageBody::try_new(text).err());
    refused_text.map_or_else(
        || format!("not a command: {error}"),
        |reason| reason.to_string(),
    )
}
