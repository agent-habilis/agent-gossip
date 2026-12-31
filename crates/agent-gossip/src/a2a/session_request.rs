use anyhow::Result;
use habilis_network::embed::RosterSnapshot;
#[cfg(not(feature = "host"))]
use habilis_network::protocol::MeshName;
use habilis_network::protocol::messages::Authored;
use habilis_network::protocol::{AuthorKey, MessageBody, Nickname, ShardGroup};
use tokio::sync::{mpsc, oneshot};

use crate::a2a::TaskId;
#[cfg(feature = "adversarial")]
use crate::a2a::TaskState;
use crate::a2a::broadcast_params::FileRef;
use crate::a2a::broadcast_queue::Accepted;
#[cfg(not(feature = "host"))]
use crate::a2a::ipc_command::IpcCommand;
use crate::a2a::ipc_command::MetaView;
use crate::a2a::surfaced_event::PollBatch;

#[cfg(feature = "adversarial")]
pub(crate) enum TaskProbe {
    /// Drop the next `count` task legs that arrive (a beat is not a leg), as a lossy overlay would.
    DropLegs {
        count: usize,
        response: oneshot::Sender<()>,
    },
    /// The state of the task in the own record of this node, with no word to the peer.
    StateOf {
        task_id: TaskId,
        response: oneshot::Sender<Option<TaskState>>,
    },
}

/// Why the broadcast queue asks for a turn.
#[derive(Debug)]
pub(crate) enum QueueTurn {
    /// The next batch of a split broadcast is due.
    NextBatch,
    /// The room for the next broadcast changed while the queue waited for it.
    RoomChanged,
    /// The last shard that `peer` asked for is off: the next one is due.
    ServeShard {
        peer: AuthorKey,
        group: ShardGroup,
        index: u32,
        /// Whether the peer took the shard.
        taken: bool,
    },
    /// The asks that could not start are due for another try.
    RetryAsks,
    /// A look at the body that settles is due.
    Settle,
}

