use anyhow::Result;
use rmcp::model::ErrorData as McpError;

/// Parse an A2A task state from its friendly (kebab-case) name, the agent surface. The spellings a
/// model picks up elsewhere read as the same state: the wire's `TASK_STATE_INPUT_REQUIRED` (which
/// an `a2a_call` result shows), snake case, any letter case, and "cancelled".
pub(crate) fn parse_task_state(raw: &str) -> Result<crate::a2a::TaskState, McpError> {
    let trimmed = raw.trim();
    let bare = trimmed
        .strip_prefix("TASK_STATE_")
        .or_else(|| trimmed.strip_prefix("task_state_"))
        .unwrap_or(trimmed);
    let lowered = bare.to_ascii_lowercase();
    let words: Vec<&str> = lowered.split('_').collect();
    let kebab = words.join("-");
    let friendly = if kebab == "cancelled" {
        "canceled"
    } else {
        kebab.as_str()
    };
    crate::a2a::TaskState::parse_friendly(friendly).ok_or_else(|| {
        McpError::invalid_params(
            format!(
                "invalid task state '{raw}' (working|input-required|completed|failed|canceled|rejected)"
            ),
            None,
        )
    })
}

#[cfg(test)]
mod tests {
    use crate::a2a::TaskState;

    #[test]
    fn the_spellings_a_model_picks_up_read_as_the_same_state() {
        for (raw, state) in [
            ("input-required", TaskState::InputRequired),
            ("TASK_STATE_INPUT_REQUIRED", TaskState::InputRequired),
            ("input_required", TaskState::InputRequired),
            ("TASK_STATE_COMPLETED", TaskState::Completed),
            (" Completed ", TaskState::Completed),
            ("cancelled", TaskState::Canceled),
            ("rejected", TaskState::Rejected),
        ] {
            let parsed = super::parse_task_state(raw)
                .unwrap_or_else(|error| panic!("{raw:?} is refused: {error:?}"));
            assert_eq!(parsed, state, "{raw:?} reads as {state:?}");
        }
    }

    #[test]
    fn an_unknown_state_is_refused_with_the_valid_names() {
        let error = super::parse_task_state("done").expect_err("done is not a state");
        assert!(
            error.message.contains("rejected"),
            "the error lists every valid state: {}",
            error.message
        );
    }
}
