use habilis_network::protocol::{AuthorKey, Channel};
use habilis_network::util::consts;
use serde_json::Value;

use super::TaskId;
use super::rpc_error::{A2aOp, RpcError, message_param, task_id_param};
use crate::a2a::a2a_app::A2aApp;

/// The internal method `peers` uses to ask a peer whether it has a reader.
pub(crate) const READER_GET: &str = "mesh/reader.get";

/// The internal method that the screen of a gossip uses to ask a peer what it is at.
pub(crate) const TELEMETRY_GET: &str = "mesh/telemetry.get";

/// What a classified gossip request resolves to.
///
/// The localhost JSON-RPC binding (`--a2a-serve`) is bearer-authenticated and
/// exposes the full [`handle_op`](super::rpc_error::handle_op) surface to a
/// trusted local client. A gossip request is only mesh-member-signed, so the
/// gate refuses anything that would make the **serving** peer author state
/// under its own identity on the caller's behalf (identity laundering): no
/// `mesh/state.merge`, no `mesh/meta.merge`, no **broadcast** `message/send`.
/// Kept separate from execution so the safe-set decision is a pure,
/// unit-testable function; the receive path (`handle_a2a_req`) runs the
/// resulting action.
pub(crate) enum Served {
    /// A read (or party-checked cancel) to run through `handle_op`.
    Op(A2aOp),
    /// A `message/send` **to us** — the payload is ingested locally (a task
    /// offer opens a task; chat surfaces) and the resulting task/ack returned.
    /// The peer is the terminal recipient and never re-broadcasts.
    Ingest(super::Message),
    /// A `shard/repair` ask: re-deliver the named cached shard frames of one
    /// of our big outbound groups (see `EventLoopState::shard_cache_mut`).
    ShardRepair {
        group: habilis_network::protocol::ShardGroup,
        missing: Vec<u32>,
    },
    /// A `mesh/reader.get` ask: answered from memory and the bell lock, with
    /// no event and no ring entry.
    ReaderGet,
    /// A `mesh/telemetry.get` ask: what this node itself is at, with no event, no ring entry and
    /// no record.
    TelemetryGet,
    /// Not permitted over gossip (unknown method, or one that would author on
    /// the caller's behalf).
    Reject(RpcError),
}

