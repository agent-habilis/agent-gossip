use std::collections::HashMap;
use std::time::Duration;

use habilis_network::embed::{EventLoopState, PathLabel, RosterEntry};
use habilis_network::iroh::{Endpoint, TransportAddr};
use habilis_network::net::{MULTIHOP_TRANSPORT_ID, WEBRTC_TRANSPORT_ID, active_transport_addrs};
use habilis_network::ops::MeshSender;
use habilis_network::protocol::{MeshId, Nickname};
use tokio::sync::oneshot;
use tokio::time::Instant as TokioInstant;

use crate::a2a::a2a_app::{A2aApp, A2aResponder};
use crate::a2a::broadcast_params::{BroadcastA2aCallParams, broadcast_a2a_call};
use crate::a2a::rpc_error::PeerRef;
use crate::a2a::served::READER_GET;
use crate::a2a::tuning::POLL_WAITERS_CAP;

const KIND_ORDER: [&str; 5] = ["udp", "webrtc", "multihop", "custom", "relay"];

// Built from the *active* addresses, not the one iroh selected: `remote_info`
// cannot say which is selected, so a pair with both a direct path and the
// relay live reads `udp+relay` rather than a guess.
/// The `path` label of a `peers` row: the engine's selected path wins whenever it is known, so a
/// link that stays on `udp` keeps the `udp` label even if `remote_info`'s active address list drops
/// the IP address and lists only the relay. Falls back to active addresses when the engine has no
/// selected-path reading yet.
pub(crate) fn peer_row_path(selected: PathLabel, active: &[TransportAddr]) -> Option<String> {
    match selected {
        PathLabel::Unknown => path_label(active),
        // The engine of this pin names the direct path `ip`.
        PathLabel::Ip => Some("udp".to_owned()),
        PathLabel::Webrtc | PathLabel::Multihop | PathLabel::Relay | _ => {
            Some(selected.as_str().to_owned())
        }
    }
}

/// `None` with no active address: there is no connection.
pub(crate) fn path_label(active: &[TransportAddr]) -> Option<String> {
    let matching = KIND_ORDER
        .into_iter()
        .filter(|kind| active.iter().any(|address| kind_of(address) == Some(kind)));
    let kinds: Vec<&str> = matching.collect();
    (!kinds.is_empty()).then(|| kinds.join("+"))
}

fn kind_of(address: &TransportAddr) -> Option<&'static str> {
    match address {
        TransportAddr::Ip(_) => Some("udp"),
        TransportAddr::Relay(_) => Some("relay"),
        TransportAddr::Custom(custom) => Some(match custom.id() {
            WEBRTC_TRANSPORT_ID => "webrtc",
            MULTIHOP_TRANSPORT_ID => "multihop",
            _ => "custom",
        }),
        _ => None,
    }
}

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

