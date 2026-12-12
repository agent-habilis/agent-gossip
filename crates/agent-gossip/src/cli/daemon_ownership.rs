use serde::{Deserialize, Serialize};

use crate::process_ref::ProcessRef;

/// Who a daemon belongs to, as its state file records it. The daemon writes it at start, from
/// `--session-pid`, so ownership is data the daemon carries, not a rule read from a file name or a
/// process tree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DaemonOwnership {
    /// The agent session the daemon lives for. It stops when this process ends.
    pub(crate) owner: Option<ProcessRef>,
}

impl DaemonOwnership {
    /// The ownership a state file's `document` records, or none if there is no document or it
    /// records none.
    pub(crate) fn of(document: Option<&serde_json::Value>) -> Self {
        document
            .and_then(|document| Self::deserialize(document).ok())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::DaemonOwnership;
    use crate::process_ref::ProcessRef;

    #[test]
    fn ownership_reads_from_the_state_file() {
        let document = serde_json::json!({
            "gossip": "g",
            "owner": {"pid": 7, "start": 9},
        });
        assert_eq!(
            DaemonOwnership::of(Some(&document)),
            DaemonOwnership {
                owner: Some(ProcessRef { pid: 7, start: 9 }),
            },
            "the other fields of the state file are ignored"
        );
        assert_eq!(
            DaemonOwnership::of(None),
            DaemonOwnership::default(),
            "a daemon not ready yet has no state file and no owner"
        );
    }
}
