//! Interactive onboarding wizard and model selector/prober.

use std::io::{BufRead as _, Write as _};

use brush_agent::tool_definitions;
use brush_ai::{
    AiConfig, CapabilityStatus, CompletionRequest, CredentialSource, CredentialStore as _,
    InvocationOverrides, LlmClient as _, Message, ModelCapabilities, OLLAMA_PRESET_URL,
    OPENAI_PRESET_URL, ProfileConfig, Role, SecretString, validate_and_normalize_base_url,
};
use tokio_util::sync::CancellationToken;

use crate::session::{SessionError, SessionState};

/// Runs the interactive onboarding wizard against `stdin` and `stderr`, saving or
/// applying a profile in-session cleanly without writing raw secrets to TOML.
///
/// Cancellation or empty EOF returns cleanly without corrupting previous config.
///
/// # Errors
///
/// Returns [`SessionError`] on unrecoverable terminal I/O errors.
pub async fn run_onboarding_wizard(state: &mut SessionState) -> Result<bool, SessionError> {
    let mut err = std::io::stderr();
    writeln!(err, "\n--- brush-ai onboarding ---")?;
    writeln!(
        err,
        "Configure an OpenAI-compatible provider. Ctrl+D / empty cancel keeps existing config."
    )?;

    let Some((profile_name, default_kind, base_url, allow_insecure_http)) =
        prompt_preset_and_url()?
    else {
        return Ok(false);
    };

    let Some((credential, session_secret)) = prompt_credential(default_kind == "local")? else {
        return Ok(false);
    };

    let resolved_secret = session_secret.clone().or_else(|| match &credential {
        CredentialSource::Env { name } => std::env::var(name)
            .ok()
            .filter(|v| !v.is_empty())
            .map(SecretString::new),
        _ => None,
    });

    let timeout = std::time::Duration::from_secs(state.config.limits.request_timeout_seconds);
    let client = brush_ai::OpenAiClient::new(
        &base_url,
        resolved_secret,
        timeout,
        state.config.limits.max_response_bytes,
    )?;

    let cancel = CancellationToken::new();
    let Some((model_id, discovered)) = discover_or_enter_model(&client, &base_url, &cancel).await?
    else {
        return Ok(false);
    };

    let Some(capabilities) = maybe_probe_capabilities(&client, &model_id, &cancel).await? else {
        return Ok(false);
    };

    let profile_cfg = ProfileConfig {
        base_url: base_url.clone(),
        model: model_id.clone(),
        credential,
        allow_insecure_http,
        cached_models: discovered,
        capabilities,
    };

    persist_onboarding_profile(
        state,
        &profile_name,
        &base_url,
        &model_id,
        profile_cfg,
        session_secret,
    )
}

