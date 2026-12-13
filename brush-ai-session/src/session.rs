//! Deterministic session state, mode switching, input routing, and status/context reporting.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use brush_ai::{
    AiConfig, CapabilityStatus, ConfigError, CredentialSource, CredentialStore as _,
    DefaultCredentialStore, EffectiveSettings, InvocationOverrides, LlmError, Message,
    OpenAiClient, SecretString, SessionOverrides, StartupMode, Usage,
};
use brush_ai_context::{ResolveOptions, StdFs, resolve_instructions};
use tokio::sync::Mutex;

/// Maximum displayed length of the AI prompt mode indicator segment.
const MAX_PROMPT_SEGMENT_CHARS: usize = 42;

/// Active interactive shell input mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SessionMode {
    /// Standard Bash-compatible shell mode.
    #[default]
    Shell,
    /// Natural-language interactive AI mode (`!` escapes to shell, `/` runs AI commands).
    Ai,
}

/// Session-layer errors.
#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    /// Configuration failure.
    #[error("{0}")]
    Config(#[from] ConfigError),
    /// Provider / HTTP failure.
    #[error("{0}")]
    Llm(#[from] LlmError),
    /// Attempted session mutation inside a subshell or pipeline.
    #[error("cannot modify AI session state from a subshell, pipeline, or background job")]
    SubshellMutationForbidden,
    /// Unknown slash command entered in AI mode.
    #[error("unknown slash command '{0}'; type /help for available commands")]
    UnknownSlashCommand(String),
    /// Invalid command usage.
    #[error("{0}")]
    Usage(String),
    /// Operation cancelled by user.
    #[error("cancelled")]
    Cancelled,
    /// Terminal I/O error.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Slash commands available in AI mode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SlashCommand {
    /// Switch back to SHELL mode (`/shell`).
    Shell,
    /// Launch interactive onboarding wizard (`/setup`).
    Setup,
    /// Open interactive model picker or refresh catalog (`/models [refresh]`).
    Models {
        /// Whether to force network refresh.
        refresh: bool,
    },
    /// Set active session model ID (`/model ID`).
    ModelSet {
        /// Target model identifier.
        model: String,
    },
    /// Switch active session profile (`/profile NAME`).
    ProfileUse {
        /// Target profile name.
        profile: String,
    },
    /// Show current local AI settings, capabilities, and usage (`/status`).
    Status,
    /// Show resolved project instruction files and digests (`/context`).
    Context,
    /// Clear the active agent conversation (`/reset`).
    Reset,
    /// Print AI commands and keybindings (`/help`).
    Help,
}

/// Routing decision produced for a single line submitted at the interactive prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputRoute {
    /// Empty/whitespace line in AI mode — do nothing.
    Noop,
    /// Standard shell command (in SHELL mode).
    ShellCommand(String),
    /// Explicit `!command` shell escape from AI mode.
    ShellEscape(String),
    /// Parsed slash command in AI mode.
    Slash(SlashCommand),
    /// Natural-language goal dispatched to the interactive agent.
    AgentGoal(String),
}

/// Owns all per-session AI configuration, overrides, draft buffers, and conversation transcript.
pub struct SessionState {
    /// Current interactive input mode.
    pub mode: SessionMode,
    /// Loaded on-disk/default AI configuration (mutated only when saved or explicitly updated).
    pub config: AiConfig,
    /// Path where `config` is persisted.
    pub config_path: Option<PathBuf>,
    /// Session-scoped profile/model overrides.
    pub overrides: SessionOverrides,
    /// In-memory credential fallback alongside OS keyring/env sources.
    pub credentials: DefaultCredentialStore,
    /// Draft buffer saved when leaving SHELL mode.
    pub shell_draft: (String, usize),
    /// Draft buffer saved when leaving AI mode.
    pub ai_draft: (String, usize),
    /// Separate local AI goal history (never merged into shell history).
    pub ai_history: Vec<String>,
    /// Bounded conversation messages for follow-up AI goals in the same profile/scope.
    pub conversation: Vec<Message>,
    /// Scope directory associated with `conversation`.
    pub conversation_scope: Option<PathBuf>,
    /// Cumulative token usage observed in this session (only when provider reported it).
    pub last_usage: Option<Usage>,
    /// Recent redacted command lines opted in manually (if any).
    pub recent_commands: Vec<String>,
    /// Whether AI was disabled for this process via `--no-ai`.
    pub ai_disabled: bool,
    /// Configuration load warning preserved so SHELL mode can still start normally.
    pub config_load_warning: Option<String>,
}

