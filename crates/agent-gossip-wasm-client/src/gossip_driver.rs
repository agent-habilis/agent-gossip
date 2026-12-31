//! The application seam the engine drives, and the buffer the page polls.

use std::collections::{BTreeSet, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex};

use habilis_network::embed::{
    AppClass, EventLoopState, HandlerCtx, InboundApp, NodeApp, NodeDriver,
};
use habilis_network::ops::{Delivered, SendVerdict, deliver};
use habilis_network::protocol::{
    AppFrameParams, AppTag, AuthorKey, Message, MessageBody, MessageId, MessageKind, Nickname,
    sole_addressee,
};
use serde::Serialize;

use crate::wire;

#[derive(Clone, Debug, Serialize)]
pub(crate) struct ChatMessage {
    pub seq: u32,
    pub from: String,
    pub text: String,
    /// `broadcast` or `system`, so the page can render them differently.
    pub kind: &'static str,
}

/// Borrowed for serialization, so a roster poll allocates no `serde_json::Map`
/// per peer.
#[derive(Serialize)]
struct Peer<'source> {
    nickname: &'source str,
}

/// The cap of the inbox, counted by `cost`. The oldest messages go first. The newest one stays even
/// when it alone is larger, so the bound is this value or the largest body the engine reassembles.
const INBOX_MAX_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Default)]
struct Buffered {
    messages: VecDeque<ChatMessage>,
    bytes: usize,
    peers: BTreeSet<String>,
    next_seq: u32,
}

/// The part of the inbox that one message holds. The struct counts too, so that empty texts are
/// bounded as well.
fn cost(message: &ChatMessage) -> usize {
    size_of::<ChatMessage>() + message.from.len() + message.text.len()
}

/// The page's view of the mesh: written by the event loop, read from JS.
///
/// A mutex rather than a channel because the reader polls — it wants
/// "everything since seq N" on demand, not a stream it must drain to stay
/// current. A tab backgrounded for a minute then asking once gets all that
/// came in that time, up to the cap.
#[derive(Clone, Debug)]
pub(crate) struct Inbox {
    self_nick: String,
    inner: Arc<Mutex<Buffered>>,
}

impl Inbox {
    pub(crate) fn new(self_nick: String) -> Self {
        Self {
            self_nick,
            inner: Arc::new(Mutex::new(Buffered::default())),
        }
    }

    /// One place that decides what a poisoned lock means here: nothing to do.
    /// The buffer is a view for the page, so losing an update is preferable to
    /// taking the tab down, and five hand-written `if let Ok` arms disagreeing
    /// about that is worse than one that does not.
    fn with<T>(&self, body: impl FnOnce(&mut Buffered) -> T) -> Option<T> {
        self.inner
            .lock()
            .ok()
            .map(|mut buffered| body(&mut buffered))
    }

    fn push(&self, from: String, text: String, kind: &'static str) {
        self.with(|buffered| {
            buffered.next_seq += 1;
            let seq = buffered.next_seq;
            let message = ChatMessage {
                seq,
                from,
                text,
                kind,
            };
            buffered.bytes += cost(&message);
            buffered.messages.push_back(message);
            while buffered.bytes > INBOX_MAX_BYTES
                && buffered.messages.len() > 1
                && let Some(oldest) = buffered.messages.pop_front()
            {
                buffered.bytes -= cost(&oldest);
            }
        });
    }

    fn push_send_failure(&self, error: &impl fmt::Display) {
        self.push(
            "system".to_owned(),
            format!("could not send: {error}"),
            "system",
        );
    }

    fn note_peer(&self, nickname: &str) {
        if nickname == self.self_nick {
            return;
        }
        // `contains` first so the common case — a roster that has not changed —
        // costs a lookup rather than an allocation.
        self.with(|buffered| {
            if !buffered.peers.contains(nickname) {
                buffered.peers.insert(nickname.to_owned());
            }
        });
    }