/// Classify one gossip A2A request (`method` + `params`, from `requester`)
/// into the safe action to run. Pure — reads `state` only for the
/// `tasks/cancel` party check.
pub(crate) fn classify(
    method: &str,
    params: &Value,
    requester: &AuthorKey,
    app: &A2aApp,
) -> Served {
    // Only a task's own peer may read it. A read is not harmless here: the
    // response carries the id, counterparty, role and state of a task the
    // caller may have no part in, and that id set is the handle every other
    // task-plane attack needs. A cancel is held to the same rule.
    let party_only: Box<dyn Fn(TaskId, A2aOp) -> Served + '_> = Box::new(|wanted, op| {
        let owner: Option<&AuthorKey> = app.tasks.get(&wanted).map(|rec| &rec.peer_key);
        let owner = owner.or_else(|| app.closed_tasks.get(&wanted).map(|closed| &closed.peer_key));
        let is_peer: bool = owner.is_some_and(|peer| peer == requester);
        if is_peer {
            Served::Op(op)
        } else {
            // Same shape whether the task is absent or someone else's, so the
            // response cannot be used to probe which ids exist.
            Served::Reject(RpcError::task_not_found(&wanted))
        }
    });
    // Refused before the message is read, so that no record of a task is made.
    if app.role().is_observer()
        && matches!(
            method,
            "SendMessage" | "SendStreamingMessage" | "CancelTask"
        )
    {
        return Served::Reject(RpcError::observer_refuses(method));
    }
    match method {
        // `SubscribeToTask` returns the same snapshot as `GetTask`; the worker's
        // status/artifact frames already flood + heal to the task's parties (the
        // push plane IS the stream), so the caller keeps receiving the pushed
        // frames after the snapshot — connectionless, no held socket.
        "GetTask" | "SubscribeToTask" => match task_id_param(params) {
            Ok(task_id) => party_only(task_id.clone(), A2aOp::GetTask { task_id }),
            Err(error) => Served::Reject(error),
        },
        // Scoped to the caller's own tasks — the local binding, whose caller
        // owns the daemon, is the one that lists everything.
        "ListTasks" => Served::Op(A2aOp::ListTasks {
            peer: Some(*requester),
        }),
        "mesh/state.get" => Served::Op(A2aOp::ChannelGet {
            channel: Channel::State,
        }),
        "mesh/meta.get" => Served::Op(A2aOp::ChannelGet {
            channel: Channel::Meta,
        }),
        "CancelTask" => match task_id_param(params) {
            Ok(task_id) => party_only(task_id.clone(), A2aOp::CancelTask { task_id }),
            Err(error) => Served::Reject(error),
        },
        // Streaming create: identical to SendMessage (open the task); the
        // initiator then receives the worker's pushed status/artifact frames as
        // the stream. No held connection over gossip.
        "SendMessage" | "SendStreamingMessage" => {
            let message = match message_param(params) {
                Ok(message) => message,
                Err(error) => return Served::Reject(error),
            };
            // A gossip peer is the terminal recipient — it serves only a
            // message directed at itself, never a broadcast (which would make
            // it re-author under its own identity for the caller).
            if message
                .extensions
                .iter()
                .any(|uri| uri == super::EXT_MESH_BROADCAST)
            {
                return Served::Reject(RpcError::invalid_params(
                    "not permitted: broadcast message/send over gossip",
                ));
            }
            Served::Ingest(message)
        }
        // A receiver of one of our big (unlogged) multipart bodies asking for
        // the shards it lost — served from the outbound shard cache, which
        // only ever holds frames we authored and signed ourselves, so there
        // is nothing to launder. The addressee gate on directed frames is
        // enforced at the resend site.
        "shard/repair" => {
            let group = params["group"]
                .as_str()
                .and_then(habilis_network::protocol::ShardGroup::parse_uuid);
            let missing: Vec<u32> = params["missing"].as_array().map_or_default(|idxs| {
                let asked = idxs
                    .iter()
                    .filter_map(|index| u32::try_from(index.as_u64()?).ok());
                asked.take(consts::REASSEMBLY_REPAIR_MAX_IDXS).collect()
            });
            match group {
                Some(group) if !missing.is_empty() => Served::ShardRepair { group, missing },
                _ => Served::Reject(RpcError::invalid_params(
                    "shard/repair needs params.group (uuid) and a non-empty params.missing",
                )),
            }
        }
        READER_GET => Served::ReaderGet,
        // The one answer about tasks that goes to a member with no part in them. It names a task
        // by a one-way digest only, so it gives no handle to a task.
        TELEMETRY_GET => Served::TelemetryGet,
        // Authoring global state on the caller's behalf, or anything else.
        "mesh/state.merge" | "mesh/meta.merge" => Served::Reject(RpcError::not_permitted(method)),
        other => Served::Reject(RpcError::method_not_found(other)),
    }
}

#[cfg(test)]
mod tests {
    use habilis_network::protocol::{AuthorKey, Nickname};
    use habilis_network::runtime::MemberRole;
    use serde_json::json;

    use super::{Served, classify};
    use crate::a2a::a2a_app::A2aApp;
    use crate::a2a::rpc_error::A2aOp;
    use crate::a2a::task_record::LegKind::Offer;
    use crate::a2a::{rpc_error, task_record};

    /// The key of the test peer called `name`: a label picks the key, and two names give two keys.
    fn key(name: &str) -> AuthorKey {
        let mut bytes = [0_u8; 32];
        for (slot, byte) in bytes.iter_mut().zip(name.bytes().cycle()) {
            *slot = byte;
        }
        AuthorKey::from(bytes)
    }

    fn state() -> A2aApp {
        A2aApp::new()
    }

    fn is_reject(served: &Served) -> bool {
        matches!(served, Served::Reject(_))
    }

