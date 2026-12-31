use std::collections::HashMap;
use std::time::Duration;

use habilis_network::embed::{EventLoopState, RosterEntry};
use habilis_network::ops::MeshSender;
use habilis_network::protocol::{MeshId, Nickname};
use n0_future::time::Instant as TokioInstant;
use tokio::sync::oneshot;

use crate::a2a::a2a_app::{A2aApp, A2aResponder};
use crate::a2a::broadcast_params::{BroadcastA2aCallParams, broadcast_a2a_call};
use crate::a2a::rpc_error::PeerRef;
use crate::a2a::served::READER_GET;
use crate::a2a::tuning::POLL_WAITERS_CAP;

/// The rows of a roster as the CLI and the MCP tool print them. The engine serializes the author
/// key of a member as `key`; the surfaces print it as `pubkey`, the name of the same value in
/// every event line. A reader joins a row to its meta slot, which is the hex of that key.
pub(crate) fn roster_rows(peers: &[RosterEntry]) -> Vec<serde_json::Value> {
    let rows = peers.iter().map(|entry| {
        let mut row = serde_json::to_value(entry).expect("a roster entry is plain data");
        rename_key_to_pubkey(&mut row);
        row
    });
    rows.collect()
}

pub(crate) fn rename_key_to_pubkey(row: &mut serde_json::Value) {
    if let Some(fields) = row.as_object_mut()
        && let Some(key) = fields.remove("key")
    {
        fields.insert("pubkey".to_owned(), key);
    }
}

/// The `agent-gossip peers` response: the roster snapshot with a `path` added
/// to each row. `peer_count` is the *active* peers plus self, while the array
/// chains the quiet peers on after them so a peer that may still return stays
/// addressable — count `!quiet` entries, never `peers.len()`, for the live
/// peers without self.
///
/// The answer goes out from a spawned task: it waits for the reader queries, and the event loop that
/// holds `state` must not.
pub(crate) fn respond_with_paths(
    state: &EventLoopState,
    readers: ReaderAsks,
    resp_tx: oneshot::Sender<String>,
) {
    let snapshot = state.roster_snapshot();
    let live: Vec<&Nickname> = state.live_nicknames().collect();
    let paths: Vec<_> = snapshot
        .peers
        .iter()
        .map(|entry| {
            let holders =
                super::broadcast_params::live_holders(live.iter().copied(), &entry.nickname);
            let peer = (!entry.quiet)
                .then(|| state.peer_endpoint(&entry.nickname))
                .flatten()
                .and_then(|id| row_endpoint(holders, Some(id)));
            peer.and_then(|id| state.peer_path(id))
        })
        .collect();
    let mut rows = roster_rows(&snapshot.peers);
    for (row, path) in rows.iter_mut().zip(paths) {
        // Absent with no open connection: there is no path to name.
        if let Some(path) = path
            && let Some(fields) = row.as_object_mut()
        {
            fields.insert("path".to_owned(), path.as_str().into());
        }
    }
    n0_future::task::spawn(async move {
        add_readers(&mut rows, readers).await;
        let _ = resp_tx.send(
            serde_json::json!({
                "ok": true,
                "peers": rows,
                "peer_count": snapshot.count,
                "own_member": snapshot.own_member.map(|key| key.to_string()),
            })
            .to_string(),
        );
    });
}

/// How long `peers` waits for the answers to its reader queries, all together.
const READER_ASK_TIMEOUT: Duration = Duration::from_millis(500);

/// The reader queries `peers` sent, with the one deadline they all share.
pub(crate) struct ReaderAsks {
    pending: Vec<(Nickname, oneshot::Receiver<serde_json::Value>)>,
    deadline: TokioInstant,
}

/// The values `ask_readers` needs beyond its `state` and `app` handles.
pub(crate) struct ReaderAskParams<'caller> {
    pub(crate) mesh: &'caller MeshId,
    pub(crate) author: &'caller Nickname,
    pub(crate) sender: &'caller MeshSender,
}

