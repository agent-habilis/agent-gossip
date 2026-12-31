use habilis_network::protocol::{MeshName, Nickname};
use tokio::sync::{mpsc, oneshot};

use crate::a2a::ipc_command::IpcCommand;
use crate::a2a::page_reply;
use crate::a2a::session_request::SessionRequest;

/// Sends the commands of a page to its node.
#[derive(Clone, Debug)]
pub struct BrowserCommands {
    sender: mpsc::Sender<SessionRequest>,
    name: MeshName,
}

impl BrowserCommands {
    pub(super) fn new(sender: mpsc::Sender<SessionRequest>, name: MeshName) -> Self {
        Self { sender, name }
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
        let command: IpcCommand = match serde_json::from_str(line) {
            Ok(command) => command,
            Err(error) => return page_reply::json_error(&format!("not a command: {error}")),
        };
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