    /// Open a task record with `peer` as the counterparty, as receiving its
    /// offer would.
    fn seed_task(app: &mut A2aApp, task_id: &str, peer: &str) {
        task_record::apply(
            &mut app.tasks,
            &task_record::LegInfo {
                task_id: &crate::a2a::TaskId::from(task_id),
                peer_key: &key(peer),
                opening: Some((&Nickname::from(peer), "a task")),
                kind: Offer,
                mine: false,
                news: true,
                wait: crate::a2a::Waiting::Nobody,
            },
            std::time::Instant::now(),
        );
    }

    const TASK_A: &str = "550e8400-e29b-41d4-a716-446655440000";
    const TASK_B: &str = "660e8400-e29b-41d4-a716-446655440001";

    #[test]
    fn reads_are_served() {
        let caller = key("alice");
        let mut st = state();
        seed_task(&mut st, TASK_A, "alice");
        assert!(
            matches!(
                classify("ListTasks", &json!({}), &caller, &st),
                Served::Op(_)
            ),
            "a list request is served as an operation"
        );
        assert!(
            matches!(
                classify("GetTask", &json!({"id": TASK_A}), &caller, &st),
                Served::Op(_)
            ),
            "a get request is served as an operation"
        );
        assert!(
            matches!(
                classify("mesh/state.get", &json!({}), &caller, &st),
                Served::Op(_)
            ),
            "a state read is served as an operation"
        );
        // Streaming ops are served: SubscribeToTask returns a snapshot op,
        // SendStreamingMessage ingests like a create.
        assert!(
            matches!(
                classify("SubscribeToTask", &json!({"id": TASK_A}), &caller, &st),
                Served::Op(_)
            ),
            "a subscribe request is served as an operation"
        );
        assert!(
            matches!(
                classify(
                    "SendStreamingMessage",
                    &json!({"message": {
                        "messageId": "550e8400-e29b-41d4-a716-446655440000",
                        "role": "ROLE_USER",
                        "parts": [{"text": "stream it"}],
                    }}),
                    &caller,
                    &st
                ),
                Served::Ingest(_)
            ),
            "a streaming send is ingested"
        );
    }

    #[test]
    fn a_reader_ask_is_served_to_any_member_and_has_no_op() {
        let st = state();
        for caller in ["alice", "bob"] {
            assert!(
                matches!(
                    classify("mesh/reader.get", &json!({}), &key(caller), &st),
                    Served::ReaderGet
                ),
                "a reader ask is served to every member"
            );
        }
        // Not an `A2aOp`, so the localhost HTTP binding cannot reach it.
        assert!(
            rpc_error::parse_op("mesh/reader.get", &json!({}), None).is_err(),
            "a reader ask is not an a2a op"
        );
    }

    #[test]
    fn merges_and_broadcast_send_are_rejected() {
        let caller = key("alice");
        let st = state();
        assert!(
            is_reject(&classify(
                "mesh/state.merge",
                &json!({"merge": {"x": 1}}),
                &caller,
                &st
            )),
            "a state merge would author under the serving peer's identity"
        );
        assert!(
            is_reject(&classify(
                "mesh/meta.merge",
                &json!({"merge": {"x": 1}}),
                &caller,
                &st
            )),
            "a meta merge would author under the serving peer's identity"
        );
        // A broadcast message/send (declares the mesh-broadcast extension) is
        // refused — the peer must not re-author it under its own identity.
        let broadcast = json!({"message": {
            "messageId": "550e8400-e29b-41d4-a716-446655440000",
            "role": "ROLE_USER",
            "parts": [{"text": "hi"}],
            "extensions": [super::super::EXT_MESH_BROADCAST],
        }});
        assert!(
            is_reject(&classify("SendMessage", &broadcast, &caller, &st)),
            "a broadcast send over gossip is refused"
        );
    }

    #[test]
    fn directed_send_is_ingested() {
        let caller = key("alice");
        let st = state();
        let directed = json!({"message": {
            "messageId": "550e8400-e29b-41d4-a716-446655440000",
            "role": "ROLE_USER",
            "parts": [{"text": "review src/net"}],
        }});
        assert!(
            matches!(
                classify("SendMessage", &directed, &caller, &st),
                Served::Ingest(_)
            ),
            "a send directed at the serving peer opens work on it"
        );
    }

