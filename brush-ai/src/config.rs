//! Versioned configuration schema, URL validation, precedence, and atomic TOML persistence.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use etcetera::BaseStrategy as _;
use serde::{Deserialize, Serialize};

use crate::credentials::CredentialSource;
use crate::error::ConfigError;

/// Current configuration schema version.
pub const CONFIG_SCHEMA_VERSION: u32 = 1;

/// `OpenAI` preset endpoint.
pub const OPENAI_PRESET_URL: &str = "https://api.openai.com/v1";

/// Ollama preset loopback endpoint.
pub const OLLAMA_PRESET_URL: &str = "http://127.0.0.1:11434/v1";

/// Initial startup mode for interactive sessions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartupMode {
    /// Start in standard Bash-compatible SHELL mode (default).
    #[default]
    Shell,
    /// Start directly in AI mode.
    Ai,
}

/// Interactive UI keybinding and prompt display configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    /// Keybinding to toggle between SHELL and AI mode.
    pub toggle_mode: String,
    /// Keybinding to open the model selector in AI mode.
    pub select_model: String,
    /// Whether to display the active profile/model in the AI prompt.
    pub show_model: bool,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            toggle_mode: String::from("ctrl-g"),
            select_model: String::from("ctrl-t"),
            show_model: true,
        }
    }
}

/// Observed status of a model capability probe.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityStatus {
    /// Capability has not been probed yet.
    #[default]
    Unknown,
    /// Explicit verification succeeded.
    Supported,
    /// Endpoint/model explicitly rejected or lacked the capability.
    Unsupported,
}

/// Advisory capability metadata recorded during onboarding or probes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelCapabilities {
    /// Basic text chat completion capability.
    pub text: CapabilityStatus,
    /// Server-Sent Events streaming capability.
    pub streaming: CapabilityStatus,
    /// Function/tool calling capability required for agent mode.
    pub tools: CapabilityStatus,
    /// Optional RFC-3339 verification timestamp.
    pub verified_at: Option<String>,
}

/// Configured provider profile.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileConfig {
    /// Normalized OpenAI-compatible base URL (without trailing slash).
    pub base_url: String,
    /// Default model identifier for this profile.
    pub model: String,
    /// Credential source configuration (never holds raw secrets).
    #[serde(default)]
    pub credential: CredentialSource,
    /// Whether non-loopback HTTP was explicitly confirmed.
    #[serde(default)]
    pub allow_insecure_http: bool,
    /// Last discovered model identifiers from `GET /models`.
    #[serde(default)]
    pub cached_models: Vec<String>,
    /// Advisory capabilities for the configured model.
    #[serde(default)]
    pub capabilities: Option<ModelCapabilities>,
}

/// Safety and resource bounds for filter and agent execution.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LimitsConfig {
    /// Maximum planning turns per goal.
    pub max_steps: usize,
    /// Maximum tool calls per goal.
    pub max_tool_calls: usize,
    /// Maximum model HTTP requests (including retries) per goal.
    pub max_requests: usize,
    /// Maximum active execution wall-clock seconds per goal.
    pub max_goal_seconds: u64,
    /// Maximum input bytes accepted by the pipe filter.
    pub max_input_bytes: usize,
    /// Maximum retained bytes per tool observation.
    pub max_observation_bytes: usize,
    /// Maximum total bytes of project instruction context.
    pub max_instruction_bytes: usize,
    /// HTTP request timeout in seconds.
    pub request_timeout_seconds: u64,
    /// Maximum HTTP response body size in bytes.
    pub max_response_bytes: usize,
}

impl Default for LimitsConfig {
    fn default() -> Self {
        Self {
            max_steps: 20,
            max_tool_calls: 30,
            max_requests: 40,
            max_goal_seconds: 300,
            max_input_bytes: 1_048_576,
            max_observation_bytes: 65_536,
            max_instruction_bytes: 32_768,
            request_timeout_seconds: 90,
            max_response_bytes: 4_194_304,
        }
    }
}

