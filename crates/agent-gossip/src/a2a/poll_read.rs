use serde::{Deserialize, Serialize};

/// What one `poll` / `fetch_messages` read is. It decides where the read
/// starts, whether it parks, and whether it counts as the agent reading: only
/// a foreground read stamps the foreground clock, and only a drain (or an
/// `ack`) moves the daemon's read cursor and owes `read` receipts.
///
/// On the IPC wire it stays optional fields (`after`, `long`, `peek`, `mode`),
/// each left out when absent or false.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "PollWire", into = "PollWire")]
pub(crate) enum PollRead {
    /// A cursor-less long poll: parks until a waking event that no foreground
    /// read has served. Its output is discarded, so it marks nothing read.
    Bell,
    /// A cursor-less read: serves everything past the daemon's read cursor
    /// and advances it, parked when `long`. The agent's own pull.
    Drain { long: bool },
    /// A replay from the reader's own cursor, parked when `long`. It moves no
    /// cursor: a replay must not confirm a batch a plugin still has to deliver.
    Read { after: u64, long: bool },
    /// Serves like a read and marks nothing read: the cursor, the bell and the
    /// senders' `read` receipts stay as they were. For a reader beside the
    /// agent, such as the inbox app. No `after` starts at the daemon's cursor.
    Peek { after: Option<u64>, long: bool },
    /// A plugin's push watch: the events its session has not confirmed, each
    /// shown event only once unless it is a turn still to deliver. Moves the
    /// shown mark, never the read cursor: the plugin confirms with an `ack`.
    Watch,
}

impl PollRead {
    pub(crate) fn new(after: Option<u64>, long: bool, peek: bool) -> Self {
        match (after, long, peek) {
            (after, long, true) => Self::Peek { after, long },
            (None, true, false) => Self::Bell,
            (None, false, false) => Self::Drain { long: false },
            (Some(after), long, false) => Self::Read { after, long },
        }
    }

    pub(crate) fn is_long(self) -> bool {
        match self {
            Self::Bell | Self::Watch => true,
            Self::Drain { long } | Self::Read { long, .. } | Self::Peek { long, .. } => long,
        }
    }

    /// Whether this is the agent or its plugin reading: it stamps the
    /// foreground clock that `peers` reports.
    pub(crate) fn is_foreground(self) -> bool {
        matches!(self, Self::Drain { .. } | Self::Read { .. } | Self::Watch)
    }

    pub(crate) fn after(self) -> Option<u64> {
        match self {
            Self::Bell | Self::Drain { .. } | Self::Watch => None,
            Self::Read { after, .. } => Some(after),
            Self::Peek { after, .. } => after,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct PollWire {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    after: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    long: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    peek: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mode: Option<WireMode>,
}

/// The reads the three flags cannot tell apart.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum WireMode {
    /// A long cursor-less read that drains, as opposed to the bell.
    Drain,
    Watch,
}

impl From<PollWire> for PollRead {
    fn from(wire: PollWire) -> Self {
        match wire.mode {
            Some(WireMode::Watch) => Self::Watch,
            Some(WireMode::Drain) if wire.after.is_none() && !wire.peek => {
                Self::Drain { long: wire.long }
            }
            Some(WireMode::Drain) | None => Self::new(wire.after, wire.long, wire.peek),
        }
    }
}

impl From<PollRead> for PollWire {
    fn from(read: PollRead) -> Self {
        Self {
            after: read.after(),
            long: read.is_long() && !matches!(read, PollRead::Watch),
            peek: matches!(read, PollRead::Peek { .. }),
            mode: match read {
                PollRead::Watch => Some(WireMode::Watch),
                PollRead::Drain { long: true } => Some(WireMode::Drain),
                PollRead::Bell
                | PollRead::Drain { long: false }
                | PollRead::Read { .. }
                | PollRead::Peek { .. } => None,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PollRead;

    #[test]
    fn every_read_survives_the_wire() {
        for read in [
            PollRead::Bell,
            PollRead::Drain { long: false },
            PollRead::Drain { long: true },
            PollRead::Watch,
            PollRead::Read {
                after: 7,
                long: false,
            },
            PollRead::Read {
                after: 7,
                long: true,
            },
            PollRead::Peek {
                after: Some(3),
                long: true,
            },
            PollRead::Peek {
                after: None,
                long: false,
            },
        ] {
            let json = serde_json::to_string(&read).expect("a poll read serializes");
            let back: PollRead = serde_json::from_str(&json).expect("the JSON came from serde");
            assert_eq!(back, read, "{json} reads back as the same read");
        }
    }

    #[test]
    fn a_drain_puts_nothing_on_the_wire() {
        let json = serde_json::to_string(&PollRead::Drain { long: false })
            .expect("a poll read serializes");
        assert_eq!(json, "{}", "absent and false fields are left out");
    }
}