    /// A read is only served to the task's own peer. `GetTask` and
    /// `SubscribeToTask` served to anyone who named an id would hand a bystander
    /// the task's counterparty, role and state — and, more usefully to an
    /// attacker, confirmation that the id is live.
    #[test]
    fn task_reads_require_being_the_task_peer() {
        let mut st = state();
        seed_task(&mut st, TASK_A, "alice");
        let outsider = key("wire-thistle");

        for method in ["GetTask", "SubscribeToTask"] {
            assert!(
                is_reject(&classify(method, &json!({"id": TASK_A}), &outsider, &st)),
                "{method} on someone else's task must be refused"
            );
            assert!(
                matches!(
                    classify(method, &json!({"id": TASK_A}), &key("alice"), &st),
                    Served::Op(_)
                ),
                "{method} on your own task is still served"
            );
        }

        // An absent id and someone else's id answer alike — same code, and a
        // message that carries nothing but the id the caller already supplied —
        // so the error cannot be used to enumerate the ids the peer holds.
        let reject =
            |wanted: &str| match classify("GetTask", &json!({"id": wanted}), &outsider, &st) {
                Served::Reject(error) => {
                    let around_id: Vec<String> =
                        error.message.split(wanted).map(str::to_owned).collect();
                    (error.code, around_id)
                }
                Served::Op(_)
                | Served::Ingest(_)
                | Served::ShardRepair { .. }
                | Served::ReaderGet
                | Served::TelemetryGet => {
                    panic!("expected a rejection")
                }
            };
        assert_eq!(
            reject(TASK_B),
            reject(TASK_A),
            "an absent id and a foreign id answer alike"
        );
    }

    /// `ListTasks` over gossip is scoped to the caller's own tasks, not every
    /// record the peer holds.
    #[test]
    fn list_tasks_over_gossip_is_scoped_to_the_caller() {
        let mut st = state();
        seed_task(&mut st, TASK_A, "alice");
        seed_task(&mut st, TASK_B, "bob");

        let Served::Op(A2aOp::ListTasks { peer: over_gossip }) =
            classify("ListTasks", &json!({}), &key("alice"), &st)
        else {
            panic!("ListTasks is served");
        };
        assert_eq!(
            over_gossip,
            Some(key("alice")),
            "a gossip caller only ever lists its own tasks"
        );

        // The local binding, whose caller owns the daemon, still lists all.
        let A2aOp::ListTasks { peer: locally } =
            rpc_error::parse_op("ListTasks", &json!({}), None).expect("local ListTasks parses")
        else {
            panic!("expected ListTasks");
        };
        assert_eq!(locally, None, "the local binding lists every task");
    }

    #[test]
    fn cancel_requires_being_the_task_peer() {
        let caller = key("alice");
        let st = state();
        // No such task → rejected (not a party).
        assert!(
            is_reject(&classify(
                "CancelTask",
                &json!({"id": "550e8400-e29b-41d4-a716-446655440000"}),
                &caller,
                &st
            )),
            "the caller is no party to a task this peer does not hold"
        );
    }

    #[test]
    fn shard_repair_is_classified_and_validated() {
        let caller = key("alice");
        let st = state();
        assert!(
            matches!(
                classify(
                    "shard/repair",
                    &json!({"group": "550e8400-e29b-41d4-a716-446655440000", "missing": [0, 3, 7]}),
                    &caller,
                    &st
                ),
                Served::ShardRepair { missing, .. } if missing == vec![0, 3, 7]
            ),
            "a well-formed repair ask keeps its missing indexes"
        );
        // A non-uuid group or an empty missing list is malformed.
        assert!(
            is_reject(&classify(
                "shard/repair",
                &json!({"group": "nope", "missing": [0]}),
                &caller,
                &st
            )),
            "a group that is not a uuid is malformed"
        );
        assert!(
            is_reject(&classify(
                "shard/repair",
                &json!({"group": "550e8400-e29b-41d4-a716-446655440000", "missing": []}),
                &caller,
                &st
            )),
            "an empty missing list is malformed"
        );
    }