/// The names to ask: a name held by two or more live members is not asked, because the ask
/// would reach one of its holders by a name that is not unique. Holders are counted once per
/// pass, and the walk stops as soon as `room` names are chosen.
fn askable_names(candidates: &[&Nickname], live: &[&Nickname], room: usize) -> Vec<Nickname> {
    if room == 0 {
        return Vec::new();
    }
    let mut holders: HashMap<&Nickname, usize> = HashMap::new();
    for nick in live {
        *holders.entry(nick).or_insert(0) += 1;
    }
    let unique = candidates
        .iter()
        .filter(|name| holders.get(*name) == Some(&1));
    let chosen = unique.take(room);
    chosen.map(|name| (*name).clone()).collect()
}

/// The endpoint that a `peers` row may report: a name held by two or more live members has no
/// single endpoint, so the row reports none rather than the endpoint of one holder.
pub(crate) fn row_endpoint<T>(holders: usize, endpoint: Option<T>) -> Option<T> {
    if holders == 1 { endpoint } else { None }
}

/// Send `mesh/reader.get` to each live peer that has a known endpoint.
///
/// Real `a2a call`s share the waiter registry, so `peers` stops at half of it.
pub(crate) async fn ask_readers(
    params: ReaderAskParams<'_>,
    state: &mut EventLoopState,
    app: &mut A2aApp,
) -> ReaderAsks {
    let ReaderAskParams {
        mesh,
        author,
        sender,
    } = params;
    let room = (POLL_WAITERS_CAP / 2).saturating_sub(app.a2a_waiters.len());
    let snapshot = state.roster_snapshot();
    let mut reachable: Vec<&Nickname> = Vec::new();
    for entry in &snapshot.peers {
        if !entry.quiet
            && entry.nickname != *author
            && state.peer_endpoint(&entry.nickname).is_some()
        {
            reachable.push(&entry.nickname);
        }
    }
    let live: Vec<&Nickname> = state.live_nicknames().collect();
    let askable: Vec<Nickname> = askable_names(&reachable, &live, room);
    let deadline = TokioInstant::now() + READER_ASK_TIMEOUT;
    let mut pending = Vec::with_capacity(askable.len());
    for peer in askable {
        let (reply_tx, reply_rx) = oneshot::channel();
        broadcast_a2a_call(
            BroadcastA2aCallParams {
                mesh,
                author,
                peer: PeerRef::Nickname(peer.clone()),
                method: READER_GET,
                params: serde_json::json!({}),
                timeout: READER_ASK_TIMEOUT,
                responder: A2aResponder::Typed(reply_tx),
                file: None,
            },
            state,
            app,
            sender,
        )
        .await;
        pending.push((peer, reply_rx));
    }
    ReaderAsks { pending, deadline }
}

/// All asks share one deadline, so one slow peer cannot delay `peers`. A peer
/// that misses it, or answers with an error, keeps its row with no `reader` key.
async fn add_readers(rows: &mut [serde_json::Value], asks: ReaderAsks) {
    let ReaderAsks { pending, deadline } = asks;
    for (peer, reply_rx) in pending {
        let Ok(Ok(reply)) = n0_future::time::timeout(
            deadline.saturating_duration_since(TokioInstant::now()),
            reply_rx,
        )
        .await
        else {
            continue;
        };
        let Some(reader) = reader_from_reply(&reply) else {
            continue;
        };
        let row: Option<&mut serde_json::Value> = rows.iter_mut().find(|row| {
            row.get("nickname").and_then(serde_json::Value::as_str) == Some(peer.as_str())
        });
        if let Some(fields) = row.and_then(serde_json::Value::as_object_mut) {
            fields.insert("reader".to_owned(), reader);
        }
    }
}

