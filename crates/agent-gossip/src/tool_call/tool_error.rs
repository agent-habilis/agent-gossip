use serde_json::Value;

/// Why a tool call fails, apart from the protocol that reports it.
#[derive(Debug)]
pub(crate) enum ToolError {
    /// The caller can correct the call. `data` is what the refusal says beside its text.
    BadArgument {
        message: String,
        data: Option<Value>,
    },
    Failed(String),
}

impl ToolError {
    pub(crate) fn bad_argument(message: impl Into<String>) -> Self {
        Self::BadArgument {
            message: message.into(),
            data: None,
        }
    }

    pub(crate) fn failed(message: impl Into<String>) -> Self {
        Self::Failed(message.into())
    }

    #[cfg(any(test, not(feature = "host")))]
    pub(crate) fn text(&self) -> &str {
        match self {
            Self::BadArgument { message, .. } | Self::Failed(message) => message,
        }
    }
}
