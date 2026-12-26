use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::a2a::cursor_error::CursorError;
use crate::a2a::daemon_id::DaemonId;

/// A position in the events of one daemon, written `<daemon>.<seq>`.
///
/// A daemon counts its events from 1, and `seq` 0 is before the first one. A number alone can reach an event of a
/// newer daemon that has the same mesh and nickname. This cannot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Cursor {
    daemon: DaemonId,
    seq: u64,
}

impl Cursor {
    pub(crate) fn new(daemon: DaemonId, seq: u64) -> Self {
        Self { daemon, seq }
    }

    /// The daemon that gave this cursor.
    #[must_use]
    pub fn daemon(self) -> DaemonId {
        self.daemon
    }

    /// The number of the event at that daemon, or 0 before its first one.
    #[must_use]
    pub fn seq(self) -> u64 {
        self.seq
    }
}

impl fmt::Display for Cursor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}.{}", self.daemon, self.seq)
    }
}

impl FromStr for Cursor {
    type Err = CursorError;

    fn from_str(text: &str) -> Result<Self, CursorError> {
        let (daemon, number) = text.split_once('.').ok_or(CursorError)?;
        // `parse` takes a sign and leading zeros, and a cursor has 1 spelling.
        let leading_zero = number.len() > 1 && number.starts_with('0');
        if leading_zero || !number.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(CursorError);
        }
        let seq = number.parse().map_err(|_| CursorError)?;
        Ok(Self {
            daemon: DaemonId::read(daemon).ok_or(CursorError)?,
            seq,
        })
    }
}

impl TryFrom<String> for Cursor {
    type Error = CursorError;

    fn try_from(text: String) -> Result<Self, CursorError> {
        text.parse()
    }
}

impl From<Cursor> for String {
    fn from(cursor: Cursor) -> Self {
        cursor.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::Cursor;
    use crate::a2a::daemon_id::DaemonId;

    #[test]
    fn a_cursor_reads_back_from_its_text() {
        for (daemon, seq, text) in [
            (0x1f, 0, "000000000000001f.0"),
            (0x1f, 1, "000000000000001f.1"),
            (u64::MAX, u64::MAX, "ffffffffffffffff.18446744073709551615"),
        ] {
            let cursor = Cursor::new(DaemonId::of(daemon), seq);

            assert_eq!(cursor.to_string(), text, "daemon {daemon}, seq {seq}");
            assert_eq!(text.parse(), Ok(cursor), "{text}");
        }
    }

    #[test]
    fn each_other_form_is_refused() {
        for text in [
            "",
            "7",
            "000000000000001f",
            "000000000000001f.",
            ".1",
            "000000000000001F.1",
            "00000000000001f.1",
            "0000000000000001f.1",
            "000000000000001g.1",
            "+00000000000001f.1",
            "000000000000001f.00",
            "000000000000001f.01",
            "000000000000001f.+1",
            "000000000000001f.-1",
            "000000000000001f.1.1",
            "000000000000001f. 1",
            "000000000000001f.18446744073709551616",
            "start",
        ] {
            let parsed: Result<Cursor, _> = text.parse();

            assert!(parsed.is_err(), "`{text}` reads as {parsed:?}");
        }
    }
}
