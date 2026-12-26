use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::a2a::cursor::Cursor;
use crate::a2a::cursor_error::CursorError;

/// The word for the first event that the daemon holds.
const START: &str = "start";

/// Where a replay starts. A read with none continues from the last read of the daemon.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
#[non_exhaustive]
pub enum After {
    /// The first event that the daemon holds.
    Start,
    /// The event after this one.
    Cursor(Cursor),
}

impl FromStr for After {
    type Err = CursorError;

    fn from_str(text: &str) -> Result<Self, CursorError> {
        if text == START {
            return Ok(Self::Start);
        }
        text.parse().map(Self::Cursor)
    }
}

impl TryFrom<String> for After {
    type Error = CursorError;

    fn try_from(text: String) -> Result<Self, CursorError> {
        text.parse()
    }
}

impl From<After> for String {
    fn from(after: After) -> Self {
        match after {
            After::Start => START.to_owned(),
            After::Cursor(cursor) => cursor.to_string(),
        }
    }
}
