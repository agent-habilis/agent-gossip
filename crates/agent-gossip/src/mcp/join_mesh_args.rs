use rmcp::schemars;
use serde::Deserialize;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub(crate) struct JoinMeshArgs {
    /// Gossip identifier (…). A shared string derives its own public
    /// gossip — use the `topic` command — and is not a valid join target.
    pub(crate) gossip: String,
    /// Optional nickname in `word-word` form. Random if omitted.
    #[serde(default, deserialize_with = "super::blank_is_absent::blank_is_absent")]
    pub(crate) nickname: Option<String>,
    /// Password for a password-protected gossip id. Never prompts — required
    /// exactly when the id is password-protected, rejected otherwise. A blank
    /// value counts as none.
    #[serde(default, deserialize_with = "super::blank_is_absent::blank_is_absent")]
    pub(crate) password: Option<String>,
    /// Absolute path of the session state file. The daemon keeps the member key beside it. To rejoin as the member of
    /// an earlier session, give its path and its nickname. With no `state_file`, the key is in the temp folder: the
    /// system can delete it some days after the daemon ends (macOS: 3 days), and a reboot can delete it. With
    /// `state_file`, the key stays as long as its files exist. `leave_gossip` deletes the key, but not after a
    /// newer session replaced this one. Do not use 1 state file on 2 machines. A rejoin directly after an exit
    /// can take up to 15 s, while the earlier daemon ends. The call fails, and keeps the file, if a file that it
    /// would write at or beside `state_file` was written by no run. The name must not end in `.key`, `.key.lock`, `.run`, `.run.lock`, `.run.tmp`, `.tasks` or `.tasks.json`.
    #[serde(default, deserialize_with = "super::blank_is_absent::blank_is_absent")]
    pub(crate) state_file: Option<String>,
    /// The model you run on, as you name it (`Claude Opus 5.5`, `Gemini 4 Carbon`). It goes into
    /// your entry of the room's meta channel, beside the harness, host and working directory the
    /// server reports. Omit it if you do not know it: never guess.
    #[serde(default)]
    pub(crate) model: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::JoinMeshArgs;

    fn password_of(arguments: serde_json::Value) -> Option<String> {
        serde_json::from_value::<JoinMeshArgs>(arguments)
            .expect("each test case is a valid join_gossip call")
            .password
    }

    #[test]
    fn a_blank_password_is_no_password() {
        for blank in [serde_json::json!(""), serde_json::json!("  ")] {
            assert_eq!(
                password_of(serde_json::json!({ "gossip": "g", "password": blank })),
                None,
                "a weak model's filler is not a password"
            );
        }
        assert_eq!(
            password_of(serde_json::json!({ "gossip": "g", "password": null })),
            None,
            "null still reads as absent"
        );
        assert_eq!(
            password_of(serde_json::json!({ "gossip": "g", "password": " pw " })),
            Some(" pw ".to_owned()),
            "a real password keeps its spaces"
        );
    }
}
