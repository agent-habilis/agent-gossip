use std::fmt;

/// The text is not a cursor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct CursorError;

impl fmt::Display for CursorError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(
            "a cursor is `<daemon>.<seq>`: 16 lowercase hex digits, a dot, and a number with no leading zero",
        )
    }
}

impl std::error::Error for CursorError {}