fn prompt_preset_and_url() -> Result<Option<(String, &'static str, String, bool)>, SessionError> {
    let mut err = std::io::stderr();
    writeln!(err, "Choose preset:")?;
    writeln!(err, "  1) OpenAI ({OPENAI_PRESET_URL})")?;
    writeln!(err, "  2) Ollama local ({OLLAMA_PRESET_URL})")?;
    writeln!(err, "  3) Custom OpenAI-compatible URL")?;

    let Some(choice) = prompt_line("Preset [1/2/3]: ")? else {
        writeln!(err, "Onboarding cancelled.")?;
        return Ok(None);
    };

    let (default_profile_name, default_url, is_custom) = match choice.trim() {
        "1" => ("work", Some(OPENAI_PRESET_URL), false),
        "2" => ("local", Some(OLLAMA_PRESET_URL), false),
        "3" => ("custom", None, true),
        "" => {
            writeln!(err, "Onboarding cancelled.")?;
            return Ok(None);
        }
        other => {
            writeln!(err, "Invalid preset choice '{other}'.")?;
            return Ok(None);
        }
    };

    let Some(profile_input) = prompt_line(&format!("Profile name [{default_profile_name}]: "))?
    else {
        writeln!(err, "Onboarding cancelled.")?;
        return Ok(None);
    };
    let profile_name = if profile_input.trim().is_empty() {
        default_profile_name.to_owned()
    } else {
        profile_input.trim().to_owned()
    };

    let raw_url = if let Some(u) = default_url {
        let Some(override_url) = prompt_line(&format!("Base URL [{u}]: "))? else {
            writeln!(err, "Onboarding cancelled.")?;
            return Ok(None);
        };
        if override_url.trim().is_empty() {
            u.to_owned()
        } else {
            override_url.trim().to_owned()
        }
    } else {
        let Some(u) = prompt_line("Base URL (https://... or http://127.0.0.1:...): ")? else {
            writeln!(err, "Onboarding cancelled.")?;
            return Ok(None);
        };
        u.trim().to_owned()
    };

    let (base_url, allow_insecure_http) = match validate_and_normalize_base_url(&raw_url, false) {
        Ok(u) => (u, false),
        Err(e) if raw_url.trim().starts_with("http://") => {
            writeln!(err, "Warning: {e}")?;
            let Some(confirm) =
                prompt_line("Confirm sending traffic over plain non-loopback HTTP? [yes/N]: ")?
            else {
                return Ok(None);
            };
            if confirm.trim().eq_ignore_ascii_case("yes") {
                match validate_and_normalize_base_url(&raw_url, true) {
                    Ok(u) => (u, true),
                    Err(e2) => {
                        writeln!(err, "Invalid URL: {e2}")?;
                        return Ok(None);
                    }
                }
            } else {
                writeln!(err, "Rejected non-loopback plain HTTP endpoint.")?;
                return Ok(None);
            }
        }
        Err(e) => {
            writeln!(err, "Invalid URL: {e}")?;
            return Ok(None);
        }
    };

    if is_custom {
        let Some(trust) = prompt_line(&format!(
            "Trust endpoint '{base_url}' for credential/prompt requests? [y/N]: "
        ))?
        else {
            return Ok(None);
        };
        if !matches!(trust.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            writeln!(err, "Onboarding cancelled.")?;
            return Ok(None);
        }
    }

    Ok(Some((
        profile_name,
        default_profile_name,
        base_url,
        allow_insecure_http,
    )))
}

fn prompt_credential(
    prefer_none: bool,
) -> Result<Option<(CredentialSource, Option<SecretString>)>, SessionError> {
    let mut err = std::io::stderr();
    writeln!(err, "Credential source:")?;
    writeln!(err, "  1) Environment variable reference (recommended)")?;
    writeln!(
        err,
        "  2) Session-only masked input (in-memory only, never written to TOML)"
    )?;
    writeln!(
        err,
        "  3) None (unauthenticated local service such as Ollama)"
    )?;
    let default_cred_choice = if prefer_none { "3" } else { "1" };
    let Some(cred_choice) = prompt_line(&format!(
        "Credential [1/2/3, default {default_cred_choice}]: "
    ))?
    else {
        return Ok(None);
    };
    let cred_choice = if cred_choice.trim().is_empty() {
        default_cred_choice
    } else {
        cred_choice.trim()
    };

    match cred_choice {
        "1" => {
            let Some(env_name) = prompt_line("Environment variable name [OPENAI_API_KEY]: ")?
            else {
                return Ok(None);
            };
            let var = if env_name.trim().is_empty() {
                String::from("OPENAI_API_KEY")
            } else {
                env_name.trim().to_owned()
            };
            if std::env::var(&var).ok().is_none_or(|v| v.is_empty()) {
                writeln!(
                    err,
                    "Note: env var '{var}' is currently unset/empty; set it before making remote requests."
                )?;
            }
            Ok(Some((CredentialSource::Env { name: var }, None)))
        }
        "2" => {
            let Some(raw_secret) = prompt_secret("API key (hidden): ")? else {
                return Ok(None);
            };
            if raw_secret.is_empty() {
                writeln!(err, "Empty key cancelled.")?;
                return Ok(None);
            }
            Ok(Some((
                CredentialSource::Session,
                Some(SecretString::new(raw_secret)),
            )))
        }
        "3" => Ok(Some((CredentialSource::None, None))),
        other => {
            writeln!(err, "Invalid credential option '{other}'.")?;
            Ok(None)
        }
    }
}