/// The `reader` object of a row, from a peer's reply. An error reply or a
/// malformed result gives `None`.
fn reader_from_reply(reply: &serde_json::Value) -> Option<serde_json::Value> {
    let result = reply.get("result")?;
    let bell = result.get("bell")?.as_bool()?;
    let last_poll_secs_ago = result.get("last_poll_secs_ago")?;
    if !last_poll_secs_ago.is_null() && !last_poll_secs_ago.is_u64() {
        return None;
    }
    Some(serde_json::json!({ "bell": bell, "last_poll_secs_ago": last_poll_secs_ago }))
}

#[cfg(test)]
mod tests {
    use super::{reader_from_reply, rename_key_to_pubkey};

    /// The engine names the key `key`; every surface of the app prints it as `pubkey`, and the row
    /// keeps no second copy under the old name.
    #[test]
    fn a_roster_row_prints_the_engine_key_as_pubkey() {
        let mut row = serde_json::json!({ "nickname": "twin", "key": "ab".repeat(32) });

        rename_key_to_pubkey(&mut row);

        assert_eq!(row["pubkey"], "ab".repeat(32), "the key moves to pubkey");
        assert!(row.get("key").is_none(), "the old name does not stay");
        assert_eq!(row["nickname"], "twin", "the other fields stay");
    }

    #[test]
    fn a_reply_with_a_result_gives_a_reader() {
        let reply = serde_json::json!({ "result": { "bell": true, "last_poll_secs_ago": 7 } });
        assert_eq!(
            reader_from_reply(&reply),
            Some(serde_json::json!({ "bell": true, "last_poll_secs_ago": 7 })),
            "the worker passes the peer's bell and poll age on untouched, so its caller can judge liveness"
        );
        let before_any_poll =
            serde_json::json!({ "result": { "bell": false, "last_poll_secs_ago": null } });
        assert_eq!(
            reader_from_reply(&before_any_poll),
            Some(serde_json::json!({ "bell": false, "last_poll_secs_ago": null })),
            "a reader before any poll has a null age"
        );
    }

    #[test]
    fn an_error_or_malformed_reply_gives_no_reader() {
        for reply in [
            serde_json::json!({ "error": { "code": -32601, "message": "method not found" } }),
            serde_json::json!({ "result": { "bell": "yes", "last_poll_secs_ago": 1 } }),
            serde_json::json!({ "result": { "bell": true } }),
            serde_json::json!({ "result": { "bell": true, "last_poll_secs_ago": -1 } }),
            serde_json::Value::Null,
        ] {
            assert_eq!(reader_from_reply(&reply), None, "{reply}");
        }
    }
}

#[cfg(test)]
mod askable_tests {
    use habilis_network::protocol::Nickname;

    #[test]
    fn a_name_held_by_two_live_keys_is_not_asked() {
        let shared = Nickname::from("shared-name");
        let single = Nickname::from("single-name");
        let live = [&shared, &single, &shared];
        let asked = super::askable_names(&[&shared, &single], &live, 2);
        assert_eq!(
            asked,
            vec![single.clone()],
            "only the name with one live holder is asked"
        );
    }
}

#[cfg(test)]
mod askable_room_tests {
    use habilis_network::protocol::Nickname;

    #[test]
    fn no_room_asks_no_one_and_a_full_room_takes_the_first_names() {
        let first = Nickname::from("first-name");
        let second = Nickname::from("second-name");
        let live = [&first, &second];
        assert!(
            super::askable_names(&[&first, &second], &live, 0).is_empty(),
            "a pass with no room asks nobody"
        );
        assert_eq!(
            super::askable_names(&[&first, &second], &live, 1),
            vec![first.clone()],
            "a room of one takes the first unique name only"
        );
    }
}

#[cfg(test)]
mod row_endpoint_tests {
    #[test]
    fn a_name_held_by_two_live_keys_reports_no_endpoint() {
        assert_eq!(
            super::row_endpoint(2, Some("holder-a")),
            None,
            "a shared name has no single endpoint to report"
        );
        assert_eq!(
            super::row_endpoint(1, Some("holder-a")),
            Some("holder-a"),
            "a name with one live holder reports that holder's endpoint"
        );
    }
}
