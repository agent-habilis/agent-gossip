use std::fmt;

/// Why a page got no membership, or could not close it.
#[derive(Debug)]
#[non_exhaustive]
pub enum BrowserError {
    /// What the page asked for names no mesh that it can join.
    Refused(anyhow::Error),
    /// The setup of the endpoint failed, or no relay answered.
    Setup(anyhow::Error),
    /// The node did not close.
    Leave(anyhow::Error),
}

impl fmt::Display for BrowserError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (Self::Refused(error) | Self::Setup(error) | Self::Leave(error)) = self;
        write!(formatter, "{error:#}")
    }
}

impl std::error::Error for BrowserError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        let (Self::Refused(error) | Self::Setup(error) | Self::Leave(error)) = self;
        let source: &(dyn std::error::Error + 'static) = error.as_ref();
        Some(source)
    }
}