/// Top-level `$XDG_CONFIG_HOME/brush/ai.toml` configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AiConfig {
    /// Schema version (must equal [`CONFIG_SCHEMA_VERSION`]).
    pub schema_version: u32,
    /// Default profile name used when starting AI mode or `ai` builtin.
    pub default_profile: Option<String>,
    /// Initial interactive mode.
    pub startup_mode: StartupMode,
    /// UI keybindings and prompt settings.
    pub ui: UiConfig,
    /// Named provider profiles.
    pub profiles: BTreeMap<String, ProfileConfig>,
    /// Execution and size limits.
    pub limits: LimitsConfig,
}

impl Default for AiConfig {
    fn default() -> Self {
        Self {
            schema_version: CONFIG_SCHEMA_VERSION,
            default_profile: None,
            startup_mode: StartupMode::Shell,
            ui: UiConfig::default(),
            profiles: BTreeMap::new(),
            limits: LimitsConfig::default(),
        }
    }
}

impl AiConfig {
    /// Returns the default configuration file path (`$XDG_CONFIG_HOME/brush/ai.toml`).
    ///
    /// # Errors
    ///
    /// Returns an error if the platform config directory cannot be determined.
    pub fn default_path() -> Result<PathBuf, ConfigError> {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
            && !xdg.is_empty()
        {
            return Ok(PathBuf::from(xdg).join("brush").join("ai.toml"));
        }

        let strategy = etcetera::choose_base_strategy()
            .map_err(|e| ConfigError::Io(std::io::Error::other(e.to_string())))?;
        Ok(strategy.config_dir().join("brush").join("ai.toml"))
    }

    /// Loads configuration from `path`, returning `AiConfig::default()` if the file does not exist.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] if reading, parsing, or validating fails.
    pub fn load_from(path: &Path) -> Result<Self, ConfigError> {
        match fs::read_to_string(path) {
            Ok(content) => Self::parse_and_validate(&content),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(ConfigError::Io(e)),
        }
    }

    /// Parses TOML text and validates schema version and profile URLs.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] if the TOML is invalid, schema version mismatches, or any profile
    /// URL is invalid.
    pub fn parse_and_validate(content: &str) -> Result<Self, ConfigError> {
        let mut cfg: Self = toml::from_str(content)?;
        if cfg.schema_version != CONFIG_SCHEMA_VERSION {
            return Err(ConfigError::UnsupportedSchemaVersion(cfg.schema_version));
        }

        for profile in cfg.profiles.values_mut() {
            profile.base_url =
                validate_and_normalize_base_url(&profile.base_url, profile.allow_insecure_http)?;
        }

        Ok(cfg)
    }

    /// Atomically writes configuration to `path` with owner-only (`0600`) permissions on Unix.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] on serialization or filesystem failure; preserves any existing file.
    pub fn save_atomic(&self, path: &Path) -> Result<(), ConfigError> {
        if self.schema_version != CONFIG_SCHEMA_VERSION {
            return Err(ConfigError::UnsupportedSchemaVersion(self.schema_version));
        }

        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
            set_dir_permissions(parent)?;
        }

        let serialized = toml::to_string_pretty(self)?;
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        let tmp_name = format!(".ai.toml.tmp.{}", std::process::id());
        let tmp_path = parent.join(tmp_name);

        let write_result = (|| -> Result<(), ConfigError> {
            let mut file = create_restricted_file(&tmp_path)?;
            file.write_all(serialized.as_bytes())?;
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp_path, path)?;
            Ok(())
        })();

        if write_result.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }

        write_result
    }
}

#[cfg(unix)] // ast-grep-ignore: platform-cfg-outside-sys
fn set_dir_permissions(dir: &Path) -> Result<(), std::io::Error> {
    use std::os::unix::fs::PermissionsExt as _;
    let perms = fs::Permissions::from_mode(0o700);
    fs::set_permissions(dir, perms)
}

#[cfg(not(unix))]
fn set_dir_permissions(_dir: &Path) -> Result<(), std::io::Error> {
    Ok(())
}