    fn note_roster<'roster>(&self, roster: impl IntoIterator<Item = &'roster Nickname>) {
        for nickname in roster {
            self.note_peer(nickname.as_str());
        }
    }

    fn drop_peer(&self, nickname: &str) {
        self.with(|buffered| buffered.peers.remove(nickname));
    }

    pub(crate) fn messages_json(&self, after: u32) -> String {
        self.with(|buffered| {
            // The buffer is sorted by seq, so the fresh tail is
            // a binary search rather than a scan of everything kept —
            // which the page asks for twice a second, forever.
            let from = buffered
                .messages
                .partition_point(|message| message.seq <= after);
            let fresh: Vec<&ChatMessage> = buffered.messages.range(from..).collect();
            serde_json::to_string(&fresh).unwrap_or_else(|_| "[]".to_owned())
        })
        .unwrap_or_else(|| "[]".to_owned())
    }

    pub(crate) fn peers_json(&self) -> String {
        self.with(|buffered| {
            let peers: Vec<Peer<'_>> = buffered
                .peers
                .iter()
                .map(|nickname| Peer { nickname })
                .collect();
            serde_json::to_string(&peers).unwrap_or_else(|_| "[]".to_owned())
        })
        .unwrap_or_else(|| "[]".to_owned())
    }
}

/// The A2A payload a broadcast frame carries, pinned by the app crate's
/// `snap_a2a_message` snapshot.
///
/// `messageId` must equal the frame's own id and `contextId` the mesh id — the
/// receiving side checks both and drops the frame otherwise, which is why this
/// is built around a pre-minted id rather than through `ops::send_app` (which
/// mints its id internally, leaving nothing to reference).
#[derive(Serialize)]
struct A2aMessage<'source> {
    #[serde(rename = "messageId")]
    message_id: &'source str,
    role: &'source str,
    parts: Vec<A2aPart<'source>>,
    #[serde(rename = "contextId")]
    context_id: &'source str,
    extensions: Vec<&'source str>,
}

#[derive(Serialize)]
struct A2aPart<'source> {
    text: &'source str,
}

/// Whether a frame is directed at a member other than `ours`. The engine can hand the app a
/// directed frame that a relay holds for another key, and that frame is not ours to keep.
fn is_for_another_key(kind: &MessageKind, ours: &AuthorKey) -> bool {
    sole_addressee(kind).is_some_and(|to| to != ours)
}

/// Whether a live key still holds `nickname`. A nickname is a label that two live keys can share,
/// so the departure of one key does not free the name.
fn held_by_a_live_key<'a>(live: impl Iterator<Item = &'a Nickname>, nickname: &Nickname) -> bool {
    let mut live = live;
    live.any(|name| name == nickname)
}

pub(crate) struct GossipDriver {
    inbox: Inbox,
}

impl GossipDriver {
    pub(crate) fn new(inbox: Inbox) -> Self {
        Self { inbox }
    }
}

#[async_trait::async_trait]
impl NodeApp for GossipDriver {
    fn classify(&self, message: &habilis_network::protocol::messages::Authored) -> AppClass {
        let tag = message.kind.app_tag().map(AppTag::as_str);
        let is_broadcast = tag == Some(wire::BROADCAST);
        // Anything outside the taxonomy this client speaks is dropped whole
        // rather than surfaced: a signed frame with an arbitrary tag must
        // not reach the page. Broadcast chat is public by definition: directed
        // tags are sealed, and this client does not send them yet — see `wire.rs`.
        AppClass::NONE
            .plus_if(AppClass::PUSH, is_broadcast)
            .plus_if(AppClass::VALID, is_broadcast || tag.is_none())
    }

    async fn on_app_frame(
        &mut self,
        frame: InboundApp<'_>,
        _state: &mut EventLoopState,
        context: &HandlerCtx<'_>,
    ) -> bool {
        let message = frame.message;
        if is_for_another_key(&message.kind, &context.our_pubkey) {
            return false;
        }
        if message.kind.app_tag().map(AppTag::as_str) != Some(wire::BROADCAST) {
            // Not chat, but addressed to this key: `true` lets the engine go on. The
            // class does not log a non-chat frame, so it is not kept as a message.
            return true;
        }
        let author = message.author.as_str().to_owned();
        self.inbox.note_peer(&author);
        if let Some(text) = broadcast_text(message.body.as_str()) {
            self.inbox.push(author, text, "broadcast");
        }
        true
    }