async fn discover_or_enter_model(
    client: &brush_ai::OpenAiClient,
    base_url: &str,
    cancel: &CancellationToken,
) -> Result<Option<(String, Vec<String>)>, SessionError> {
    let mut err = std::io::stderr();
    writeln!(err, "Discovering models from {base_url}/models ...")?;
    let discovered: Vec<String> = match client.list_models(cancel).await {
        Ok(models) if models.is_empty() => {
            writeln!(err, "Provider returned an empty model list.")?;
            Vec::new()
        }
        Ok(models) => models.into_iter().map(|m| m.id).collect(),
        Err(e) => {
            writeln!(err, "Model discovery did not succeed ({e}).")?;
            writeln!(
                err,
                "You can still enter a model ID manually or save an offline profile."
            )?;
            Vec::new()
        }
    };

    let model_id = if discovered.is_empty() {
        let Some(manual) = prompt_line("Enter model ID manually: ")? else {
            return Ok(None);
        };
        let m = manual.trim().to_owned();
        if m.is_empty() {
            writeln!(err, "No model entered; cancelled.")?;
            return Ok(None);
        }
        m
    } else {
        let Some(selected) = select_from_list(&discovered)? else {
            return Ok(None);
        };
        selected
    };

    Ok(Some((model_id, discovered)))
}

async fn maybe_probe_capabilities(
    client: &brush_ai::OpenAiClient,
    model_id: &str,
    cancel: &CancellationToken,
) -> Result<Option<Option<ModelCapabilities>>, SessionError> {
    let mut err = std::io::stderr();
    let Some(probe_ans) = prompt_line(
        "Send a minimal verification request to test completion + tool support (may incur usage)? [y/N]: ",
    )?
    else {
        return Ok(None);
    };

    if matches!(probe_ans.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        let caps = probe_capabilities(client, model_id, cancel).await;
        writeln!(
            err,
            "Probe result: text={:?}, tools={:?}",
            caps.text, caps.tools
        )?;
        if caps.tools == CapabilityStatus::Unsupported {
            writeln!(
                err,
                "Warning: tool calling appears unsupported; this model may only work cleanly in pipe (`ai`) mode."
            )?;
        }
        Ok(Some(Some(caps)))
    } else {
        Ok(Some(None))
    }
}

fn persist_onboarding_profile(
    state: &mut SessionState,
    profile_name: &str,
    base_url: &str,
    model_id: &str,
    profile_cfg: ProfileConfig,
    session_secret: Option<SecretString>,
) -> Result<bool, SessionError> {
    let mut err = std::io::stderr();
    writeln!(err, "\nSummary:")?;
    writeln!(err, "  Profile:  {profile_name}")?;
    writeln!(err, "  Endpoint: {base_url}")?;
    writeln!(err, "  Model:    {model_id}")?;
    writeln!(err, "  Auth:     {:?}", profile_cfg.credential)?;
    let Some(save_ans) =
        prompt_line("Save to config file? [Y=save / s=session-only / n=cancel]: ")?
    else {
        return Ok(false);
    };

    match save_ans.trim().to_ascii_lowercase().as_str() {
        "" | "y" | "yes" => {
            let mut next_cfg = state.config.clone();
            next_cfg.default_profile = Some(profile_name.to_owned());
            next_cfg
                .profiles
                .insert(profile_name.to_owned(), profile_cfg);
            let path = match &state.config_path {
                Some(p) => p.clone(),
                None => AiConfig::default_path()?,
            };
            next_cfg.save_atomic(&path)?;
            state.config = next_cfg;
            state.config_path = Some(path.clone());
            writeln!(err, "Saved profile '{profile_name}' to {}.", path.display())?;
        }
        "s" | "session" => {
            state.config.default_profile = Some(profile_name.to_owned());
            state
                .config
                .profiles
                .insert(profile_name.to_owned(), profile_cfg);
            writeln!(
                err,
                "Applied profile '{profile_name}' for this session only."
            )?;
        }
        _ => {
            writeln!(
                err,
                "Onboarding cancelled; existing configuration preserved."
            )?;
            return Ok(false);
        }
    }

    if let Some(secret) = session_secret {
        state
            .credentials
            .store(profile_name, base_url, &CredentialSource::Session, secret)?;
    }

    state.overrides.profile = Some(profile_name.to_owned());
    state.overrides.model = Some(model_id.to_owned());
    state.conversation.clear();
    Ok(true)
}

