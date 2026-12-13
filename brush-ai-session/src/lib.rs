//! Interactive session state machine, mode routing, onboarding, and model picker.

pub mod onboarding;
pub mod session;

pub use onboarding::{run_model_picker, run_onboarding_wizard};
pub use session::{
    InputRoute, SessionError, SessionMode, SessionState, SharedAiSession, SlashCommand,
    format_ai_help, parse_slash_command, sanitize_prompt_segment,
};