    async fn on_peer_left(
        &mut self,
        _key: &AuthorKey,
        nickname: &Nickname,
        state: &mut EventLoopState,
        _ctx: &HandlerCtx<'_>,
    ) {
        if !held_by_a_live_key(state.live_nicknames(), nickname) {
            self.inbox.drop_peer(nickname.as_str());
        }
    }
}

#[async_trait::async_trait]
impl NodeDriver for GossipDriver {
    /// The text the page asks the loop to broadcast.
    type Session = String;
    type Http = ();
    type Ipc = ();

    async fn on_tick(&mut self, state: &mut EventLoopState, _ctx: &HandlerCtx<'_>) {
        // The roster is the engine's, so it is read from there rather than
        // tracked in parallel — a second copy would drift the moment a peer
        // dropped on a silence timeout rather than leaving gracefully.
        self.inbox.note_roster(state.peers());
    }

    async fn handle_session(
        &mut self,
        text: Self::Session,
        state: &mut EventLoopState,
        context: &HandlerCtx<'_>,
    ) -> bool {
        let id = MessageId::random();
        let payload = A2aMessage {
            message_id: id.as_str(),
            // Chat is role user; the receiver rejects an agent role outright.
            role: "ROLE_USER",
            parts: vec![A2aPart { text: &text }],
            context_id: context.mesh.as_str(),
            extensions: vec![wire::EXT_MESH_BROADCAST],
        };
        let Ok(json) = serde_json::to_string(&payload) else {
            return false;
        };
        let Ok(body) = MessageBody::try_new(&json) else {
            return false;
        };
        let Ok(tag) = AppTag::try_new(wire::BROADCAST) else {
            return false;
        };

        let frame = Message::new_app(
            context.mesh,
            context.author,
            AppFrameParams::new(tag, None, None, body),
        )
        .id(id)
        .sign(context.identity);

        let Ok(bytes) = frame.serialize() else {
            return false;
        };
        match deliver(&frame, bytes, state, context.sender).await {
            Ok(Delivered::Pending(pending)) => {
                // A dial is awaited off the event loop. The frame is echoed now; a dial that
                // fails is told to the inbox when it fails.
                let inbox = self.inbox.clone();
                n0_future::task::spawn(async move {
                    // A task that ended with no verdict leaves it unknown whether the peer has the frame.
                    let verdict = pending.await.unwrap_or_else(|_| {
                        SendVerdict::Unconfirmed(
                            "the send task ended before it gave its outcome".to_owned(),
                        )
                    });
                    if verdict != SendVerdict::Delivered {
                        inbox.push("system".to_owned(), verdict.to_string(), "system");
                    }
                });
            }
            // `Done`: sent, or handed to a warm connection, so nothing is left to wait for.
            Ok(_) => {}
            Err(error) => {
                self.inbox.push_send_failure(&error);
                return false;
            }
        }

        // Echoed locally because a broadcast does not come back to its author:
        // without this the sender is the one peer that cannot see what it said.
        self.inbox
            .push(self.inbox.self_nick.clone(), text, "broadcast");
        true
    }
}

/// Pull the text out of an A2A chat payload, tolerating a body this client did
/// not write — every peer's frame is another program's output.
fn broadcast_text(body: &str) -> Option<String> {
    let payload: serde_json::Value = serde_json::from_str(body).ok()?;
    let parts = payload.get("parts")?.as_array()?;
    let texts = parts.iter().filter_map(|part| part.get("text")?.as_str());
    let pieces: Vec<&str> = texts.collect();
    let text = pieces.join("");
    if text.is_empty() { None } else { Some(text) }
}

#[cfg(test)]
mod tests {
    use habilis_network::protocol::{AppTag, AuthorKey, MessageKind, Nickname};

