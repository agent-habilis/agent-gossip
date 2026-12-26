//! The frame of an IPC request and of the info answer: the IPC number of each side.

use habilis_network::protocol::MeshId;
use habilis_network::runtime::ipc::Addressed;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::a2a::ipc_command::IpcCommand;
use crate::cli::info_response::InfoResponse;

/// The number of the IPC: the requests of [`IpcCommand`] and the answers of the daemon. It moves only when they
/// change. The test `the_wire_of_the_ipc_has_this_number` fails for a changed request and a changed info answer.
/// Move it by hand for a changed field of another answer: no test sees that.
pub(crate) const IPC_VERSION: u32 = 2;

/// A request as a client writes it.
#[derive(Serialize)]
pub(crate) struct Numbered<'command> {
    ipc: u32,
    #[serde(flatten)]
    command: &'command IpcCommand,
}

impl<'command> Numbered<'command> {
    pub(crate) fn new(command: &'command IpcCommand) -> Self {
        Self {
            ipc: IPC_VERSION,
            command,
        }
    }
}

impl Addressed for Numbered<'_> {
    fn mesh_id(&self) -> Option<&MeshId> {
        self.command.mesh_id()
    }
}

/// A request as the daemon reads it. The number comes before the command: the command of another number is not
/// parsed, so a name that this daemon does not know reads the refusal too.
pub(crate) enum IpcFrame {
    Command(IpcCommand),
    OtherVersion(Option<u64>),
}

impl<'de> Deserialize<'de> for IpcFrame {
    fn deserialize<Source: Deserializer<'de>>(deserializer: Source) -> Result<Self, Source::Error> {
        use serde::de::Error as _;

        let request = Value::deserialize(deserializer)?;
        let theirs = request.get("ipc").and_then(Value::as_u64);
        // Each version asks a daemon who it is, so `info` has no number to match.
        let is_info = request.get("command").and_then(Value::as_str) == Some("info");
        if !is_info && theirs != Some(u64::from(IPC_VERSION)) {
            return Ok(Self::OtherVersion(theirs));
        }
        IpcCommand::deserialize(&request)
            .map(Self::Command)
            .map_err(Source::Error::custom)
    }
}

/// What a caller reads when the daemon and it have different numbers, or one has none. The agent has 1 cure.
pub(crate) fn other_version(daemon: Option<u64>, caller: Option<u64>) -> String {
    let numbers = daemon
        .zip(caller)
        .map_or_else(String::new, |(daemon, caller)| {
            format!(" (the daemon has IPC {daemon}, this program has IPC {caller})")
        });
    format!(
        "the daemon of this gossip is from another version of agent-gossip{numbers}: leave the gossip, then join it again, and restart the session of your agent"
    )
}

/// The refusal of a client for a daemon whose `info` names `daemon`, or `None` when it can use it. A daemon
/// with no number cannot refuse a request, so no client asks for work before it judged the number.
pub(crate) fn refusal_to_use(daemon: Option<u64>) -> Option<String> {
    let own = Some(u64::from(IPC_VERSION));
    (daemon != own).then(|| other_version(daemon, own))
}