/// A typed in-process request from an in-process session to the event
/// loop — the shared alternative to the CLI's `IpcCommand`-over-socket
/// (which must serialize). `Send` broadcasts a message and echoes back the
/// canonical [`Message`](crate::Message); `Poll` reads the buffered history after a cursor.
#[cfg_attr(
    not(feature = "host"),
    expect(
        dead_code,
        reason = "a page asks only with `Command`; the typed requests are those of the library"
    )
)]
pub(crate) enum SessionRequest {
    /// The broadcast queue asks the loop for a turn.
    Queue(QueueTurn),
    /// The session channel of the loop, for the app to ask for that batch through.
    Wake(mpsc::Sender<SessionRequest>),
    /// A command of the page, answered with the JSON that the IPC handler gives a CLI. It names the
    /// mesh, because a session has no name of its own and `info` reports one.
    #[cfg(not(feature = "host"))]
    Command {
        command: IpcCommand,
        name: MeshName,
        response: oneshot::Sender<String>,
    },
    /// The read of the page's own reader: it serves what is past `after` and marks nothing read.
    #[cfg(not(feature = "host"))]
    PagePeek {
        after: Option<u64>,
        response: oneshot::Sender<PollBatch>,
    },
    /// Broadcast a mesh chat message; answers with its record.
    Broadcast {
        body: MessageBody,
        response: oneshot::Sender<Result<Accepted>>,
    },
    /// Send a chat message to one peer; echoes back the canonical [`Message`](crate::Message).
    Msg {
        to: Nickname,
        body: MessageBody,
        response: oneshot::Sender<Result<Authored>>,
    },
    Poll {
        after: Option<u64>,
        /// Long-poll: park the read up to the server cap, returning early on
        /// the first new event. `false` is an immediate read.
        long: bool,
        response: oneshot::Sender<PollBatch>,
    },
    /// Worker-emit a `TaskStatusUpdate` on a task we're serving (`a2a status`):
    /// the daemon resolves the peer from the task record and pushes it.
    TaskStatus {
        task_id: TaskId,
        leg: crate::a2a::WorkerLeg,
        response: oneshot::Sender<Result<Authored>>,
    },
    /// Worker-emit a `TaskArtifactUpdate` (the result) on a task we're serving
    /// (`a2a artifact`).
    TaskArtifact {
        task_id: TaskId,
        text: String,
        file: Option<FileRef>,
        response: oneshot::Sender<Result<Authored>>,
    },
    /// The author key of this member. The slot of its meta entry is the hex of that key.
    #[cfg(feature = "test-node")]
    OwnKey {
        response: oneshot::Sender<AuthorKey>,
    },
    /// Snapshot the live peer roster (active + quiet, recency-sorted).
    Peers {
        response: oneshot::Sender<RosterSnapshot>,
    },
    /// Run an RTT round: broadcast a ping, collect pongs for the ping window,
    /// then deliver the per-peer RTT rows. The response arrives only when the
    /// round finalizes (after the window), not immediately.
    Ping {
        response: oneshot::Sender<Vec<(Nickname, u64)>>,
    },
    /// Apply an RFC 7386 JSON Merge Patch to the shared state: compose the body,
    /// then sign + gossip. `Err` carries a transport/serialize failure only — a
    /// merge always applies.
    StateMerge {
        merge: serde_json::Value,
        response: oneshot::Sender<Result<()>>,
    },
    /// Read the current derived shared-state document (the merge fold).
    StateGet {
        response: oneshot::Sender<serde_json::Value>,
    },
    /// `meta`-channel counterpart of [`StateMerge`](SessionRequest::StateMerge).
    MetaMerge {
        merge: serde_json::Value,
        response: oneshot::Sender<Result<()>>,
    },
    /// `meta`-channel counterpart of [`StateGet`](SessionRequest::StateGet).
    MetaGet { response: oneshot::Sender<MetaView> },
    /// A **gossip A2A call**: send a directed A2A JSON-RPC request to `peer`
    /// (which serves the safe method set) and await its response. The reply
    /// arrives only when the peer answers or `timeout` elapses — the response
    /// is the parsed JSON-RPC object (`{"result"|"error"}`).
    A2aCall {
        peer: Nickname,
        method: String,
        params: serde_json::Value,
        timeout: std::time::Duration,
        response: oneshot::Sender<serde_json::Value>,
    },
    /// Broadcast pre-built wire bytes **verbatim** — no signing, no chain
    /// stamping. The escape hatch the `adversarial` feature uses to inject
    /// crafted/malicious messages (bad signature, equivocation, backdating)
    /// that a correct client would never produce, so the adversarial test
    /// suite can prove receivers reject/flag them. Reachable only through
    /// the adversarial-gated `MeshSession::inject_raw`.
    #[cfg(feature = "adversarial")]
    InjectRaw {
        bytes: bytes::Bytes,
        /// Answers with an error when the bytes do not parse, do not serialize, or do not broadcast.
        response: oneshot::Sender<Result<()>>,
    },
    /// Simulate the gossip event stream terminally ending (flips
    /// `gossip_open` off, exactly what the real `None` arm does — the
    /// orphaned receiver is dropped when the heal arm resubscribes).
    /// Adversarial-suite only: drives the stream-end recovery test
    /// without needing to kill the gossip actor from outside.
    #[cfg(feature = "adversarial")]
    SeverGossip,
    /// The seal key that the signed `PeerInfo` of a member names, once the engine holds it.
    /// Adversarial-suite only: it lets the suite seal a crafted frame to an honest member.
    #[cfg(feature = "adversarial")]
    SealKeyOf {
        key: AuthorKey,
        response: oneshot::Sender<Option<habilis_network::x25519_dalek::PublicKey>>,
    },
    /// How many cached shard frames this node re-sent to requesters. Adversarial-suite only.
    #[cfg(feature = "adversarial")]
    ShardsResent { response: oneshot::Sender<usize> },
    /// Look into the task table or disturb it. Adversarial-suite only.
    #[cfg(feature = "adversarial")]
    TaskProbe(TaskProbe),
    /// Snapshot the reassembly store's accounting
    /// `(groups, total_bytes, max_author_bytes)`. Adversarial-suite only.
    #[cfg(feature = "adversarial")]
    ReassemblyStats {
        response: oneshot::Sender<(usize, usize, usize)>,
    },
}
