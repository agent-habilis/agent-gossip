use serde::{Deserialize, Serialize};

/// What one `poll` / `fetch_messages` read is. It decides where the read
/// starts, whether it parks, and whether it counts as the agent reading: only
/// a foreground read moves the daemon's read cursor, stamps the foreground
/// clock and sends `read` receipts.
///
/// On the IPC wire it stays the three optional fields `after`, `long` and
/// `peek`, each left out when absent or false.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "PollWire", into = "PollWire")]
pub(crate) enum PollRead {
    /// A cursor-less long poll: parks until a waking event that no foreground
    /// read has served. Its output is discarded, so it marks nothing read.
    Bell,
    /// A cursor-less read: serves everything past the daemon's read cursor
    /// and advances it.
    Drain,
    /// A read from the reader's own cursor, parked when `long`. What it serves
    /// is read, so it advances the daemon's cursor too, and the bell does not
    /// ring again for it.
    Read { after: u64, long: bool },
    /// Serves like a read and marks nothing read: the cursor, the bell and the
    /// senders' `read` receipts stay as they were. For a reader beside the
    /// agent, such as the inbox app. No `after` starts at the daemon's cursor.
    Peek { after: Option<u64>, long: bool },
}

impl PollRead {
    /// The read the wire fields name.
    pub(crate) fn new(after: Option<u64>, long: bool, peek: bool) -> Self {
        match (after, long, peek) {
            (after, long, true) => Self::Peek { after, long },
            (None, true, false) => Self::Bell,
            (None, false, false) => Self::Drain,
            (Some(after), long, false) => Self::Read { after, long },
        }
    }

    /// Whether the read parks when nothing is there yet.
    pub(crate) fn is_long(self) -> bool {
        match self {
            Self::Bell => true,
            Self::Drain => false,
            Self::Read { long, .. } | Self::Peek { long, .. } => long,
        }
    }

    /// Whether this is the agent reading: it stamps the foreground clock, and
    /// what it serves moves the daemon's read cursor.
    pub(crate) fn is_foreground(self) -> bool {
        matches!(self, Self::Drain | Self::Read { .. })
    }

    /// Whether the read sends `read` receipts before it serves: an immediate
    /// foreground read. A parked read is served later by the loop, which
    /// sends none.
    pub(crate) fn sends_receipts(self) -> bool {
        matches!(self, Self::Drain | Self::Read { long: false, .. })
    }

    /// The reader's own cursor, if it keeps one.
    pub(crate) fn after(self) -> Option<u64> {
        match self {
            Self::Bell | Self::Drain => None,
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
}

impl From<PollWire> for PollRead {
    fn from(wire: PollWire) -> Self {
        Self::new(wire.after, wire.long, wire.peek)
    }
}

impl From<PollRead> for PollWire {
    fn from(read: PollRead) -> Self {
        Self {
            after: read.after(),
            long: read.is_long(),
            peek: matches!(read, PollRead::Peek { .. }),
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
