use std::error::Error;
use std::fmt;

/// Why a scan of a JSONC config stopped, with the byte where the open item starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(kani, derive(kani::Arbitrary))]
pub(crate) enum ScanError {
    OpenComment(usize),
    OpenString(usize),
    OpenValue(usize),
    NoValue(usize),
    EndOfConfig,
}

impl fmt::Display for ScanError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OpenComment(at) => write!(out, "a comment near byte {at} does not end"),
            Self::OpenString(at) => write!(out, "a string near byte {at} does not end"),
            Self::OpenValue(at) => write!(out, "a value near byte {at} does not end"),
            Self::NoValue(at) => write!(out, "the config is not valid JSON near byte {at}"),
            Self::EndOfConfig => out.write_str("the config ends where a value should be"),
        }
    }
}

impl Error for ScanError {}

/// The index past the whitespace and comments at `at`.
pub(crate) fn skip_trivia(bytes: &[u8], at: usize) -> Result<usize, ScanError> {
    let mut end = at;
    loop {
        if opens_comment(bytes, end) {
            end = comment_end(bytes, end)?;
        } else if bytes.get(end).is_some_and(u8::is_ascii_whitespace) {
            end += 1;
        } else {
            return Ok(end);
        }
    }
}

/// Whether a comment opens at `at`.
fn opens_comment(bytes: &[u8], at: usize) -> bool {
    bytes.get(at) == Some(&b'/') && matches!(bytes.get(at + 1), Some(b'/' | b'*'))
}

/// The index past the comment that opens at `start`: past its `*/`, or at the end of its line.
#[cfg_attr(kani, kani::requires(opens_comment(bytes, start)))]
#[cfg_attr(kani, kani::ensures(|end| end.is_err() || proofs::is_cut(bytes, start, *end)))]
fn comment_end(bytes: &[u8], start: usize) -> Result<usize, ScanError> {
    let is_line = bytes[start + 1] == b'/';
    let mut at = start + 2;
    while let Some(byte) = bytes.get(at) {
        if is_line && *byte == b'\n' {
            return Ok(at);
        }
        if !is_line && *byte == b'*' && bytes.get(at + 1) == Some(&b'/') {
            return Ok(at + 2);
        }
        at += 1;
    }
    if is_line {
        Ok(at)
    } else {
        Err(ScanError::OpenComment(start))
    }
}

/// The index past the string that opens at `start`.
#[cfg_attr(kani, kani::requires(start < bytes.len() && bytes[start] == b'"'))]
#[cfg_attr(kani, kani::ensures(|end| end.is_err() || proofs::is_cut(bytes, start, *end)))]
pub(crate) fn string_end(bytes: &[u8], start: usize) -> Result<usize, ScanError> {
    let mut at = start + 1;
    while let Some(byte) = bytes.get(at) {
        match byte {
            b'\\' => at += 2,
            b'"' => return Ok(at + 1),
            _ => at += 1,
        }
    }
    Err(ScanError::OpenString(start))
}

/// The index past the value that starts at `start`.
pub(crate) fn value_end(bytes: &[u8], start: usize) -> Result<usize, ScanError> {
    match bytes.get(start) {
        Some(b'"') => string_end(bytes, start),
        Some(b'{' | b'[') => bracket_end(bytes, start),
        Some(_) => {
            let mut at = start;
            while bytes
                .get(at)
                .is_some_and(|byte| !byte.is_ascii_whitespace() && !b",}]/".contains(byte))
            {
                at += 1;
            }
            if at == start {
                return Err(ScanError::NoValue(start));
            }
            Ok(at)
        }
        None => Err(ScanError::EndOfConfig),
    }
}

/// The index past the object or array that opens at `start`.
fn bracket_end(bytes: &[u8], start: usize) -> Result<usize, ScanError> {
    let mut depth = 0usize;
    let mut at = start;
    while let Some(byte) = bytes.get(at) {
        at = match byte {
            b'"' => string_end(bytes, at)?,
            b'/' if opens_comment(bytes, at) => comment_end(bytes, at)?,
            b'{' | b'[' => {
                depth += 1;
                at + 1
            }
            b'}' | b']' if depth == 1 => return Ok(at + 1),
            b'}' | b']' => {
                depth -= 1;
                at + 1
            }
            _ => at + 1,
        };
    }
    Err(ScanError::OpenValue(start))
}

#[cfg(kani)]
mod proofs;
