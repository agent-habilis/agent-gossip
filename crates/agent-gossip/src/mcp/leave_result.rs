use serde::Serialize;

/// What the `leave_gossip` tool answers. A leave whose daemon did not confirm its stop answers `ok: false`,
/// so the agent does not take a running daemon for a closed one.
#[derive(Debug, Serialize)]
pub(crate) struct LeaveResult {
    pub(crate) ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) error: Option<String>,
}

impl LeaveResult {
    pub(crate) fn left() -> Self {
        Self {
            ok: true,
            error: None,
        }
    }

    pub(crate) fn unconfirmed(error: String) -> Self {
        Self {
            ok: false,
            error: Some(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::LeaveResult;

    #[test]
    fn an_unconfirmed_leave_answers_ok_false_with_the_text_of_the_error() {
        let text = "the daemon did not confirm its stop in 7 s";
        let json = serde_json::to_value(LeaveResult::unconfirmed(text.to_owned()))
            .expect("a struct of a bool and a string serializes");
        assert_eq!(
            json,
            serde_json::json!({ "ok": false, "error": text }),
            "the tool tells the agent why the leave failed"
        );
    }

    #[test]
    fn a_confirmed_leave_answers_ok_true_with_no_error_key() {
        let json = serde_json::to_value(LeaveResult::left())
            .expect("a struct of a bool and a string serializes");
        assert_eq!(
            json,
            serde_json::json!({ "ok": true }),
            "a closed node has no error text"
        );
    }
}