impl Default for SessionState {
    fn default() -> Self {
        Self::load_default(false, false)
    }
}

impl SessionState {
    /// Initializes session state from `$XDG_CONFIG_HOME/brush/ai.toml` without failing
    /// SHELL startup if the config file is absent or invalid.
    #[must_use]
    pub fn load_default(ai_disabled: bool, force_ai_mode: bool) -> Self {
        let config_path = AiConfig::default_path().ok();
        let (config, config_load_warning) = match config_path.as_deref() {
            Some(p) => match AiConfig::load_from(p) {
                Ok(c) => (c, None),
                Err(e) => (AiConfig::default(), Some(e.to_string())),
            },
            None => (AiConfig::default(), None),
        };

        let mode = if ai_disabled {
            SessionMode::Shell
        } else if force_ai_mode || config.startup_mode == StartupMode::Ai {
            SessionMode::Ai
        } else {
            SessionMode::Shell
        };

        Self {
            mode,
            config,
            config_path,
            overrides: SessionOverrides::default(),
            credentials: DefaultCredentialStore::default(),
            shell_draft: (String::new(), 0),
            ai_draft: (String::new(), 0),
            ai_history: Vec::new(),
            conversation: Vec::new(),
            conversation_scope: None,
            last_usage: None,
            recent_commands: Vec::new(),
            ai_disabled,
            config_load_warning,
        }
    }

    /// Ensures the caller is running in the root interactive shell, not a subshell or pipeline.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::SubshellMutationForbidden`] when `is_subshell` is `true`.
    pub const fn ensure_not_subshell(is_subshell: bool) -> Result<(), SessionError> {
        if is_subshell {
            Err(SessionError::SubshellMutationForbidden)
        } else {
            Ok(())
        }
    }

    /// Returns `true` when at least one profile resolves successfully (or config has profiles).
    #[must_use]
    pub fn has_valid_profile(&self) -> bool {
        self.effective_settings(&InvocationOverrides::default())
            .is_ok()
    }

    /// Resolves effective endpoint, profile, model, and limits for an invocation.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] if unconfigured, profile is missing, or URL origin changed.
    pub fn effective_settings(
        &self,
        invocation: &InvocationOverrides,
    ) -> Result<EffectiveSettings, ConfigError> {
        EffectiveSettings::resolve(&self.config, &self.overrides, invocation, &|k| {
            std::env::var(k).ok()
        })
    }

    /// Resolves the credential secret for `effective` without storing it on disk.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] if credential lookup fails or origin mismatch occurs.
    pub fn resolve_credential(
        &self,
        effective: &EffectiveSettings,
    ) -> Result<Option<SecretString>, ConfigError> {
        self.credentials.resolve(
            &effective.profile_name,
            &effective.base_url,
            &effective.credential,
        )
    }

    /// Builds an [`OpenAiClient`] for the current effective settings.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError`] if settings, credentials, or HTTP client construction fails.
    pub fn build_client(
        &self,
        invocation: &InvocationOverrides,
    ) -> Result<(EffectiveSettings, OpenAiClient), SessionError> {
        let effective = self.effective_settings(invocation)?;
        let secret = self.resolve_credential(&effective)?;
        let timeout = std::time::Duration::from_secs(effective.limits.request_timeout_seconds);
        let client = OpenAiClient::new(
            &effective.base_url,
            secret,
            timeout,
            effective.limits.max_response_bytes,
        )?;
        Ok((effective, client))
    }

    /// Returns the sanitized AI prompt segment when in AI mode, or `None` in SHELL mode
    /// (preserving `PS1` untouched).
    #[must_use]
    pub fn prompt_segment(&self) -> Option<String> {
        if self.mode == SessionMode::Shell || !self.config.ui.show_model {
            if self.mode == SessionMode::Ai {
                return Some(String::from("[AI]"));
            }
            return None;
        }

        let label = match self.effective_settings(&InvocationOverrides::default()) {
            Ok(eff) => format!("AI:{}/{}", eff.profile_name, eff.model),
            Err(_) => String::from("AI:unconfigured"),
        };

        Some(sanitize_prompt_segment(&label, MAX_PROMPT_SEGMENT_CHARS))
    }

    /// Toggles between SHELL and AI modes, swapping separate draft editor buffers.
    pub fn toggle_mode(
        &mut self,
        current_buffer: (String, usize),
    ) -> (SessionMode, (String, usize)) {
        let target = match self.mode {
            SessionMode::Shell => SessionMode::Ai,
            SessionMode::Ai => SessionMode::Shell,
        };
        let restored = self.switch_mode(target, Some(current_buffer));
        (self.mode, restored.unwrap_or_default())
    }

