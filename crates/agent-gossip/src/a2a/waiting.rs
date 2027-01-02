use serde::{Deserialize, Serialize};

/// Whom a working task waits on, as the worker's last check-in said.
///
/// One value, so that a task cannot wait on its user and on its initiator at once. A check-in
/// states it again or clears it, and an end clears it.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum Waiting {
    /// The worker is at work, and the check-in clock runs.
    #[default]
    Nobody,
    /// The worker waits on its own user. A label only: the clock runs, and the initiator's alarm
    /// is a line for its user, not a turn for its agent.
    User,
    /// The worker parked the task until the initiator's next leg: nothing is owed to it, so
    /// neither the worker's reminder nor the initiator's alarm runs. Any leg of the initiator
    /// clears it. A question that needs an answer is `input-required` instead.
    Initiator,
}

impl Waiting {
    /// Whether the task waits on nobody, which is left off the wire and out of an event.
    #[must_use]
    pub fn is_nobody(&self) -> bool {
        *self == Self::Nobody
    }

    /// The value of the `mesh:waiting` key, and of the `waiting` field of an event.
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Nobody => "nobody",
            Self::User => "user",
            Self::Initiator => "initiator",
        }
    }

    /// The wait that an agent names with `waiting_on` (MCP) or `--waiting-on` (CLI): `user` or
    /// `initiator`. Nobody is named by leaving it out.
    ///
    /// # Errors
    /// Any other word.
    pub fn parse_on(text: &str) -> Result<Self, String> {
        match text {
            "user" => Ok(Self::User),
            "initiator" => Ok(Self::Initiator),
            other => Err(format!(
                "waiting-on is \"user\" or \"initiator\", not {other:?}"
            )),
        }
    }

    /// The value that a `mesh:waiting` key names. Anything else, the key left out included, is
    /// nobody: a peer cannot stop the clock with a word this build does not know.
    #[must_use]
    pub fn parse_wire(value: Option<&serde_json::Value>) -> Self {
        match value.and_then(serde_json::Value::as_str) {
            Some("user") => Self::User,
            Some("initiator") => Self::Initiator,
            Some(_) | None => Self::Nobody,
        }
    }
}
