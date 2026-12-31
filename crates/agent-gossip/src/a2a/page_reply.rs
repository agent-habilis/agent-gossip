// The replies of `runtime::ipc`, which is part of the host half of the engine.

pub(crate) fn json_ack() -> String {
    serde_json::json!({"ok": true}).to_string()
}

pub(crate) fn json_error(error: &str) -> String {
    serde_json::json!({"ok": false, "error": error}).to_string()
}

#[cfg(all(test, feature = "host"))]
mod tests {
    use habilis_network::runtime::ipc;

    #[test]
    fn a_page_gets_the_replies_that_a_cli_gets() {
        assert_eq!(
            super::json_ack(),
            ipc::json_ack(),
            "a script reads 1 shape from both clients"
        );
        assert_eq!(
            super::json_error("a \"quoted\" reason"),
            ipc::json_error("a \"quoted\" reason"),
            "a failure has 1 shape in both clients"
        );
    }
}