fn rename_key_to_pubkey(row: &mut serde_json::Value) {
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
/// The `remote_info` lookups run on a spawned task: each is a round trip to the
/// endpoint actor, and the event loop that holds `state` must not wait on them.
pub(crate) fn respond_with_paths(
    state: &EventLoopState,
    endpoint: &Endpoint,
    readers: ReaderAsks,
    resp_tx: oneshot::Sender<String>,
) {
    let snapshot = state.roster_snapshot();
    let live: Vec<&Nickname> = state.live_nicknames().collect();
    let endpoints: Vec<_> = snapshot
        .peers
        .iter()
        .map(|entry| {
            let holders =
                super::broadcast_params::live_holders(live.iter().copied(), &entry.nickname);
            let peer = (!entry.quiet)
                .then(|| state.peer_endpoint(&entry.nickname))
                .flatten()
                .and_then(|id| row_endpoint(holders, Some(id)));
            let selected = peer.map(|id| state.peer_path(id));
            (peer, selected)
        })
        .collect();
    let mut rows = roster_rows(&snapshot.peers);
    let endpoint = endpoint.clone();
    tokio::spawn(async move {
        for (row, (peer, selected)) in rows.iter_mut().zip(endpoints) {
            let label = match (peer, selected) {
                (Some(id), Some(path)) => active_path(&endpoint, id, path).await,
                _ => None,
            };
            if let Some(fields) = row.as_object_mut() {
                fields.insert("path".to_owned(), label.into());
            }
        }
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
        let Ok(Ok(reply)) = tokio::time::timeout_at(deadline, reply_rx).await else {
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

async fn active_path(
    endpoint: &Endpoint,
    peer: habilis_network::iroh::EndpointId,
    selected: PathLabel,
) -> Option<String> {
    if selected != PathLabel::Unknown {
        return peer_row_path(selected, &[]);
    }
    let active: Vec<TransportAddr> = active_transport_addrs(endpoint, peer).await.collect();
    peer_row_path(selected, &active)
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use habilis_network::embed::PathLabel;
    use habilis_network::iroh::{RelayUrl, TransportAddr};

    use super::{
        MULTIHOP_TRANSPORT_ID, WEBRTC_TRANSPORT_ID, path_label, peer_row_path, reader_from_reply,
        rename_key_to_pubkey,
    };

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

    fn udp() -> TransportAddr {
        TransportAddr::Ip(SocketAddr::from(([127, 0, 0, 1], 4433)))
    }

    fn relay() -> TransportAddr {
        let url: RelayUrl = "https://relay.example".parse().expect("valid url");
        TransportAddr::Relay(url)
    }

    fn custom(id: u64) -> TransportAddr {
        TransportAddr::Custom((id, &[1_u8, 2, 3][..]).into())
    }

    #[test]
    fn selected_udp_path_stays_udp_when_active_addrs_lose_it() {
        assert_eq!(
            peer_row_path(PathLabel::Ip, &[relay()]),
            Some("udp".to_owned()),
            "the engine's selected udp path wins even when active addresses list only relay"
        );
        assert_eq!(
            peer_row_path(PathLabel::Multihop, &[relay()]),
            Some("multihop".to_owned()),
            "a selected multihop path wins over active relay addresses"
        );
        assert_eq!(
            peer_row_path(PathLabel::Unknown, &[udp(), relay()]),
            Some("udp+relay".to_owned()),
            "when the engine has no selected path yet, active addresses decide"
        );
    }

    #[test]
    fn labels_each_kind_of_active_address() {
        assert_eq!(
            path_label(&[udp()]),
            Some("udp".to_owned()),
            "an IP address is labelled udp"
        );
        assert_eq!(
            path_label(&[relay()]),
            Some("relay".to_owned()),
            "a relay path is labelled relay"
        );
        assert_eq!(
            path_label(&[custom(WEBRTC_TRANSPORT_ID)]),
            Some("webrtc".to_owned()),
            "the webrtc transport is labelled webrtc"
        );
        assert_eq!(
            path_label(&[custom(MULTIHOP_TRANSPORT_ID)]),
            Some("multihop".to_owned()),
            "the multihop transport is labelled multihop"
        );
        assert_eq!(
            path_label(&[custom(7)]),
            Some("custom".to_owned()),
            "an unknown transport is labelled custom"
        );
    }

    #[test]
    fn joins_several_kinds_in_a_fixed_order_without_repeats() {
        assert_eq!(
            path_label(&[relay(), udp(), udp()]),
            Some("udp+relay".to_owned()),
            "the labels of several hops are joined in order"
        );
        assert_eq!(
            path_label(&[relay(), custom(WEBRTC_TRANSPORT_ID)]),
            Some("webrtc+relay".to_owned()),
            "a webrtc hop after a relay hop is labelled in order"
        );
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

    #[test]
    fn no_active_address_is_no_path() {
        assert_eq!(path_label(&[]), None, "no connection, so no label");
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
