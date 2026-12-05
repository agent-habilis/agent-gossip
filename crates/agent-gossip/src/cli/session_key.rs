use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use super::agent_pid::{AgentPid, AgentPidError};

/// Longest key that names a session: a conversation id fits, a path does not.
const MAX_LEN: usize = 128;

/// The name of a managed session. It is the file name of the session's state
/// file and of its `.stderr` file, so it holds no character that leaves the
/// sessions folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionKey(String);

/// Why a string is not a session key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionKeyError(String);

impl SessionKey {
    /// The key that a command names: the one it was given, else the pid of
    /// the agent that runs it.
    pub(crate) fn resolve(given: Option<Self>) -> Result<Self, AgentPidError> {
        match given {
            Some(key) => Ok(key),
            None => AgentPid::of_this_process().map(|agent| Self::of_pid(agent.pid())),
        }
    }

    /// The key of a session that the agent pid names.
    pub(crate) fn of_pid(pid: u32) -> Self {
        Self(pid.to_string())
    }

    pub(crate) fn state_path(&self, base: &Path) -> PathBuf {
        base.join("sessions").join(format!("{}.json", self.0))
    }

    pub(crate) fn stderr_path(&self, base: &Path) -> PathBuf {
        base.join("sessions").join(format!("{}.stderr", self.0))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for SessionKey {
    type Err = SessionKeyError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let allowed = |byte: u8| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-');
        if raw.is_empty() || raw.len() > MAX_LEN {
            return Err(SessionKeyError(format!(
                "a session key has 1 to {MAX_LEN} characters"
            )));
        }
        if !raw.bytes().all(allowed) {
            return Err(SessionKeyError(
                "a session key uses only letters, digits, dot, underscore and dash".to_owned(),
            ));
        }
        if raw.bytes().all(|byte| byte == b'.') {
            return Err(SessionKeyError(
                "a session key is not a dot name".to_owned(),
            ));
        }
        Ok(Self(raw.to_owned()))
    }
}

impl From<SessionKey> for String {
    fn from(key: SessionKey) -> Self {
        key.0
    }
}

impl fmt::Display for SessionKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl fmt::Display for SessionKeyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for SessionKeyError {}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::SessionKey;

    #[test]
    fn a_conversation_id_and_a_pid_are_keys() {
        for raw in ["4af5bd0c-2f7d-4b19-9a5e-0c1f7f1a2b3c", "77641", "a.b_c-D9"] {
            let parsed: Result<SessionKey, _> = raw.parse();
            assert_eq!(
                parsed.map(|key| key.as_str().to_owned()),
                Ok(raw.to_owned()),
                "{raw} uses only letters, digits, dot, underscore and dash"
            );
        }
    }

    /// A key is a file name: a separator or a dot-dot would leave the sessions folder.
    #[test]
    fn a_key_that_could_leave_the_sessions_folder_is_refused() {
        for raw in [
            "", "../x", "a/b", "a\\b", "a b", "a\0b", "é", "a:b", "..", ".",
        ] {
            let parsed: Result<SessionKey, _> = raw.parse();
            assert!(
                parsed.is_err(),
                "{raw:?} must not parse: it is empty, or holds a character outside [A-Za-z0-9._-], or is a dot name"
            );
        }
    }

    #[test]
    fn a_key_of_129_characters_is_refused_and_128_is_taken() {
        let long = "a".repeat(129);
        let fits = "a".repeat(128);
        let too_long: Result<SessionKey, _> = long.parse();
        let at_limit: Result<SessionKey, _> = fits.parse();
        assert!(too_long.is_err(), "one character over the limit is refused");
        assert!(at_limit.is_ok(), "the limit itself is a key");
    }

    #[test]
    fn the_files_of_a_key_sit_in_the_sessions_folder() {
        let key = SessionKey::of_pid(42);
        assert_eq!(
            key.state_path(Path::new("/run/base")),
            Path::new("/run/base/sessions/42.json"),
            "the state file keeps the name that the pid form had before keys"
        );
        assert_eq!(
            key.stderr_path(Path::new("/run/base")),
            Path::new("/run/base/sessions/42.stderr"),
            "the stderr file sits beside the state file"
        );
    }
}