    #[test]
    fn unknown_method_is_rejected() {
        let caller = key("alice");
        let st = state();
        assert!(
            is_reject(&classify("message/stream", &json!({}), &caller, &st)),
            "a method outside the served set is refused"
        );
    }

    /// Two keys can use one nickname. The twin of a task's peer is not the task's peer.
    #[test]
    fn a_key_that_shares_the_name_of_the_task_peer_cannot_read_or_cancel_the_task() {
        let mut st = state();
        seed_task(&mut st, TASK_A, "alice");
        let twin = key("alice-twin");

        for method in ["GetTask", "SubscribeToTask", "CancelTask"] {
            assert!(
                is_reject(&classify(method, &json!({"id": TASK_A}), &twin, &st)),
                "{method} from a twin key of the peer must be refused"
            );
        }
        assert!(
            matches!(
                classify("GetTask", &json!({"id": TASK_A}), &key("alice"), &st),
                Served::Op(_)
            ),
            "the peer itself is still served"
        );
        let Served::Op(A2aOp::ListTasks { peer }) = classify("ListTasks", &json!({}), &twin, &st)
        else {
            panic!("ListTasks is served");
        };
        assert_eq!(
            peer,
            Some(twin),
            "the list of the twin is scoped to the twin key, so it holds no task of alice"
        );
    }

    #[test]
    fn an_observer_takes_no_task_and_keeps_no_record() {
        let mut observer = state();
        observer.set_role(MemberRole::Observer);
        let offer = json!({"message": {
            "messageId": "550e8400-e29b-41d4-a716-446655440001",
            "role": "ROLE_USER",
            "parts": [{"text": "review src/net"}],
        }});
        for method in ["SendMessage", "SendStreamingMessage", "CancelTask"] {
            assert!(
                is_reject(&classify(method, &offer, &key("alice"), &observer)),
                "{method} would make an observer a worker"
            );
        }
        assert!(
            matches!(
                classify("mesh/meta.get", &json!({}), &key("alice"), &observer),
                Served::Op(_)
            ),
            "a read asks no work of it"
        );
    }
}

#[cfg(test)]
mod properties {
    use habilis_network::protocol::AuthorKey;
    use habilis_network_property::Property;

    use super::Served;
    use crate::a2a::a2a_app::A2aApp;
    use crate::a2a::{Message, Part, Role};
    use crate::property_input;

    #[test]
    fn prop_no_request_panics_and_a_task_of_nobody_is_not_read() {
        Property::new(8192).check(|input| {
            let methods = [
                "GetTask",
                "CancelTask",
                "SendMessage",
                "SubscribeToTask",
                "mesh/x",
            ];
            let method = *input.choose(&methods)?;
            let text = habilis_network_property::unicode_text(input, 0..=32)?;
            let message = Message::text(Role::User, &text);
            let params = serde_json::json!({
                "id": "550e8400-e29b-41d4-a716-446655440000",
                "message": message,
            });
            let params = property_input::near(input, &params.to_string())?;
            let params = serde_json::from_str(&params).unwrap_or(serde_json::Value::Null);
            let requester = AuthorKey::from(input.arbitrary::<[u8; 32]>()?);

            let served = super::classify(method, &params, &requester, &A2aApp::new());
            let reads = matches!(served, Served::Op(_));
            let names_a_task = matches!(method, "GetTask" | "CancelTask" | "SubscribeToTask");
            assert!(
                !(reads && names_a_task),
                "{method} read a task that nobody holds"
            );

            let part = Part::text(&text);
            let wire = serde_json::to_string(&part).expect("a part serializes");
            let back: Part = serde_json::from_str(&wire).expect("its own text parses");
            assert_eq!(back, part, "a part changed on the way");
            let _ = serde_json::from_str::<Part>(&property_input::near(input, &wire)?);
            Ok(())
        });
    }
}
