//! Execution port traits and bounded observation types for the agent loop.

use std::path::PathBuf;

use async_trait::async_trait;
use thiserror::Error;
use tokio_util::sync::CancellationToken;

use crate::policy::ApprovedAction;

/// Minimal shell snapshot exposed to the agent and context resolver.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellContext {
    /// Current logical shell working directory.
    pub cwd: PathBuf,
    /// Exit status of the previous command.
    pub last_exit_status: i32,
    /// Explicitly opted-in recent shell commands (empty by default).
    pub recent_commands: Vec<String>,
}

/// Structured observation returned from executing an [`ApprovedAction`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Observation {
    /// Exit status code (0 indicates success).
    pub exit_code: i32,
    /// Bounded standard output text (UTF-8 lossy).
    pub stdout: String,
    /// Bounded standard error text (UTF-8 lossy).
    pub stderr: String,
    /// Whether `stdout` or `stderr` exceeded the retention budget and was truncated.
    pub truncated: bool,
    /// Execution duration in milliseconds.
    pub duration_ms: u64,
    /// Updated shell working directory if `cwd` changed during execution.
    pub new_cwd: Option<PathBuf>,
}

/// Errors produced by a [`CommandExecutor`].
#[derive(Debug, Error)]
pub enum ExecutorError {
    /// Action execution was cancelled.
    #[error("execution cancelled")]
    Cancelled,
    /// Path or filesystem error.
    #[error("filesystem error: {0}")]
    Io(#[from] std::io::Error),
    /// Invalid tool arguments or execution constraint violation.
    #[error("{0}")]
    Invalid(String),
    /// Underlying shell or process runtime error.
    #[error("execution error: {0}")]
    Runtime(String),
}

/// Port implemented by `brush-shell` (or a test double) to run approved tool actions
/// against the logical Brush shell instance.
#[async_trait]
pub trait CommandExecutor: Send {
    /// Executes an approved action cleanly under cancellation.
    ///
    /// # Errors
    ///
    /// Returns [`ExecutorError`] if execution fails or is cancelled.
    async fn execute(
        &mut self,
        action: ApprovedAction,
        cancel: &CancellationToken,
    ) -> Result<Observation, ExecutorError>;

    /// Returns the current shell working directory and last exit status.
    fn context(&self) -> ShellContext;
}