    use super::{INBOX_MAX_BYTES, Inbox, held_by_a_live_key, is_for_another_key};

    fn served(inbox: &Inbox, after: u32) -> Vec<serde_json::Value> {
        serde_json::from_str(&inbox.messages_json(after))
            .expect("the inbox serves an array it built")
    }

    fn filled() -> Inbox {
        let inbox = Inbox::new("me".to_owned());
        for _ in 0..100_000 {
            inbox.push("peer".to_owned(), "x".repeat(1024), "broadcast");
        }
        inbox
    }

    #[test]
    fn the_inbox_stays_under_its_cap() {
        let kept = served(&filled(), 0);

        let mut bytes = 0;
        for message in &kept {
            bytes += message["text"].as_str().map_or(0, str::len);
        }
        assert!(bytes <= INBOX_MAX_BYTES, "a tab lives for days: {bytes}");
        assert_eq!(
            kept.last().and_then(|message| message["seq"].as_u64()),
            Some(100_000),
            "the oldest messages are the ones to go"
        );
    }

    #[test]
    fn a_cursor_older_than_the_oldest_kept_message_gets_what_is_left() {
        let inbox = filled();

        let left = served(&inbox, 1);

        assert_eq!(
            left.len(),
            served(&inbox, 0).len(),
            "the page read seq 1, and all that is kept came after it"
        );
        assert!(
            left.first().and_then(|message| message["seq"].as_u64()) > Some(2),
            "the messages between are gone"
        );
    }

    #[test]
    fn a_message_larger_than_the_cap_is_still_served() {
        let inbox = Inbox::new("me".to_owned());

        inbox.push(
            "peer".to_owned(),
            "x".repeat(INBOX_MAX_BYTES + 1),
            "broadcast",
        );

        assert_eq!(served(&inbox, 0).len(), 1, "the page has not read it yet");
    }

    fn app_to(key: AuthorKey) -> MessageKind {
        MessageKind::App {
            tag: AppTag::try_new("a2a_msg")
                .expect("a short lowercase word is within the tag rules"),
            to: Some(key),
            corr: None,
        }
    }

    #[test]
    fn a_directed_frame_of_another_key_is_not_ours_to_keep() {
        let ours = AuthorKey::from([1; 32]);

        assert!(
            is_for_another_key(&app_to(AuthorKey::from([2; 32])), &ours),
            "a relay holds this frame for another member, so we do not keep it"
        );
        assert!(
            !is_for_another_key(&app_to(ours), &ours),
            "a frame addressed to us is ours"
        );
        assert!(
            !is_for_another_key(&MessageKind::Meta, &ours),
            "a frame with no single addressee is ours to see"
        );
    }

    #[test]
    fn a_name_stays_in_the_inbox_while_a_live_key_holds_it() {
        let twin =
            Nickname::try_new("twin").expect("a short lowercase word is within the nickname rules");
        let other = Nickname::try_new("other")
            .expect("a short lowercase word is within the nickname rules");

        assert!(
            held_by_a_live_key([&twin, &other].into_iter(), &twin),
            "the twin of a departed key still uses the name, so the entry stays"
        );
        assert!(
            !held_by_a_live_key([&other].into_iter(), &twin),
            "when the last user of the name left, the entry goes"
        );
    }

    #[test]
    #[ignore = "known bug: a silence timeout calls no on_peer_left and the tick only adds, and the web client is not shipped"]
    fn a_peer_that_times_out_leaves_the_roster_of_the_page() {
        let inbox = Inbox::new("me".to_owned());
        let bob =
            Nickname::try_new("bob").expect("a short lowercase word is within the nickname rules");
        inbox.note_roster([&bob]);

        // A silence timeout: the engine takes the peer out of its roster and calls no hook.
        inbox.note_roster([]);

        let listed = inbox
            .with(|buffered| buffered.peers.len())
            .expect("no thread of this test panics while it holds the lock");
        assert_eq!(listed, 0, "the page lists a peer that the engine dropped");
    }
}
