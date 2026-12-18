use habilis_network::runtime::SetupError;
use rmcp::model::ErrorData as McpError;

use crate::api::JoinError;

/// A bad target/string is the caller's fault (`invalid_params`); a setup
/// failure is ours (`internal_error`). A live daemon of the nickname is neither: the request is refused
/// (`invalid_request`), and `data.reason` lets a client match it without reading the text.
pub(crate) fn join_error_to_mcp(error: JoinError) -> McpError {
    match error {
        JoinError::Resolve(error) => McpError::invalid_params(error.to_string(), None),
        JoinError::Setup(error) => match error.downcast_ref::<SetupError>() {
            Some(refusal @ SetupError::DaemonRuns { pid, .. }) => McpError::invalid_request(
                refusal.to_string(),
                Some(serde_json::json!({ "reason": "daemon_runs", "pid": pid })),
            ),
            _ => McpError::internal_error(format!("{error:#}"), None),
        },
    }
}

#[cfg(test)]
mod tests {
    use habilis_network::runtime::SetupError;
    use rmcp::model::ErrorCode;

    use super::join_error_to_mcp;
    use crate::api::JoinError;

    const MESH: &str = "3HUwLw2tgo15FvgqRBckue6iTFfSwuAXidiQuA6vrpoYZpSug11nR6g5rzaEsLjyLnD2wctm";

    #[test]
    fn a_join_that_a_live_daemon_refuses_names_the_reason() {
        let refused = SetupError::DaemonRuns {
            mesh: MESH.parse().expect("the test mesh id parses"),
            nickname: "lost-room".parse().expect("the test nickname parses"),
            pid: Some(4242),
        };
        let error = join_error_to_mcp(JoinError::Setup(
            anyhow::Error::from(refused).context("setup_mesh failed"),
        ));
        assert_eq!(error.code, ErrorCode::INVALID_REQUEST, "{error:?}");
        let data = error.data.expect("a refusal carries data for a script");
        assert_eq!(data["reason"], "daemon_runs", "{data}");
        assert_eq!(
            data["pid"], 4242,
            "a held lock names the daemon to stop: {data}"
        );
    }
}
