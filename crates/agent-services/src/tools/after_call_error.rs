//! The error of [`Tool::after_call`](crate::tools::Tool::after_call).

/// Why what a call sets off could not be set off.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum AfterCallError {
    /// The follow-up was refused and the message says why.
    #[error("{0}")]
    Refused(String),
    /// Anything else.
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}
