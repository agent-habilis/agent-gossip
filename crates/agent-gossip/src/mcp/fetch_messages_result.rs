use serde::Serialize;

use crate::a2a::cursor::Cursor;

#[derive(Debug, Serialize)]
pub(crate) struct FetchMessagesResult {
    /// Surfaced events since the cursor, each the *same* JSON object the live
    /// `--output json` stream emits (carrying `cursor`, `event`/`type`,
    /// `display`, `self`, …) — chat, presence, task legs, and the
    /// transient `ping_report` / `peer_timeout` / … events alike. Held as
    /// [`RawValue`](serde_json::value::RawValue) so each event's rendered,
    /// field-order-pinned line is embedded verbatim (re-parsing to a `Value`
    /// would key-sort it and break parity with `--output json`).
    pub(crate) messages: Vec<Box<serde_json::value::RawValue>>,
    /// The newest cursor returned, the next `after`; with `other_daemon` and no event it is the position of this
    /// daemon. `None` when nothing new arrived: the reader then keeps the cursor that it has.
    pub(crate) current_cursor: Option<Cursor>,
    /// Set when `after` is a cursor of another daemon, one that ran before this one: `messages` is
    /// then a replay from the first event that this daemon holds.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) other_daemon: bool,
    /// Set when the `after` cursor aged out of the surfaced-events ring: every
    /// event before this cursor was evicted before this call and is gone. The
    /// window below is a fresh baseline, not a continuation. `None` on a normal
    /// read — which is the only case in which `messages` is complete.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) missed_before: Option<Cursor>,
    /// Events above the cursor of the reader that the ring dropped for its byte cap, and the bytes
    /// of body they held. Left out when `missed_before` is left out, or when the byte cap dropped
    /// none of them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) lost_to_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) lost_bytes: Option<u64>,
}
