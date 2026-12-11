/// The `member` field of a state file's `document`: the stable member key in hex, or `null` where
/// there is no document or it has none. A file from an older daemon has no field, and it proves
/// nothing.
pub(super) fn member_of(document: Option<&serde_json::Value>) -> serde_json::Value {
    let member = document
        .and_then(|document| document.get("member"))
        .and_then(serde_json::Value::as_str);
    member.map_or(serde_json::Value::Null, Into::into)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_state_file_with_a_member_key_gives_it_as_text() {
        let document = serde_json::json!({"member": "ab12", "pubkey": "cd34"});
        assert_eq!(
            super::member_of(Some(&document)),
            serde_json::json!("ab12"),
            "the file names the member, so the reader gives it as text"
        );
    }

    #[test]
    fn a_state_file_with_no_member_key_a_null_member_or_no_file_gives_null() {
        let without = serde_json::json!({"pubkey": "cd34"});
        let null = serde_json::json!({"member": null});
        let values = [
            super::member_of(Some(&without)),
            super::member_of(Some(&null)),
            super::member_of(None),
        ];
        assert!(
            values.iter().all(serde_json::Value::is_null),
            "a file with no proof of a member shows null: {values:?}"
        );
    }
}