    /// Switches to `target` mode, optionally preserving `current_buffer` for the outgoing mode
    /// and returning the saved draft buffer for the incoming mode.
    pub fn switch_mode(
        &mut self,
        target: SessionMode,
        current_buffer: Option<(String, usize)>,
    ) -> Option<(String, usize)> {
        if self.mode == target {
            return None;
        }
        if let Some(buf) = current_buffer {
            match self.mode {
                SessionMode::Shell => self.shell_draft = buf,
                SessionMode::Ai => self.ai_draft = buf,
            }
        }
        self.mode = target;
        Some(match target {
            SessionMode::Shell => self.shell_draft.clone(),
            SessionMode::Ai => self.ai_draft.clone(),
        })
    }

    /// Sets the session profile override and clears the active agent conversation so
    /// transcripts are never silently sent across endpoints/profiles.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::Config`] if `profile` does not exist.
    pub fn set_session_profile(&mut self, profile: &str) -> Result<(), SessionError> {
        if !self.config.profiles.contains_key(profile) {
            return Err(SessionError::Config(ConfigError::UnknownProfile(
                profile.to_owned(),
            )));
        }
        self.overrides.profile = Some(profile.to_owned());
        self.overrides.model = None;
        self.conversation.clear();
        Ok(())
    }

    /// Sets the session model override without altering saved defaults on disk.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::Usage`] if `model` is empty.
    pub fn set_session_model(&mut self, model: &str) -> Result<(), SessionError> {
        let trimmed = model.trim();
        if trimmed.is_empty() {
            return Err(SessionError::Usage(String::from(
                "model ID cannot be empty",
            )));
        }
        self.overrides.model = Some(trimmed.to_owned());
        Ok(())
    }

    /// Clears conversation history without modifying shell state (cwd, variables, functions).
    pub fn reset_conversation(&mut self) {
        self.conversation.clear();
        self.last_usage = None;
    }

