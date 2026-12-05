use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::process_ref::ProcessRef;

/// Who a daemon belongs to, as its state file records it. The daemon writes both at start, from
/// `--session-pid` and the hidden `--holder-pid`, so ownership is data the daemon carries, not a rule
/// read from a file name or a process tree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DaemonOwnership {
    /// The agent session the daemon lives for. It stops when this process ends.
    pub(crate) owner: Option<ProcessRef>,
    /// The MCP server that started the daemon and serves it, so 2 servers under 1 session keep their
    /// rooms apart. Absent on a daemon that the CLI started.
    pub(crate) holder: Option<ProcessRef>,
}

impl DaemonOwnership {
    /// The ownership recorded in `state_file`, or none if the file is missing or records none.
    pub(crate) fn read(state_file: &Path) -> Self {
        std::fs::read_to_string(state_file)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::DaemonOwnership;
    use crate::process_ref::ProcessRef;

    #[test]
    fn ownership_reads_from_the_state_file() {
        let dir = std::env::temp_dir().join(format!("session-owner-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("the temp dir is writable");
        let path = dir.join("state.json");
        std::fs::write(
            &path,
            r#"{"gossip":"g","owner":{"pid":7,"start":9},"holder":{"pid":8,"start":10}}"#,
        )
        .expect("the temp dir is writable");
        assert_eq!(
            DaemonOwnership::read(&path),
            DaemonOwnership {
                owner: Some(ProcessRef { pid: 7, start: 9 }),
                holder: Some(ProcessRef { pid: 8, start: 10 }),
            },
            "the other fields of the state file are ignored"
        );
        assert_eq!(
            DaemonOwnership::read(&dir.join("missing.json")),
            DaemonOwnership::default(),
            "a daemon not ready yet has no state file and no owner"
        );
    }
}
