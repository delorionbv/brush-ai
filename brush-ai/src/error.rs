//! Error types for `brush-ai`.

use thiserror::Error;

/// Errors arising from AI configuration, URL validation, or credential resolution.
#[derive(Debug, Error)]
pub enum ConfigError {
    /// Failed to read or write configuration file.
    #[error("configuration I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Failed to parse TOML configuration.
    #[error("invalid AI configuration: {0}")]
    Parse(#[from] toml::de::Error),

    /// Failed to serialize TOML configuration.
    #[error("failed to serialize AI configuration: {0}")]
    Serialize(#[from] toml::ser::Error),

    /// Unsupported schema version.
    #[error("unsupported AI config schema_version {0} (expected 1)")]
    UnsupportedSchemaVersion(u32),

    /// Invalid or disallowed endpoint URL.
    #[error("invalid endpoint URL: {0}")]
    InvalidUrl(String),

    /// Referenced profile does not exist.
    #[error("unknown AI profile '{0}'")]
    UnknownProfile(String),

    /// No profile or endpoint is configured.
    #[error("no AI profile configured; run 'ai setup' or '/setup'")]
    Unconfigured,

    /// Credential resolution failed (never includes secret material).
    #[error("credential unavailable: {0}")]
    Credential(String),

    /// Endpoint destination changed without credential re-association.
    #[error("endpoint destination changed to '{0}'; credential cannot be forwarded automatically")]
    OriginChanged(String),
}

/// Stable error categories for LLM provider operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LlmErrorCategory {
    /// Authentication or authorization failure (401/403).
    Auth,
    /// Rate limit exceeded (429).
    RateLimit,
    /// Request or stream timed out.
    Timeout,
    /// Endpoint, model, or parameter unsupported (400/404/422).
    Unsupported,
    /// Malformed HTTP/JSON/SSE protocol response.
    Protocol,
    /// Network or TLS transport failure.
    Transport,
    /// Cancelled by user or cancellation token.
    Cancelled,
    /// Response or payload exceeded configured byte bounds.
    LimitExceeded,
}

/// Errors returned by [`crate::LlmClient`] operations.
#[derive(Debug, Error)]
#[error("{category:?}: {message}")]
pub struct LlmError {
    /// Stable classification of the failure.
    pub category: LlmErrorCategory,
    /// Redacted human-readable diagnostic message (never contains credentials).
    pub message: String,
    /// Optional HTTP status code if available.
    pub status: Option<u16>,
    /// Optional server-suggested retry delay in seconds.
    pub retry_after_secs: Option<u64>,
}

impl LlmError {
    /// Constructs a new [`LlmError`].
    #[must_use]
    pub fn new(category: LlmErrorCategory, message: impl Into<String>) -> Self {
        Self {
            category,
            message: message.into(),
            status: None,
            retry_after_secs: None,
        }
    }

    /// Attaches an HTTP status code to the error.
    #[must_use]
    pub const fn with_status(mut self, status: u16) -> Self {
        self.status = Some(status);
        self
    }

    /// Attaches a `Retry-After` duration in seconds.
    #[must_use]
    pub const fn with_retry_after(mut self, secs: u64) -> Self {
        self.retry_after_secs = Some(secs);
        self
    }

    /// Returns whether this error is safe to retry before any output has been emitted.
    #[must_use]
    pub const fn is_retryable(&self) -> bool {
        matches!(
            self.category,
            LlmErrorCategory::RateLimit | LlmErrorCategory::Timeout | LlmErrorCategory::Transport
        )
    }
}