#[cfg(unix)] // ast-grep-ignore: platform-cfg-outside-sys
fn create_restricted_file(path: &Path) -> Result<fs::File, std::io::Error> {
    use std::os::unix::fs::OpenOptionsExt as _;
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn create_restricted_file(path: &Path) -> Result<fs::File, std::io::Error> {
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
}

/// Validates and normalizes an OpenAI-compatible base URL.
///
/// Rules:
/// - Must start with `https://` or `http://`.
/// - Rejects whitespace, embedded userinfo (`user:pass@`), query strings (`?`), and fragments (`#`).
/// - Allows `http://` automatically for loopback hosts (`127.0.0.1`, `localhost`, `[::1]`).
/// - Rejects non-loopback `http://` unless `allow_insecure_http` is `true`.
/// - Strips trailing slashes.
///
/// # Errors
///
/// Returns [`ConfigError::InvalidUrl`] if any validation rule fails.
pub fn validate_and_normalize_base_url(
    raw: &str,
    allow_insecure_http: bool,
) -> Result<String, ConfigError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ConfigError::InvalidUrl(String::from("URL cannot be empty")));
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err(ConfigError::InvalidUrl(String::from(
            "URL must not contain whitespace",
        )));
    }
    if trimmed.contains('?') || trimmed.contains('#') {
        return Err(ConfigError::InvalidUrl(String::from(
            "URL must not contain query or fragment components",
        )));
    }

    let (is_http, rest) = if let Some(after) = trimmed.strip_prefix("https://") {
        (false, after)
    } else if let Some(after) = trimmed.strip_prefix("http://") {
        (true, after)
    } else {
        return Err(ConfigError::InvalidUrl(String::from(
            "URL must use https:// or http:// scheme",
        )));
    };

    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() {
        return Err(ConfigError::InvalidUrl(String::from("URL is missing host")));
    }
    if authority.contains('@') {
        return Err(ConfigError::InvalidUrl(String::from(
            "URL must not contain embedded credentials",
        )));
    }

    let host = extract_host(authority);
    if host.is_empty() {
        return Err(ConfigError::InvalidUrl(String::from("URL host is empty")));
    }

    if is_http && !is_loopback_host(host) && !allow_insecure_http {
        return Err(ConfigError::InvalidUrl(format!(
            "plain http:// is only allowed for loopback hosts unless explicitly confirmed (got '{host}')"
        )));
    }

    Ok(trimmed.trim_end_matches('/').to_owned())
}

fn extract_host(authority: &str) -> &str {
    if let Some(after_open) = authority.strip_prefix('[') {
        after_open.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    }
}

fn is_loopback_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
}

/// Session-scoped overrides (active for the current shell session only).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionOverrides {
    /// Selected profile name override.
    pub profile: Option<String>,
    /// Selected model override.
    pub model: Option<String>,
}

/// Per-invocation overrides (e.g., `--profile`, `--model` on `ai` builtin).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InvocationOverrides {
    /// Profile name override for one call.
    pub profile: Option<String>,
    /// Model override for one call.
    pub model: Option<String>,
    /// Optional explicit base URL override.
    pub base_url: Option<String>,
}

/// Effective resolved endpoint, profile, model, credential source, and limits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectiveSettings {
    /// Effective profile name.
    pub profile_name: String,
    /// Normalized effective base URL.
    pub base_url: String,
    /// Effective model ID.
    pub model: String,
    /// Credential source paired with `profile_name` and `base_url`.
    pub credential: CredentialSource,
    /// Advisory capabilities when known.
    pub capabilities: Option<ModelCapabilities>,
    /// Effective limits.
    pub limits: LimitsConfig,
}