/// Interactive or non-interactive model listing and selection (`/models`, `Ctrl+T`, `ai models`).
///
/// # Errors
///
/// Returns [`SessionError`] on unconfigured profile or provider/terminal error.
pub async fn run_model_picker(
    state: &mut SessionState,
    refresh: bool,
    interactive_select: bool,
) -> Result<(), SessionError> {
    let mut err = std::io::stderr();
    let (effective, client) = state.build_client(&InvocationOverrides::default())?;

    let mut models = state
        .config
        .profiles
        .get(&effective.profile_name)
        .map(|p| p.cached_models.clone())
        .unwrap_or_default();

    if refresh || models.is_empty() {
        let cancel = CancellationToken::new();
        let fetched = client.list_models(&cancel).await?;
        models = fetched.into_iter().map(|m| m.id).collect();
        if let Some(profile) = state.config.profiles.get_mut(&effective.profile_name) {
            profile.cached_models.clone_from(&models);
            if let Some(ref path) = state.config_path {
                let _ = state.config.save_atomic(path);
            }
        }
    }

    if !interactive_select {
        let mut out = std::io::stdout();
        for m in &models {
            let marker = if *m == effective.model { "*" } else { " " };
            writeln!(out, "{marker} {m}")?;
        }
        return Ok(());
    }

    if models.is_empty() {
        writeln!(
            err,
            "No models returned by endpoint for profile '{}'.",
            effective.profile_name
        )?;
        let Some(manual) = prompt_line("Enter model ID manually (empty to keep current): ")? else {
            return Ok(());
        };
        let trimmed = manual.trim();
        if !trimmed.is_empty() {
            state.set_session_model(trimmed)?;
            writeln!(err, "Selected model '{trimmed}' for this session.")?;
        }
        return Ok(());
    }

    if let Some(chosen) = select_from_list(&models)? {
        state.set_session_model(&chosen)?;
        writeln!(err, "Selected model '{chosen}' for next request.")?;
    }
    Ok(())
}

async fn probe_capabilities(
    client: &brush_ai::OpenAiClient,
    model: &str,
    cancel: &CancellationToken,
) -> ModelCapabilities {
    let mut caps = ModelCapabilities::default();
    let text_req = CompletionRequest {
        model: model.to_owned(),
        messages: vec![Message::text(Role::User, "Reply with OK.")],
        tools: Vec::new(),
        temperature: None,
        max_tokens: Some(8),
    };
    caps.text = match client.complete(text_req, cancel).await {
        Ok(_) => CapabilityStatus::Supported,
        Err(_) => CapabilityStatus::Unsupported,
    };

    if caps.text == CapabilityStatus::Supported {
        let tool_req = CompletionRequest {
            model: model.to_owned(),
            messages: vec![Message::text(
                Role::User,
                "Reply OK; no tool call is required.",
            )],
            tools: tool_definitions().into_iter().take(1).collect(),
            temperature: None,
            max_tokens: Some(16),
        };
        caps.tools = match client.complete(tool_req, cancel).await {
            Ok(_) => CapabilityStatus::Supported,
            Err(_) => CapabilityStatus::Unsupported,
        };
    }

    caps
}