/// The line that answers `info`.
pub(crate) fn info_answer(info: &InfoResponse) -> String {
    let mut answer = serde_json::json!(info);
    answer["ok"] = true.into();
    answer.to_string()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use habilis_network::protocol::{MeshId, MessageBody, Nickname};

    use super::{IPC_VERSION, IpcFrame, Numbered, info_answer};
    use crate::a2a::after::After;
    use crate::a2a::ipc_command::IpcCommand;
    use crate::a2a::poll_read::PollRead;
    use crate::a2a::{TaskId, TaskState, Waiting, WorkerLeg};
    use crate::cli::info_response::InfoResponse;

    /// 1 request of each kind, and 1 `poll` of each read, with each optional field set.
    fn requests() -> Vec<IpcCommand> {
        let mesh = MeshId::from("test");
        let task_id = TaskId::from("550e8400-e29b-41d4-a716-446655440000");
        let leg = WorkerLeg::parse(
            TaskState::Working,
            Some("note".to_owned()),
            Some("40".parse().expect("40 is a valid progress")),
            Waiting::User,
        )
        .expect("a full check-in parses");
        let reads = [
            PollRead::Bell,
            PollRead::Drain,
            PollRead::Pull { id: 1 },
            PollRead::Take { id: 1 },
            PollRead::Read {
                after: "0000000000000001.1".parse().expect("a cursor"),
                long: true,
            },
            PollRead::Peek {
                after: Some(After::Start),
                long: true,
            },
            PollRead::Watch,
        ];
        let mut requests: Vec<IpcCommand> = reads
            .into_iter()
            .map(|read| IpcCommand::Poll {
                mesh: mesh.clone(),
                read,
            })
            .collect();
        requests.extend([
            IpcCommand::Broadcast {
                mesh: mesh.clone(),
                body: MessageBody::from("text"),
            },
            IpcCommand::Msg {
                mesh: mesh.clone(),
                to: Nickname::from("peer"),
                body: MessageBody::from("text"),
            },
            IpcCommand::Ack {
                mesh: mesh.clone(),
                through: "0000000000000001.1".parse().expect("a cursor"),
            },
            IpcCommand::WithdrawPull {
                mesh: mesh.clone(),
                id: 1,
            },
            IpcCommand::TaskList { mesh: mesh.clone() },
            IpcCommand::Ping {
                mesh: mesh.clone(),
                wait: true,
            },
            IpcCommand::A2aStatus {
                mesh: mesh.clone(),
                task_id: task_id.clone(),
                leg,
            },
            IpcCommand::A2aArtifact {
                mesh: mesh.clone(),
                task_id,
                text: String::from("text"),
                file: Some("/file".into()),
                file_name: Some(String::from("name")),
                file_mime: Some(String::from("mime")),
            },
            IpcCommand::Peers { mesh: mesh.clone() },
            IpcCommand::StateMerge {
                mesh: mesh.clone(),
                merge: serde_json::json!({"key": "value"}),
            },
            IpcCommand::StateGet { mesh: mesh.clone() },
            IpcCommand::MetaMerge {
                mesh: mesh.clone(),
                merge: serde_json::json!({"key": "value"}),
            },
            IpcCommand::MetaGet { mesh: mesh.clone() },
            IpcCommand::Topology { mesh: mesh.clone() },
            IpcCommand::A2aCall {
                mesh: mesh.clone(),
                to: Nickname::from("peer"),
                method: "method".to_owned(),
                params: serde_json::json!({"key": "value"}),
                timeout_secs: 1,
                file: Some("/file".into()),
                file_name: Some("name".to_owned()),
                file_mime: Some("mime".to_owned()),
            },
            IpcCommand::Info,
            IpcCommand::Invite { mesh, ttl: 1 },
        ]);
        requests
    }

    fn lines() -> Vec<String> {
        requests()
            .iter()
            .map(|command| {
                serde_json::to_string(&Numbered::new(command))
                    .expect("a test value serializes to JSON")
            })
            .collect()
    }

    #[test]
    fn the_wire_of_the_ipc_has_this_number() {
        let info = info_answer(&InfoResponse {
            gossip: "test".to_owned(),
            name: "name".to_owned(),
            nickname: "nickname".to_owned(),
            peer_count: 1,
            pid: 1,
            unread: 1,
            superseded_by: Some(1),
            ipc: Some(u64::from(IPC_VERSION)),
        });
        let wire = format!("{}\n{info}\n", lines().join("\n"));

        assert_eq!(
            wire,
            include_str!("ipc_wire.jsonl"),
            "a changed request or info answer moves IPC_VERSION, then the file takes the new lines"
        );
    }

    #[test]
    fn the_wire_file_has_each_request() {
        let refusal = serde_json::from_str::<IpcCommand>(r#"{"command":"?"}"#)
            .expect_err("no request has this name")
            .to_string();
        // The refusal of serde names the unknown tag and then each known one, each between backticks.
        let quoted = refusal.split('`').skip(3).step_by(2);
        let known: BTreeSet<String> = quoted.map(str::to_owned).collect();
        let shown: BTreeSet<String> = lines()
            .iter()
            .map(|line| {
                let line: serde_json::Value =
                    serde_json::from_str(line).expect("the line comes from the test itself");
                line["command"].as_str().unwrap_or_default().to_owned()
            })
            .collect();

        assert_eq!(
            shown, known,
            "a new request needs a line here, and it moves IPC_VERSION"
        );
    }

    #[test]
    fn each_line_of_a_client_is_read_as_its_command() {
        for line in lines() {
            let frame: IpcFrame = serde_json::from_str(&line).expect("the daemon reads each line");

            assert!(
                matches!(frame, IpcFrame::Command(_)),
                "the number of this program is read as its own: {line}"
            );
        }
    }
}
