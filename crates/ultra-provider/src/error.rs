//! Provider errors. No variant holds a URL, a header, a token or a raw response body.

use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ProviderError {
    #[error("the request timed out")]
    Timeout,
    #[error("the connection failed")]
    Connect,
    #[error("the transport failed")]
    Transport,
    #[error("the credential was rejected (HTTP 401)")]
    Unauthorized,
    #[error("the server replied HTTP {status}")]
    Status {
        status: u16,
        rpc_status: Option<String>,
    },
    #[error("the response is larger than the limit")]
    BodyTooLarge,
    #[error("malformed response: {0}")]
    Malformed(&'static str),
    #[error("invalid argument: {0}")]
    InvalidArgument(&'static str),
    #[error("the public API needs a valid quota project")]
    QuotaProjectMissing,
    #[error("the account identity does not match the session")]
    SubjectMismatch,
    #[error("the kernel WebSocket failed")]
    WebSocket,
    /// `ename` is a name from a fixed list, never the text that the kernel sent.
    #[error("the kernel reported {ename}")]
    Kernel { ename: &'static str },
    #[error("the HTTP client could not be built")]
    ClientBuild,
}

impl ProviderError {
    /// A later attempt can succeed with the same input and credential.
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Timeout | Self::Connect | Self::Transport | Self::WebSocket => true,
            Self::Status { status, .. } => matches!(status, 408 | 429 | 500..=599),
            _ => false,
        }
    }
}