    /// Routes an interactive input line according to the active [`SessionMode`].
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::UnknownSlashCommand`] or [`SessionError::Usage`] on bad slash input.
    pub fn route_input(&self, raw: &str) -> Result<InputRoute, SessionError> {
        match self.mode {
            SessionMode::Shell => Ok(InputRoute::ShellCommand(raw.to_owned())),
            SessionMode::Ai => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return Ok(InputRoute::Noop);
                }
                if let Some(shell_cmd) = raw.strip_prefix('!') {
                    if shell_cmd.trim().is_empty() {
                        return Ok(InputRoute::Noop);
                    }
                    return Ok(InputRoute::ShellEscape(shell_cmd.to_owned()));
                }
                if trimmed.starts_with('/') {
                    let slash = parse_slash_command(trimmed)?;
                    return Ok(InputRoute::Slash(slash));
                }
                Ok(InputRoute::AgentGoal(trimmed.to_owned()))
            }
        }
    }

    /// Formats local session settings, capabilities, and usage for `/status` and `ai status`.
    /// Never includes secrets.
    #[must_use]
    pub fn format_status(&self) -> String {
        let mut out = String::new();
        let mode_str = match self.mode {
            SessionMode::Shell => "shell",
            SessionMode::Ai => "ai",
        };
        let _ = writeln!(out, "mode: {mode_str}");
        if let Some(ref warn) = self.config_load_warning {
            let _ = writeln!(out, "config warning: {warn}");
        }
        if let Some(ref path) = self.config_path {
            let _ = writeln!(out, "config path: {}", path.display());
        }

        match self.effective_settings(&InvocationOverrides::default()) {
            Ok(eff) => {
                let _ = writeln!(out, "profile: {}", eff.profile_name);
                let _ = writeln!(out, "endpoint: {}", eff.base_url);
                let _ = writeln!(out, "model: {}", eff.model);
                let cred_desc = match &eff.credential {
                    CredentialSource::None => String::from("none"),
                    CredentialSource::Env { name } => format!("env:{name}"),
                    CredentialSource::Keyring { service, account } => {
                        format!("keyring:{service}/{account}")
                    }
                    CredentialSource::Session => String::from("session-memory"),
                };
                let _ = writeln!(out, "credential: {cred_desc} (secret never displayed)");
                if let Some(caps) = &eff.capabilities {
                    let _ = writeln!(
                        out,
                        "capabilities (advisory): text={:?} streaming={:?} tools={:?}",
                        caps.text, caps.streaming, caps.tools
                    );
                    if caps.tools == CapabilityStatus::Unsupported {
                        let _ = writeln!(
                            out,
                            "note: model flagged pipe-only (tool calls unsupported during last probe)"
                        );
                    }
                } else {
                    let _ = writeln!(out, "capabilities: unverified");
                }
            }
            Err(e) => {
                let _ = writeln!(out, "profile: <unconfigured> ({e})");
            }
        }

        if let Some(u) = self.last_usage {
            let _ = writeln!(
                out,
                "last usage: prompt={:?} completion={:?} total={:?}",
                u.prompt_tokens, u.completion_tokens, u.total_tokens
            );
        }
        let _ = writeln!(out, "conversation messages: {}", self.conversation.len());
        out
    }

    /// Formats effective resolved instruction context for `/context` and `ai context`.
    #[must_use]
    pub fn format_context(&self, cwd: &Path) -> String {
        let opts = ResolveOptions {
            explicit_root: None,
            max_bytes: self.config.limits.max_instruction_bytes,
            user_instruction_file: None,
        };
        match resolve_instructions(&StdFs, cwd, &opts) {
            Ok(ctx) => {
                let mut out = String::new();
                let total_bytes: usize = ctx.sources.iter().map(|s| s.retained_bytes).sum();
                let _ = writeln!(out, "trusted root: {}", ctx.project_root.display());
                let _ = writeln!(out, "cwd: {}", cwd.display());
                let _ = writeln!(
                    out,
                    "retained instruction bytes: {total_bytes}{}",
                    if ctx.truncated { " (truncated)" } else { "" }
                );
                if ctx.sources.is_empty() {
                    let _ = writeln!(
                        out,
                        "instruction files: none found (searched AGENTS.override.md / AGENTS.md / BRUSH.md)"
                    );
                } else {
                    let _ = writeln!(out, "instruction files:");
                    for src in &ctx.sources {
                        let sha_short: String = src
                            .digest
                            .as_deref()
                            .unwrap_or("none")
                            .chars()
                            .take(12)
                            .collect();
                        let _ = writeln!(
                            out,
                            "  - {} ({:?}, {} bytes{}, sha256:{sha_short})",
                            src.path.display(),
                            src.kind,
                            src.retained_bytes,
                            if src.truncated { ", truncated" } else { "" },
                        );
                        if let Some(ref reason) = src.skipped_reason {
                            let _ = writeln!(out, "    warning: {reason}");
                        }
                    }
                }
                out
            }
            Err(e) => format!("failed to resolve context: {e}\n"),
        }
    }
}

/// Thread-safe cloneable handle to the session state, stored inside `Shell` builtin state.
#[derive(Clone, Default)]
pub struct SharedAiSession(pub Arc<Mutex<SessionState>>);

impl SharedAiSession {
    /// Creates a new [`SharedAiSession`] initialized from disk/env defaults.
    #[must_use]
    pub fn new(ai_disabled: bool, force_ai_mode: bool) -> Self {
        Self(Arc::new(Mutex::new(SessionState::load_default(
            ai_disabled,
            force_ai_mode,
        ))))
    }
}

/// Parses an AI-mode slash command (input starting with `/`).
///
/// # Errors
///
/// Returns [`SessionError::UnknownSlashCommand`] or [`SessionError::Usage`].
pub fn parse_slash_command(input: &str) -> Result<SlashCommand, SessionError> {
    let trimmed = input.trim();
    let mut parts = trimmed.split_whitespace();
    let Some(cmd) = parts.next() else {
        return Err(SessionError::UnknownSlashCommand(String::new()));
    };

    match cmd {
        "/shell" => Ok(SlashCommand::Shell),
        "/setup" => Ok(SlashCommand::Setup),
        "/status" => Ok(SlashCommand::Status),
        "/context" => Ok(SlashCommand::Context),
        "/reset" => Ok(SlashCommand::Reset),
        "/help" => Ok(SlashCommand::Help),
        "/models" => match parts.next() {
            None => Ok(SlashCommand::Models { refresh: false }),
            Some("refresh" | "--refresh") if parts.next().is_none() => {
                Ok(SlashCommand::Models { refresh: true })
            }
            Some(other) => Err(SessionError::Usage(format!(
                "unexpected argument '{other}' for /models (expected '/models' or '/models refresh')"
            ))),
        },
        "/model" => {
            let Some(model) = parts.next() else {
                return Err(SessionError::Usage(String::from(
                    "usage: /model <model-id>",
                )));
            };
            if parts.next().is_some() {
                return Err(SessionError::Usage(String::from(
                    "usage: /model <model-id>",
                )));
            }
            Ok(SlashCommand::ModelSet {
                model: model.to_owned(),
            })
        }
        "/profile" => {
            let Some(profile) = parts.next() else {
                return Err(SessionError::Usage(String::from(
                    "usage: /profile <profile-name>",
                )));
            };
            if parts.next().is_some() {
                return Err(SessionError::Usage(String::from(
                    "usage: /profile <profile-name>",
                )));
            }
            Ok(SlashCommand::ProfileUse {
                profile: profile.to_owned(),
            })
        }
        other => Err(SessionError::UnknownSlashCommand(other.to_owned())),
    }
}

/// Returns concise help text for interactive AI mode and the `ai` builtin.
#[must_use]
pub const fn format_ai_help() -> &'static str {
    "brush-ai commands and bindings:\n\
     Keybindings:\n\
       Ctrl+G          Toggle between SHELL and AI mode (preserves draft buffer & shell state)\n\
       Ctrl+T          In AI mode: open model selector (in SHELL mode: default editor binding)\n\
       Ctrl+C          Cancel active LLM/agent operation\n\
     In AI mode:\n\
       <goal>          Send natural-language goal to interactive agent\n\
       !<command>      Execute command in normal Brush shell\n\
       /setup          Create or edit provider profile\n\
       /models         List cached models or select interactively (/models refresh to fetch)\n\
       /model <id>     Set active model for this session\n\
       /profile <name> Switch active profile for this session\n\
       /status         Show active profile, model, capabilities, and usage (no secrets)\n\
       /context        Show resolved project instruction files and byte counts\n\
       /reset          Clear agent conversation history (preserves shell state)\n\
       /shell          Return to SHELL mode\n\
     In SHELL mode (`ai` builtin):\n\
       cmd | ai 'instruction'           Pipe text through active model\n\
       ai [--model ID] [--stream] -- 'prompt'\n\
       ai setup | models | model set ID | profile use NAME | status | context | mode on|off | reset | help\n"
}

/// Sanitizes an arbitrary profile/model string into a safe, control-char-free,
/// width-bounded bracketed prompt badge (`[AI:...]`).
#[must_use]
pub fn sanitize_prompt_segment(raw: &str, max_chars: usize) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| if c == '[' || c == ']' { '_' } else { c })
        .collect();

    let cap = max_chars.max(8);
    let char_count = cleaned.chars().count();
    let bounded = if char_count > cap {
        let mut s: String = cleaned.chars().take(cap - 3).collect();
        s.push_str("...");
        s
    } else {
        cleaned
    };

    format!("[{bounded}]")
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn shell_and_ai_routing_preserve_explicit_contract() {
        let mut state = SessionState::default();
        assert_eq!(
            state.route_input("ls -la").unwrap(),
            InputRoute::ShellCommand(String::from("ls -la"))
        );

        let _ = state.toggle_mode((String::from("git diff"), 8));
        assert_eq!(state.mode, SessionMode::Ai);
        assert_eq!(
            state.route_input("ls -la").unwrap(),
            InputRoute::AgentGoal(String::from("ls -la"))
        );
        assert_eq!(
            state.route_input("!ls -la").unwrap(),
            InputRoute::ShellEscape(String::from("ls -la"))
        );
        assert_eq!(
            state.route_input("/models refresh").unwrap(),
            InputRoute::Slash(SlashCommand::Models { refresh: true })
        );
        assert!(matches!(
            state.route_input("/unknowncmd"),
            Err(SessionError::UnknownSlashCommand(_))
        ));

        let (_, restored) = state.toggle_mode((String::from("explain tests"), 13));
        assert_eq!(state.mode, SessionMode::Shell);
        assert_eq!(restored, (String::from("git diff"), 8));
        assert_eq!(state.ai_draft, (String::from("explain tests"), 13));
    }

    #[test]
    fn prompt_segment_strips_control_sequences_and_bounds_width() {
        let dirty = "AI:work/\x1b[31mvery-long-model-name-that-keeps-going-forever";
        let rendered = sanitize_prompt_segment(dirty, 30);
        assert!(!rendered.contains('\x1b'));
        assert!(rendered.starts_with('['));
        assert!(rendered.ends_with(']'));
        assert!(rendered.chars().count() <= 32);
    }

    #[test]
    fn subshell_guard_rejects_mutation() {
        assert!(SessionState::ensure_not_subshell(false).is_ok());
        assert!(matches!(
            SessionState::ensure_not_subshell(true),
            Err(SessionError::SubshellMutationForbidden)
        ));
    }
}
