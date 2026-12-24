use serde::{Deserialize, Serialize};

/// What one `poll` / `fetch_messages` read is. It decides where the read
/// starts, whether it parks, and whether it counts as the agent reading: only
/// a foreground read stamps the foreground clock, and only a drain (or an
/// `ack`) moves the daemon's read cursor and owes `read` receipts.
///
/// The agent never drains: its answer can be lost after the daemon served it,
/// so each of its cursor-less reads is confirmed with an `ack`.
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
    /// at once, and advances it.
    Drain,
    /// The agent's own long pull: parks until an event past the read cursor.
    /// The caller can be gone by then, and the daemon cannot see that, so it
    /// marks nothing read: the reader confirms what it got with an `ack`. The
    /// `id` is the reader's own, to withdraw the pull when its call is cancelled.
    Pull { id: u64 },
    /// The agent's own one-shot read: a pull that does not wait for an event. It
    /// serves what is past the read cursor, also when that is nothing, as soon
    /// as no batch waits for its `ack`. It marks nothing read for the same
    /// reason, and has the same `ack` and the same `id`.
    Take { id: u64 },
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
            (None, false, false) => Self::Drain,
            (Some(after), long, false) => Self::Read { after, long },
        }
    }

    pub(crate) fn is_long(self) -> bool {
        match self {
            Self::Bell | Self::Pull { .. } | Self::Watch => true,
            Self::Drain | Self::Take { .. } => false,
            Self::Read { long, .. } | Self::Peek { long, .. } => long,
        }
    }

    /// Whether the agent itself reads here what it has not read yet.
    pub(crate) fn is_own_read(self) -> bool {
        matches!(self, Self::Drain | Self::Pull { .. } | Self::Take { .. })
    }

    /// Whether this is the agent or its plugin reading: it stamps the
    /// foreground clock that `peers` reports.
    pub(crate) fn is_foreground(self) -> bool {
        matches!(
            self,
            Self::Drain | Self::Pull { .. } | Self::Take { .. } | Self::Read { .. } | Self::Watch
        )
    }

    pub(crate) fn after(self) -> Option<u64> {
        match self {
            Self::Bell | Self::Drain | Self::Pull { .. } | Self::Take { .. } | Self::Watch => None,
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
    Pull { id: u64 },
    Take { id: u64 },
    Watch,
}

impl From<PollWire> for PollRead {
    fn from(wire: PollWire) -> Self {
        match wire.mode {
            Some(WireMode::Watch) => Self::Watch,
            Some(WireMode::Pull { id }) => Self::Pull { id },
            Some(WireMode::Take { id }) => Self::Take { id },
            None => Self::new(wire.after, wire.long, wire.peek),
        }
    }
}

impl From<PollRead> for PollWire {
    fn from(read: PollRead) -> Self {
        Self {
            after: read.after(),
            long: read.is_long() && !matches!(read, PollRead::Pull { .. } | PollRead::Watch),
            peek: matches!(read, PollRead::Peek { .. }),
            mode: match read {
                PollRead::Watch => Some(WireMode::Watch),
                PollRead::Pull { id } => Some(WireMode::Pull { id }),
                PollRead::Take { id } => Some(WireMode::Take { id }),
                PollRead::Bell
                | PollRead::Drain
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
            PollRead::Drain,
            PollRead::Pull { id: u64::MAX },
            PollRead::Take { id: u64::MAX },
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
        let json = serde_json::to_string(&PollRead::Drain).expect("a poll read serializes");
        assert_eq!(json, "{}", "absent and false fields are left out");
    }
}
