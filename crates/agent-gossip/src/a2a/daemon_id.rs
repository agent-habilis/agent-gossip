use std::fmt;

use rand::rngs::OsRng;

/// The hex digits that a daemon id is written with: 64 bits.
const DIGITS: usize = 16;

/// Names one daemon, drawn from the OS at its start. It is an id and no secret: nothing is safe because somebody
/// does not know it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DaemonId(u64);

impl DaemonId {
    pub(crate) fn drawn() -> Self {
        use rand::TryRngCore as _;

        let bits = OsRng
            .try_next_u64()
            .expect("a host with no random bytes can also not make a member key");
        Self(bits)
    }

    /// The id that `text` writes, or `None`: an id has 1 spelling.
    pub(crate) fn read(text: &str) -> Option<Self> {
        let lowercase_hex = |byte: u8| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
        if text.len() != DIGITS || !text.bytes().all(lowercase_hex) {
            return None;
        }
        u64::from_str_radix(text, 16).ok().map(Self)
    }

    #[cfg(test)]
    pub(crate) fn of(bits: u64) -> Self {
        Self(bits)
    }
}

impl fmt::Display for DaemonId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{:0width$x}", self.0, width = DIGITS)
    }
}