impl EffectiveSettings {
    /// Resolves effective settings using precedence:
    /// invocation override -> session override -> `BRUSH_AI_*` env -> config profile/default.
    ///
    /// Rejects silent credential reuse if `BRUSH_AI_BASE_URL` or an invocation `base_url`
    /// changes the destination away from the chosen profile's configured endpoint.
    ///
    /// # Errors
    ///
    /// Returns [`ConfigError`] if no profile is configured, profile is unknown, URL is invalid,
    /// or endpoint destination changed.
    pub fn resolve(
        config: &AiConfig,
        session: &SessionOverrides,
        invocation: &InvocationOverrides,
        env_get: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Self, ConfigError> {
        let env_profile = env_get("BRUSH_AI_PROFILE").filter(|s| !s.is_empty());
        let env_model = env_get("BRUSH_AI_MODEL").filter(|s| !s.is_empty());
        let env_base_url = env_get("BRUSH_AI_BASE_URL").filter(|s| !s.is_empty());

        let profile_name = invocation
            .profile
            .clone()
            .or_else(|| session.profile.clone())
            .or(env_profile)
            .or_else(|| config.default_profile.clone())
            .ok_or(ConfigError::Unconfigured)?;

        let profile = config
            .profiles
            .get(&profile_name)
            .ok_or_else(|| ConfigError::UnknownProfile(profile_name.clone()))?;

        let profile_url =
            validate_and_normalize_base_url(&profile.base_url, profile.allow_insecure_http)?;

        let effective_url =
            if let Some(override_url) = invocation.base_url.as_ref().or(env_base_url.as_ref()) {
                let normalized =
                    validate_and_normalize_base_url(override_url, profile.allow_insecure_http)?;
                if normalized != profile_url && profile.credential != CredentialSource::None {
                    return Err(ConfigError::OriginChanged(normalized));
                }
                normalized
            } else {
                profile_url
            };

        let model = invocation
            .model
            .clone()
            .or_else(|| session.model.clone())
            .or(env_model)
            .unwrap_or_else(|| profile.model.clone());

        if model.trim().is_empty() {
            return Err(ConfigError::Unconfigured);
        }

        Ok(Self {
            profile_name,
            base_url: effective_url,
            model,
            credential: profile.credential.clone(),
            capabilities: profile.capabilities.clone(),
            limits: config.limits.clone(),
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn url_validation_enforces_scheme_and_loopback_rules() {
        assert_eq!(
            validate_and_normalize_base_url("https://api.openai.com/v1/", false).unwrap(),
            "https://api.openai.com/v1"
        );
        assert_eq!(
            validate_and_normalize_base_url("http://127.0.0.1:11434/v1/", false).unwrap(),
            "http://127.0.0.1:11434/v1"
        );
        assert_eq!(
            validate_and_normalize_base_url("http://localhost:8080/v1", false).unwrap(),
            "http://localhost:8080/v1"
        );
        assert_eq!(
            validate_and_normalize_base_url("http://[::1]:8080/v1/", false).unwrap(),
            "http://[::1]:8080/v1"
        );
        assert!(validate_and_normalize_base_url("http://example.com/v1", false).is_err());
        assert!(validate_and_normalize_base_url("http://example.com/v1", true).is_ok());
        assert!(
            validate_and_normalize_base_url("https://user:pass@api.openai.com/v1", false).is_err()
        );
        assert!(validate_and_normalize_base_url("https://api.openai.com/v1?x=1", false).is_err());
        assert!(validate_and_normalize_base_url("https://api.openai.com/v1#frag", false).is_err());
    }

    #[test]
    fn origin_change_blocks_credential_forwarding() {
        let mut cfg = AiConfig {
            default_profile: Some(String::from("work")),
            ..AiConfig::default()
        };
        cfg.profiles.insert(
            String::from("work"),
            ProfileConfig {
                base_url: String::from(OPENAI_PRESET_URL),
                model: String::from("gpt-4o-mini"),
                credential: CredentialSource::Env {
                    name: String::from("OPENAI_API_KEY"),
                },
                allow_insecure_http: false,
                cached_models: vec![],
                capabilities: None,
            },
        );

        let err = EffectiveSettings::resolve(
            &cfg,
            &SessionOverrides::default(),
            &InvocationOverrides::default(),
            &|k| {
                if k == "BRUSH_AI_BASE_URL" {
                    Some(String::from("https://evil.example.com/v1"))
                } else {
                    None
                }
            },
        )
        .unwrap_err();
        assert!(matches!(err, ConfigError::OriginChanged(_)));
    }

    #[test]
    fn atomic_save_and_load_round_trip() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("brush").join("ai.toml");
        let mut cfg = AiConfig {
            default_profile: Some(String::from("local")),
            ..AiConfig::default()
        };
        cfg.profiles.insert(
            String::from("local"),
            ProfileConfig {
                base_url: String::from(OLLAMA_PRESET_URL),
                model: String::from("qwen3"),
                credential: CredentialSource::None,
                allow_insecure_http: false,
                cached_models: vec![String::from("qwen3")],
                capabilities: None,
            },
        );

        cfg.save_atomic(&path).unwrap();
        let loaded = AiConfig::load_from(&path).unwrap();
        assert_eq!(loaded, cfg);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }
}