fn select_from_list(models: &[String]) -> Result<Option<String>, SessionError> {
    let mut err = std::io::stderr();
    writeln!(err, "Available models ({}):", models.len())?;
    for (idx, m) in models.iter().enumerate().take(40) {
        writeln!(err, "  {:>2}) {m}", idx + 1)?;
    }
    if models.len() > 40 {
        writeln!(
            err,
            "  ... ({} more; type substring filter or exact model ID)",
            models.len() - 40
        )?;
    }

    loop {
        let Some(input) =
            prompt_line("Select number, filter text, or exact model ID [empty=cancel]: ")?
        else {
            return Ok(None);
        };
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Ok(None);
        }
        if let Ok(num) = trimmed.parse::<usize>()
            && num >= 1
            && num <= models.len()
        {
            return Ok(Some(models[num - 1].clone()));
        }
        if models.iter().any(|m| m == trimmed) {
            return Ok(Some(trimmed.to_owned()));
        }
        let matches: Vec<&String> = models
            .iter()
            .filter(|m| {
                m.to_ascii_lowercase()
                    .contains(&trimmed.to_ascii_lowercase())
            })
            .collect();
        match matches.len() {
            0 => {
                let Some(confirm) =
                    prompt_line(&format!("Use manual model ID '{trimmed}'? [y/N]: "))?
                else {
                    return Ok(None);
                };
                if matches!(confirm.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
                    return Ok(Some(trimmed.to_owned()));
                }
            }
            1 => return Ok(Some(matches[0].clone())),
            _ => {
                writeln!(err, "Matching models:")?;
                for (i, m) in matches.iter().enumerate().take(25) {
                    writeln!(err, "  {:>2}) {m}", i + 1)?;
                }
            }
        }
    }
}

fn prompt_line(prompt: &str) -> Result<Option<String>, std::io::Error> {
    let mut err = std::io::stderr();
    write!(err, "{prompt}")?;
    err.flush()?;

    let stdin = std::io::stdin();
    let mut line = String::new();
    let n = stdin.lock().read_line(&mut line)?;
    if n == 0 {
        return Ok(None);
    }
    Ok(Some(line.trim_end_matches(['\r', '\n']).to_owned()))
}

#[cfg(unix)] // ast-grep-ignore: platform-cfg-outside-sys
fn prompt_secret(prompt: &str) -> Result<Option<String>, std::io::Error> {
    use std::os::fd::AsRawFd as _;

    let mut err = std::io::stderr();
    write!(err, "{prompt}")?;
    err.flush()?;

    let stdin = std::io::stdin();
    let fd = stdin.as_raw_fd();
    let mut line = String::new();

    // Disable terminal ECHO via `stty -echo` when stdin is a TTY so secrets never echo.
    let is_tty = std::io::IsTerminal::is_terminal(&stdin);
    let _echo_guard = if is_tty { disable_tty_echo(fd) } else { None };

    let n = stdin.lock().read_line(&mut line)?;
    if is_tty {
        writeln!(err)?;
    }
    if n == 0 {
        return Ok(None);
    }
    Ok(Some(line.trim_end_matches(['\r', '\n']).to_owned()))
}

#[cfg(unix)] // ast-grep-ignore: platform-cfg-outside-sys
struct EchoRestoreGuard;

#[cfg(unix)] // ast-grep-ignore: platform-cfg-outside-sys
impl Drop for EchoRestoreGuard {
    fn drop(&mut self) {
        let _ = std::process::Command::new("stty")
            .arg("echo")
            .stdin(std::process::Stdio::inherit())
            .status();
    }
}

#[cfg(unix)] // ast-grep-ignore: platform-cfg-outside-sys
fn disable_tty_echo(_fd: std::os::fd::RawFd) -> Option<EchoRestoreGuard> {
    let ok = std::process::Command::new("stty")
        .arg("-echo")
        .stdin(std::process::Stdio::inherit())
        .status()
        .is_ok_and(|s| s.success());
    if ok { Some(EchoRestoreGuard) } else { None }
}

#[cfg(not(unix))]
fn prompt_secret(prompt: &str) -> Result<Option<String>, std::io::Error> {
    prompt_line(prompt)
}
