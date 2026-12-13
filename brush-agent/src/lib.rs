//! Bounded interactive agent loop, tool schemas, policy enforcement, and executor port.

pub mod executor;
pub mod loop_runner;
pub mod policy;

pub use executor::{CommandExecutor, ExecutorError, Observation, ShellContext};
pub use loop_runner::{
    AgentError, AgentLoop, AgentOutcome, AgentUi, ApprovalDecision, NullAgentUi, tool_definitions,
};
pub use policy::{
    ActionDecision, ApprovedAction, PendingApproval, PolicyGate, ToolAction, parse_tool_call,
};
