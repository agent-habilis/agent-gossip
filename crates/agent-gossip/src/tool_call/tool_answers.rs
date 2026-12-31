use serde_json::{Value, json};

use super::fetch_messages_result::FetchMessagesResult;
use super::mesh_ref::MeshRef;
use super::tool_error::ToolError;
use crate::a2a::surfaced_event;
use crate::topology_doc::{TopologyDoc, render, warnings};

fn parse(raw: &str) -> Result<Value, ToolError> {
    serde_json::from_str(raw)
        .map_err(|error| ToolError::failed(format!("parse the node's reply: {error}")))
}

fn refusal_text(reply: &Value) -> Option<&str> {
    let refused = reply.get("ok").and_then(Value::as_bool) == Some(false);
    let error = reply.get("error").and_then(Value::as_str);
    refused.then(|| error.unwrap_or("the node refused the request"))
}

pub(crate) fn reply(raw: &str) -> Result<Value, ToolError> {
    let parsed = parse(raw)?;
    match refusal_text(&parsed) {
        Some(text) => Err(ToolError::failed(text)),
        None => Ok(parsed),
    }
}

/// The answer to a sealed send (`send_msg`, `task_status`, `task_artifact`): its id. The reply also
/// holds the wire record, whose body is ciphertext only the peer can read: kilobytes of noise in
/// the model's context, so it is left out.
pub(crate) fn sent(raw: &str) -> Result<Value, ToolError> {
    let parsed = reply(raw)?;
    Ok(json!({ "ok": true, "id": parsed["id"] }))
}

/// A merge refused with a `reason` is one that the caller can correct.
pub(crate) fn merged(raw: &str) -> Result<Value, ToolError> {
    let parsed = parse(raw)?;
    let Some(text) = refusal_text(&parsed).map(str::to_owned) else {
        return Ok(json!({ "ok": true }));
    };
    if parsed.get("reason").is_some() {
        return Err(ToolError::BadArgument {
            message: text,
            data: Some(parsed),
        });
    }
    Err(ToolError::Failed(text))
}

/// The node's own refusal is `{"ok": false, "error": "<text>"}`, not a JSON-RPC error.
pub(crate) fn called(raw: &str) -> Result<Value, ToolError> {
    let response = reply(raw)?;
    if response["error"].is_null() {
        return Ok(response);
    }
    let text = response["error"]["message"].as_str();
    Err(ToolError::failed(text.unwrap_or("a2a call failed")))
}

fn peer_rows(reply: &Value) -> Value {
    let rows = reply.get("peers").cloned();
    rows.unwrap_or_else(|| Value::Array(Vec::new()))
}

pub(crate) fn pinged(raw: &str) -> Result<Value, ToolError> {
    Ok(json!({ "peers": peer_rows(&reply(raw)?) }))
}

pub(crate) fn state(raw: &str) -> Result<Value, ToolError> {
    Ok(json!({ "document": reply(raw)?["document"] }))
}

pub(crate) fn meta(raw: &str) -> Result<Value, ToolError> {
    let parsed = reply(raw)?;
    Ok(json!({
        "document": parsed["document"],
        "absent": parsed["absent"],
        "members": parsed["members"],
    }))
}

/// `known_count` answers for a roster reply with no count.
pub(crate) fn info(mesh: &MeshRef, raw: &str, known_count: usize) -> Result<Value, ToolError> {
    let parsed = reply(raw)?;
    let count = parsed.get("peer_count").and_then(Value::as_u64);
    let count = count.and_then(|count| usize::try_from(count).ok());
    Ok(json!({
        "gossip": mesh.gossip,
        "name": mesh.name,
        "nickname": mesh.nickname,
        "pubkey": mesh.pubkey,
        "peer_count": count.unwrap_or(known_count),
        "peers": peer_rows(&parsed),
    }))
}

pub(crate) fn topology(me: &str, peers: &str, topology: &str) -> Result<Value, ToolError> {
    let topology = reply(topology)?;
    let peers = reply(peers)?;
    let doc = TopologyDoc::assemble(me, &peers, &topology);
    Ok(json!({
        "drawing": render(&doc),
        "warnings": warnings(&doc),
    }))
}

pub(crate) fn fetched(raw: &str) -> Result<FetchMessagesResult, ToolError> {
    if raw == surfaced_event::SHUTDOWN_SENTINEL || raw.trim().is_empty() {
        return Ok(FetchMessagesResult {
            messages: Vec::new(),
            current_seq: None,
            missed_before: None,
            lost_to_bytes: None,
            lost_bytes: None,
        });
    }
    // The poll answers its entries as an array, or a refusal as an object: only the refusal is read
    // whole, so a long batch is parsed once.
    if !raw.trim_start().starts_with('[') {
        reply(raw)?;
        return Err(ToolError::failed(format!(
            "the node answered a poll with no entries: {raw}"
        )));
    }
    let mut entries: Vec<Box<serde_json::value::RawValue>> = serde_json::from_str(raw)
        .map_err(|error| ToolError::failed(format!("parse poll reply: {error}")))?;
    let mut missed_before: Option<u64> = None;
    let mut lost_to_bytes: Option<u64> = None;
    let mut lost_bytes: Option<u64> = None;
    // A leading gap marker says what the cursor lost; it goes to its own fields.
    if let Some(first) = entries.first()
        && let Ok(val) = serde_json::from_str::<Value>(first.get())
        && val.get("event").and_then(Value::as_str) == Some("gap")
    {
        missed_before = val.get("missed_before").and_then(Value::as_u64);
        lost_to_bytes = val.get("lost_to_bytes").and_then(Value::as_u64);
        lost_bytes = val.get("lost_bytes").and_then(Value::as_u64);
        entries.remove(0);
    }
    let last_item = entries.last();
    let last_parsed = last_item.and_then(|item| serde_json::from_str::<Value>(item.get()).ok());
    let current_seq = last_parsed
        .as_ref()
        .and_then(|value| value.get("seq"))
        .and_then(Value::as_u64);
    Ok(FetchMessagesResult {
        messages: entries,
        current_seq,
        missed_before,
        lost_to_bytes,
        lost_bytes,
    })
}
