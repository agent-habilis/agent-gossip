pub(crate) fn command_line(mesh: &str, text: &str) -> String {
    serde_json::json!({ "command": "broadcast", "mesh": mesh, "body": text }).to_string()
}

/// The id of the sent message, or the reason why it was not sent.
pub(crate) fn sent_id(answer: &str) -> Result<String, String> {
    let answer: serde_json::Value =
        serde_json::from_str(answer).map_err(|error| format!("unreadable answer: {error}"))?;
    if let Some(id) = answer["id"].as_str() {
        return Ok(id.to_owned());
    }
    let reason = answer["error"].as_str();
    Err(reason.unwrap_or("the message was not sent").to_owned())
}

/// What the page gets for a sent message: its id, `waits_for_peer` when no peer is there yet, and
/// `not_reached` when peers gained nothing before they had it all.
pub(crate) fn receipt(answer: &str) -> Result<String, String> {
    let id = sent_id(answer)?;
    let answer: serde_json::Value =
        serde_json::from_str(answer).map_err(|error| format!("unreadable answer: {error}"))?;
    let mut receipt = serde_json::json!({ "id": id });
    if answer["waits_for_peer"] == true {
        receipt["waits_for_peer"] = true.into();
    }
    if answer["not_reached"].is_array() {
        receipt["not_reached"] = answer["not_reached"].clone();
    }
    Ok(receipt.to_string())
}
