//! Provider configuration, credential handling, model capabilities, and
//! OpenAI-compatible HTTP/SSE transport for `brush-ai`.

pub mod client;
pub mod config;
pub mod credentials;
pub mod error;

pub use client::{
    CompletionRequest, CompletionResponse, CompletionStream, LlmClient, Message, ModelInfo,
    OpenAiClient, Role, StreamEvent, ToolCall, ToolCallDelta, ToolDefinition, Usage,
};
pub use config::{
    AiConfig, CapabilityStatus, EffectiveSettings, InvocationOverrides, LimitsConfig,
    ModelCapabilities, OLLAMA_PRESET_URL, OPENAI_PRESET_URL, ProfileConfig, SessionOverrides,
    StartupMode, UiConfig, validate_and_normalize_base_url,
};
pub use credentials::{
    CredentialSource, CredentialStore, DefaultCredentialStore, MemoryCredentialStore, SecretString,
};
pub use error::{ConfigError, LlmError, LlmErrorCategory};
