//! Adapter connecting `brush-core` / `brush-interactive` to the AI session and agent loop.

use std::fmt::Write as _;
use std::fs::File;
use std::io::{BufRead as _, IsTerminal as _, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::time::Instant;

use brush_agent::{
    AgentError, AgentLoop, AgentOutcome, AgentUi, ApprovalDecision, ApprovedAction,
    CommandExecutor, ExecutorError, Observation, ShellContext, ToolAction,
};
use brush_ai::InvocationOverrides;
use brush_ai_context::StdFs;
use brush_ai_session::{
    InputRoute, SessionMode, SharedAiSession, SlashCommand, format_ai_help, run_model_picker,
    run_onboarding_wizard,
};
use brush_core::interfaces::{Key, KeyAction, KeySequence, KeyStroke};
use brush_interactive::{
    HookLineAction, InteractiveHook, InteractivePrompt, PlainTextInputFlag, ShellError, ShellRef,
};
use tokio_util::sync::CancellationToken;

/// Internal bound-command string emitted by the Ctrl+G keybinding.
pub(crate) const TOGGLE_MODE_CMD: &str = "__brush_ai_toggle_mode";

/// Internal bound-command string emitted by the Ctrl+T keybinding in AI mode.
pub(crate) const SELECT_MODEL_CMD: &str = "__brush_ai_select_model";

const MAX_SEARCH_FILES: usize = 2000;
const MAX_SEARCH_FILE_BYTES: u64 = 512_000;

/// Constructs a single-stroke `Ctrl+<ch>` [`KeySequence`].
#[must_use]
pub(crate) fn ctrl_key_sequence(ch: char) -> KeySequence {
    KeySequence::from(KeyStroke {
        alt: false,
        control: true,
        shift: false,
        key: Key::Character(ch),
    })
}

/// Parses keybinding specs like `"ctrl-g"` cleanly into a [`KeySequence`].
#[must_use]
pub(crate) fn parse_ui_keybinding(spec: &str, fallback_ctrl_char: char) -> KeySequence {
    let trimmed = spec.trim().to_ascii_lowercase();
    if let Some(rest) = trimmed.strip_prefix("ctrl-")
        && let Some(ch) = rest.chars().next()
        && rest.chars().count() == 1
    {
        return ctrl_key_sequence(ch);
    }
    ctrl_key_sequence(fallback_ctrl_char)
}

/// Registers AI keybindings (`Ctrl+G` toggle) on `shell`'s active input bindings.
pub(crate) fn install_ai_keybindings<SE: brush_core::ShellExtensions>(
    shell: &brush_core::Shell<SE>,
    toggle_spec: &str,
) {
    let seq = parse_ui_keybinding(toggle_spec, 'g');
    if let Some(bindings_helper) = shell.key_bindings() {
        let mut guard = tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(bindings_helper.lock())
        });
        let _ = guard.bind(seq, KeyAction::ShellCommand(String::from(TOGGLE_MODE_CMD)));
    }
}

/// Interactive host hook managing AI mode routing, prompt indicator decoration,
/// draft buffer preservation, dynamic `Ctrl+T` switching, slash commands, and agent execution.
pub(crate) struct AiInteractiveHook {
    session: SharedAiSession,
    plain_input: PlainTextInputFlag,
    synced_mode: Option<SessionMode>,
    saved_ctrl_t: Option<KeyAction>,
}

impl AiInteractiveHook {
    /// Creates a new hook wired to `session` and `plain_input`.
    #[must_use]
    pub(crate) const fn new(session: SharedAiSession, plain_input: PlainTextInputFlag) -> Self {
        Self {
            session,
            plain_input,
            synced_mode: None,
            saved_ctrl_t: None,
        }
    }

    fn sync_keybindings<SE: brush_core::ShellExtensions>(
        &mut self,
        shell: &brush_core::Shell<SE>,
        mode: SessionMode,
        select_model_spec: &str,
    ) {
        if self.synced_mode == Some(mode) {
            return;
        }
        let seq = parse_ui_keybinding(select_model_spec, 't');
        if let Some(bindings_helper) = shell.key_bindings() {
            let mut guard = tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(bindings_helper.lock())
            });
            match mode {
                SessionMode::Ai => {
                    if self.saved_ctrl_t.is_none() {
                        self.saved_ctrl_t = guard.get_current().get(&seq).cloned();
                    }
                    let _ =
                        guard.bind(seq, KeyAction::ShellCommand(String::from(SELECT_MODEL_CMD)));
                }
                SessionMode::Shell => {
                    if let Some(prev) = self.saved_ctrl_t.take() {
                        let _ = guard.bind(seq, prev);
                    } else {
                        let _ = guard.try_unbind(seq);
                    }
                }
            }
        }
        self.synced_mode = Some(mode);
    }
}

impl<SE: brush_core::ShellExtensions> InteractiveHook<SE> for AiInteractiveHook {
    fn on_compose_prompt(
        &mut self,
        shell: &mut brush_core::Shell<SE>,
        prompt: &mut InteractivePrompt,
    ) {
        let (mode, segment, select_spec) = {
            let guard = tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(self.session.0.lock())
            });
            (
                guard.mode,
                guard.prompt_segment(),
                guard.config.ui.select_model.clone(),
            )
        };

        self.plain_input
            .0
            .store(mode == SessionMode::Ai, Ordering::Relaxed);
        self.sync_keybindings(shell, mode, &select_spec);

        if let Some(badge) = segment {
            prompt.prompt = decorate_ai_prompt(&prompt.prompt, &badge);
        }
    }

    fn should_run_pre_prompt(&self, _shell: &brush_core::Shell<SE>) -> bool {
        self.session
            .0
            .try_lock()
            .is_ok_and(|g| g.mode == SessionMode::Shell)
    }

    fn on_line<'a>(
        &'a mut self,
        shell: &'a ShellRef<SE>,
        line: String,
        _user_input: bool,
        current_buffer: Option<(String, usize)>,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<HookLineAction, ShellError>> + Send + 'a>>
    {
        Box::pin(async move { self.handle_line_inner(shell, line, current_buffer).await })
    }
}

impl AiInteractiveHook {
    async fn handle_line_inner<SE: brush_core::ShellExtensions>(
        &self,
        shell: &ShellRef<SE>,
        line: String,
        current_buffer: Option<(String, usize)>,
    ) -> Result<HookLineAction, ShellError> {
        if line == TOGGLE_MODE_CMD {
            return self
                .handle_toggle_mode(current_buffer.unwrap_or_default())
                .await;
        }
        if line == SELECT_MODEL_CMD {
            return self.handle_select_model(current_buffer).await;
        }

        let route = {
            let guard = self.session.0.lock().await;
            guard.route_input(&line)
        };

        match route {
            Ok(InputRoute::Noop) => Ok(HookLineAction::Handled {
                exit_code: 0,
                next_buffer: None,
            }),
            Ok(InputRoute::ShellCommand(cmd)) => Ok(HookLineAction::ExecuteShell(cmd)),
            Ok(InputRoute::ShellEscape(cmd)) => Ok(HookLineAction::ExecuteShell(cmd)),
            Ok(InputRoute::Slash(slash)) => self.handle_slash_command(shell, slash).await,
            Ok(InputRoute::AgentGoal(goal)) => self.handle_agent_goal(shell, &goal).await,
            Err(e) => {
                let mut err = std::io::stderr();
                let _ = writeln!(err, "ai: {e}");
                Ok(HookLineAction::Handled {
                    exit_code: 2,
                    next_buffer: None,
                })
            }
        }
    }

    async fn handle_toggle_mode(
        &self,
        current_buffer: (String, usize),
    ) -> Result<HookLineAction, ShellError> {
        let mut guard = self.session.0.lock().await;
        let (new_mode, mut restored_buffer) = guard.toggle_mode(current_buffer);

        // First entry to AI mode when unconfigured triggers onboarding on TTY; cancelling returns to SHELL.
        if new_mode == SessionMode::Ai
            && !guard.has_valid_profile()
            && std::io::stdin().is_terminal()
            && std::io::stderr().is_terminal()
        {
            match run_onboarding_wizard(&mut guard).await {
                Ok(true) => {}
                Ok(false) => {
                    restored_buffer = guard
                        .switch_mode(SessionMode::Shell, Some(restored_buffer))
                        .unwrap_or_default();
                }
                Err(e) => {
                    let _ = writeln!(std::io::stderr(), "onboarding failed: {e}");
                    restored_buffer = guard
                        .switch_mode(SessionMode::Shell, Some(restored_buffer))
                        .unwrap_or_default();
                }
            }
        }

        self.plain_input
            .0
            .store(guard.mode == SessionMode::Ai, Ordering::Relaxed);
        drop(guard);

        Ok(HookLineAction::Handled {
            exit_code: 0,
            next_buffer: Some(restored_buffer),
        })
    }

    async fn handle_select_model(
        &self,
        current_buffer: Option<(String, usize)>,
    ) -> Result<HookLineAction, ShellError> {
        let mut err = std::io::stderr();
        let _ = writeln!(err);
        let mut guard = self.session.0.lock().await;
        let exit_code = match run_model_picker(&mut guard, false, true).await {
            Ok(()) => 0,
            Err(e) => {
                let _ = writeln!(err, "model selector: {e}");
                1
            }
        };
        drop(guard);
        Ok(HookLineAction::Handled {
            exit_code,
            next_buffer: current_buffer,
        })
    }

    async fn handle_slash_command<SE: brush_core::ShellExtensions>(
        &self,
        shell: &ShellRef<SE>,
        slash: SlashCommand,
    ) -> Result<HookLineAction, ShellError> {
        let cwd = shell.lock().await.working_dir().to_path_buf();
        let mut err = std::io::stderr();
        let mut out = std::io::stdout();

        match slash {
            SlashCommand::Shell => {
                let mut guard = self.session.0.lock().await;
                let restored = guard.switch_mode(SessionMode::Shell, None);
                self.plain_input.0.store(false, Ordering::Relaxed);
                drop(guard);
                return Ok(HookLineAction::Handled {
                    exit_code: 0,
                    next_buffer: restored,
                });
            }
            SlashCommand::Setup => {
                let mut guard = self.session.0.lock().await;
                if let Err(e) = run_onboarding_wizard(&mut guard).await {
                    let _ = writeln!(err, "/setup: {e}");
                    return Ok(HookLineAction::Handled {
                        exit_code: 1,
                        next_buffer: None,
                    });
                }
            }
            SlashCommand::Models { refresh } => {
                let interactive = std::io::stdin().is_terminal() && std::io::stderr().is_terminal();
                let mut guard = self.session.0.lock().await;
                if let Err(e) = run_model_picker(&mut guard, refresh, interactive).await {
                    let _ = writeln!(err, "/models: {e}");
                    return Ok(HookLineAction::Handled {
                        exit_code: 1,
                        next_buffer: None,
                    });
                }
            }
            SlashCommand::ModelSet { model } => {
                let res = self.session.0.lock().await.set_session_model(&model);
                if let Err(e) = res {
                    let _ = writeln!(err, "/model: {e}");
                    return Ok(HookLineAction::Handled {
                        exit_code: 2,
                        next_buffer: None,
                    });
                }
                let _ = writeln!(err, "Selected model '{model}' for next request.");
            }
            SlashCommand::ProfileUse { profile } => {
                let res = self.session.0.lock().await.set_session_profile(&profile);
                if let Err(e) = res {
                    let _ = writeln!(err, "/profile: {e}");
                    return Ok(HookLineAction::Handled {
                        exit_code: 2,
                        next_buffer: None,
                    });
                }
                let _ = writeln!(err, "Switched to profile '{profile}'.");
            }
            SlashCommand::Status => {
                let text = self.session.0.lock().await.format_status();
                let _ = write!(out, "{text}");
                let _ = out.flush();
            }
            SlashCommand::Context => {
                let text = self.session.0.lock().await.format_context(&cwd);
                let _ = write!(out, "{text}");
                let _ = out.flush();
            }
            SlashCommand::Reset => {
                self.session.0.lock().await.reset_conversation();
                let _ = writeln!(err, "AI conversation cleared (shell state untouched).");
            }
            SlashCommand::Help => {
                let _ = write!(out, "{}", format_ai_help());
                let _ = out.flush();
            }
        }

        Ok(HookLineAction::Handled {
            exit_code: 0,
            next_buffer: None,
        })
    }

    async fn handle_agent_goal<SE: brush_core::ShellExtensions>(
        &self,
        shell: &ShellRef<SE>,
        goal: &str,
    ) -> Result<HookLineAction, ShellError> {
        let mut err = std::io::stderr();
        let initial_cwd = shell.lock().await.working_dir().to_path_buf();

        // Snapshot provider settings, credentials, and conversation without holding the lock across HTTP/tools.
        let (effective, client, mut conversation, recent_cmds) = {
            let mut guard = self.session.0.lock().await;
            let Ok((eff, cli)) = guard.build_client(&InvocationOverrides::default()) else {
                let _ = writeln!(
                    err,
                    "No valid AI profile configured. Run '/setup' first or press Ctrl+G to return to SHELL."
                );
                return Ok(HookLineAction::Handled {
                    exit_code: 2,
                    next_buffer: None,
                });
            };
            if let Some(ref scope) = guard.conversation_scope
                && *scope != initial_cwd
            {
                guard.conversation.clear();
            }
            guard.conversation_scope = Some(initial_cwd.clone());
            guard.ai_history.push(goal.to_owned());
            (
                eff,
                cli,
                guard.conversation.clone(),
                guard.recent_commands.clone(),
            )
        };

        let mut executor = BrushCommandExecutor::new(
            shell.clone(),
            effective.limits.max_observation_bytes,
            recent_cmds,
        )
        .await;
        let mut ui = TerminalAgentUi;

        let trusted_root = discover_trusted_root(&initial_cwd);
        let agent_loop = AgentLoop::new(
            &client,
            &StdFs,
            effective.model,
            effective.limits,
            trusted_root,
        );

        let cancel = CancellationToken::new();
        let cancel_sig = cancel.clone();
        let sig_task = tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                cancel_sig.cancel();
            }
        });

        let outcome = agent_loop
            .run_goal(goal, &mut conversation, &mut executor, &mut ui, &cancel)
            .await;

        sig_task.abort();

        let exit_code = self.record_agent_outcome(&outcome, conversation).await;
        Ok(HookLineAction::Handled {
            exit_code,
            next_buffer: None,
        })
    }

    async fn record_agent_outcome(
        &self,
        outcome: &AgentOutcome,
        conversation: Vec<brush_ai::Message>,
    ) -> u8 {
        let mut err = std::io::stderr();
        match outcome {
            AgentOutcome::Complete { summary, usage } => {
                if !summary.is_empty() && !summary.ends_with('\n') {
                    let _ = writeln!(std::io::stdout());
                }
                let mut guard = self.session.0.lock().await;
                guard.conversation = conversation;
                guard.last_usage = Some(*usage);
                drop(guard);
                0
            }
            AgentOutcome::NeedsInput { question } => {
                let _ = writeln!(err, "\n[ai needs clarification] {question}");
                self.session.0.lock().await.conversation = conversation;
                0
            }
            AgentOutcome::Cancelled { completed_steps } => {
                let _ = writeln!(
                    err,
                    "\n[ai cancelled after {completed_steps} step(s); any completed shell effects remain active]"
                );
                130
            }
            AgentOutcome::Blocked { reason } => {
                let _ = writeln!(err, "\n[ai blocked] {reason}");
                1
            }
            AgentOutcome::BudgetExceeded {
                completed_steps,
                reason,
            } => {
                let _ = writeln!(
                    err,
                    "\n[ai budget exceeded after {completed_steps} step(s)] {reason}"
                );
                self.session.0.lock().await.conversation = conversation;
                1
            }
            AgentOutcome::Failed { reason } => {
                let _ = writeln!(err, "\n[ai error] {reason}");
                1
            }
        }
    }
}

fn decorate_ai_prompt(original: &str, badge: &str) -> String {
    let trimmed = original.trim_end();
    if let Some(prefix) = trimmed.strip_suffix('$') {
        format!(
            "{}{} > ",
            prefix.trim_end(),
            if prefix.trim_end().is_empty() {
                badge.to_owned()
            } else {
                format!(" {badge}")
            }
        )
    } else if let Some(prefix) = trimmed.strip_suffix('#') {
        format!(
            "{}{} > ",
            prefix.trim_end(),
            if prefix.trim_end().is_empty() {
                badge.to_owned()
            } else {
                format!(" {badge}")
            }
        )
    } else if trimmed.is_empty() {
        format!("{badge} > ")
    } else {
        format!("{trimmed} {badge} > ")
    }
}

fn discover_trusted_root(cwd: &Path) -> PathBuf {
    let mut cur = Some(cwd);
    while let Some(dir) = cur {
        if dir.join(".git").exists() {
            return dir.to_path_buf();
        }
        cur = dir.parent();
    }
    cwd.to_path_buf()
}

/// Interactive terminal [`AgentUi`] implementation writing deltas to stdout and approvals to stderr.
#[derive(Default)]
struct TerminalAgentUi;

#[async_trait::async_trait]
impl AgentUi for TerminalAgentUi {
    async fn on_text_delta(&mut self, delta: &str) {
        let mut out = std::io::stdout();
        let _ = out.write_all(delta.as_bytes());
        let _ = out.flush();
    }

    async fn on_status(&mut self, message: &str) {
        let _ = writeln!(std::io::stderr(), "{message}");
    }

    async fn request_approval(
        &mut self,
        reason: &str,
        preview: &str,
        cwd: &Path,
        cancel: &CancellationToken,
    ) -> Result<ApprovalDecision, AgentError> {
        let mut err = std::io::stderr();
        let _ = writeln!(err, "\n[ai approval required]");
        let _ = writeln!(err, "  reason: {reason}");
        let _ = writeln!(err, "  cwd:    {}", cwd.display());
        let _ = writeln!(err, "  action: {preview}");
        let _ = write!(err, "Approve? [y]es once / [n]o deny / [a]bort goal: ");
        let _ = err.flush();

        let read_fut = tokio::task::spawn_blocking(|| {
            let mut line = String::new();
            let stdin = std::io::stdin();
            let n = stdin.lock().read_line(&mut line)?;
            if n == 0 {
                return Ok::<_, std::io::Error>(None);
            }
            Ok(Some(line))
        });

        let answer = tokio::select! {
            () = cancel.cancelled() => return Ok(ApprovalDecision::Abort),
            res = read_fut => match res {
                Ok(Ok(Some(s))) => s,
                Ok(Ok(None)) => return Ok(ApprovalDecision::Deny),
                Ok(Err(e)) => return Err(AgentError::Ui(e.to_string())),
                Err(e) => return Err(AgentError::Ui(e.to_string())),
            }
        };

        match answer.trim().to_ascii_lowercase().as_str() {
            "y" | "yes" => Ok(ApprovalDecision::ApproveOnce),
            "a" | "abort" => Ok(ApprovalDecision::Abort),
            _ => Ok(ApprovalDecision::Deny),
        }
    }
}

/// Real Brush shell executor implementing [`CommandExecutor`] against `ShellRef<SE>`.
struct BrushCommandExecutor<SE: brush_core::ShellExtensions> {
    shell: ShellRef<SE>,
    max_observation_bytes: usize,
    recent_commands: Vec<String>,
    cached_ctx: ShellContext,
}

impl<SE: brush_core::ShellExtensions> BrushCommandExecutor<SE> {
    async fn new(
        shell: ShellRef<SE>,
        max_observation_bytes: usize,
        recent_commands: Vec<String>,
    ) -> Self {
        let (cwd, last_exit_status) = {
            let locked = shell.lock().await;
            (
                locked.working_dir().to_path_buf(),
                i32::from(locked.last_exit_status()),
            )
        };
        Self {
            shell,
            max_observation_bytes,
            recent_commands,
            cached_ctx: ShellContext {
                cwd,
                last_exit_status,
                recent_commands: vec![],
            },
        }
    }

    async fn refresh_context(&mut self) -> PathBuf {
        let locked = self.shell.lock().await;
        let cwd = locked.working_dir().to_path_buf();
        self.cached_ctx = ShellContext {
            cwd: cwd.clone(),
            last_exit_status: i32::from(locked.last_exit_status()),
            recent_commands: self.recent_commands.clone(),
        };
        cwd
    }
}

#[async_trait::async_trait]
impl<SE: brush_core::ShellExtensions> CommandExecutor for BrushCommandExecutor<SE> {
    fn context(&self) -> ShellContext {
        self.cached_ctx.clone()
    }

    async fn execute(
        &mut self,
        action: ApprovedAction,
        cancel: &CancellationToken,
    ) -> Result<Observation, ExecutorError> {
        if cancel.is_cancelled() {
            return Err(ExecutorError::Cancelled);
        }

        let start = Instant::now();
        let prev_cwd = self.cached_ctx.cwd.clone();

        match action.action() {
            ToolAction::ListDir { path } => self.exec_list_dir(&prev_cwd, path, start).await,
            ToolAction::ReadFile { path, max_bytes } => {
                self.exec_read_file(&prev_cwd, path, *max_bytes, start)
                    .await
            }
            ToolAction::Search { root, pattern } => {
                self.exec_search(&prev_cwd, root, pattern, start).await
            }
            ToolAction::ChangeDir { path } => {
                let target = resolve_path(&prev_cwd, path);
                self.shell
                    .lock()
                    .await
                    .set_working_dir(&target)
                    .map_err(|e| ExecutorError::Runtime(e.to_string()))?;
                let updated_cwd = self.refresh_context().await;
                Ok(Observation {
                    exit_code: 0,
                    stdout: format!("cwd changed to {}\n", updated_cwd.display()),
                    stderr: String::new(),
                    truncated: false,
                    duration_ms: duration_ms_u64(start),
                    new_cwd: Some(updated_cwd),
                })
            }
            ToolAction::Execute { program, args } => {
                let script = build_literal_command_source(program, args);
                self.exec_shell_source(&prev_cwd, &script, cancel, start)
                    .await
            }
            ToolAction::ExecuteShell { source } => {
                self.exec_shell_source(&prev_cwd, source, cancel, start)
                    .await
            }
            ToolAction::AskUser { .. } => Ok(Observation {
                exit_code: 0,
                stdout: String::new(),
                stderr: String::new(),
                truncated: false,
                duration_ms: 0,
                new_cwd: None,
            }),
        }
    }
}

impl<SE: brush_core::ShellExtensions> BrushCommandExecutor<SE> {
    async fn exec_list_dir(
        &self,
        prev_cwd: &Path,
        path: &Path,
        start: Instant,
    ) -> Result<Observation, ExecutorError> {
        let target = resolve_path(prev_cwd, path);
        let max_bytes = self.max_observation_bytes;
        let (stdout, truncated) =
            tokio::task::spawn_blocking(move || list_dir_bounded(&target, max_bytes))
                .await
                .map_err(|e| ExecutorError::Runtime(e.to_string()))??;
        Ok(Observation {
            exit_code: 0,
            stdout,
            stderr: String::new(),
            truncated,
            duration_ms: duration_ms_u64(start),
            new_cwd: None,
        })
    }

    async fn exec_read_file(
        &self,
        prev_cwd: &Path,
        path: &Path,
        max_bytes: usize,
        start: Instant,
    ) -> Result<Observation, ExecutorError> {
        let target = resolve_path(prev_cwd, path);
        let limit = max_bytes.min(self.max_observation_bytes);
        let (stdout, truncated) =
            tokio::task::spawn_blocking(move || read_file_bounded(&target, limit))
                .await
                .map_err(|e| ExecutorError::Runtime(e.to_string()))??;
        Ok(Observation {
            exit_code: 0,
            stdout,
            stderr: String::new(),
            truncated,
            duration_ms: duration_ms_u64(start),
            new_cwd: None,
        })
    }

    async fn exec_search(
        &self,
        prev_cwd: &Path,
        root: &Path,
        pattern: &str,
        start: Instant,
    ) -> Result<Observation, ExecutorError> {
        let target = resolve_path(prev_cwd, root);
        let pat = pattern.to_owned();
        let limit = self.max_observation_bytes;
        let (stdout, truncated) =
            tokio::task::spawn_blocking(move || search_bounded(&target, &pat, limit))
                .await
                .map_err(|e| ExecutorError::Runtime(e.to_string()))?;
        Ok(Observation {
            exit_code: 0,
            stdout,
            stderr: String::new(),
            truncated,
            duration_ms: duration_ms_u64(start),
            new_cwd: None,
        })
    }

    async fn exec_shell_source(
        &mut self,
        prev_cwd: &Path,
        source: &str,
        cancel: &CancellationToken,
        start: Instant,
    ) -> Result<Observation, ExecutorError> {
        let res =
            run_shell_captured(&self.shell, source, self.max_observation_bytes, cancel).await?;
        let updated_cwd = self.refresh_context().await;
        Ok(Observation {
            exit_code: res.exit_code,
            stdout: res.stdout,
            stderr: res.stderr,
            truncated: res.truncated,
            duration_ms: duration_ms_u64(start),
            new_cwd: (updated_cwd != prev_cwd).then_some(updated_cwd),
        })
    }
}

struct CapturedRun {
    exit_code: i32,
    stdout: String,
    stderr: String,
    truncated: bool,
}

#[allow(
    clippy::significant_drop_tightening,
    reason = "fut borrows MutexGuard across tokio::select! cancellation"
)]
async fn run_shell_captured<SE: brush_core::ShellExtensions>(
    shell: &ShellRef<SE>,
    source: &str,
    max_bytes: usize,
    cancel: &CancellationToken,
) -> Result<CapturedRun, ExecutorError> {
    let (out_rx, out_tx) = std::io::pipe()?;
    let (err_rx, err_tx) = std::io::pipe()?;
    let null_in =
        brush_core::openfiles::null().map_err(|e| ExecutorError::Runtime(e.to_string()))?;

    let mut out_task = tokio::task::spawn_blocking(move || drain_bounded_reader(out_rx, max_bytes));
    let mut err_task = tokio::task::spawn_blocking(move || drain_bounded_reader(err_rx, max_bytes));

    let exec_res = {
        let mut locked = shell.lock().await;
        let mut params = locked.default_exec_params();
        params.set_fd(0, null_in);
        params.set_fd(1, brush_core::openfiles::OpenFile::from(out_tx));
        params.set_fd(2, brush_core::openfiles::OpenFile::from(err_tx));
        let source_info = brush_core::SourceInfo::from("ai-agent");

        let fut = locked.run_string(source.to_owned(), &source_info, &params);
        tokio::select! {
            () = cancel.cancelled() => Err(ExecutorError::Cancelled),
            res = fut => res.map_err(|e| ExecutorError::Runtime(e.to_string())),
        }
    };

    // Wait briefly for pipe drains; abort if an orphaned descendant kept fds open past timeout.
    let (stdout, out_trunc) = join_drain_bounded(&mut out_task).await;
    let (stderr, err_trunc) = join_drain_bounded(&mut err_task).await;

    let result = exec_res?;
    Ok(CapturedRun {
        exit_code: i32::from(u8::from(result.exit_code)),
        stdout,
        stderr,
        truncated: out_trunc || err_trunc,
    })
}

async fn join_drain_bounded(
    handle: &mut tokio::task::JoinHandle<(String, bool)>,
) -> (String, bool) {
    if let Ok(Ok(pair)) =
        tokio::time::timeout(std::time::Duration::from_millis(500), &mut *handle).await
    {
        pair
    } else {
        handle.abort();
        (String::new(), false)
    }
}

fn drain_bounded_reader(mut reader: impl std::io::Read, max_bytes: usize) -> (String, bool) {
    let mut retained = Vec::new();
    let mut truncated = false;
    let mut buf = [0u8; 8192];

    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if retained.len() < max_bytes {
                    let take = (max_bytes - retained.len()).min(n);
                    retained.extend_from_slice(&buf[..take]);
                    if take < n {
                        truncated = true;
                    }
                } else {
                    truncated = true;
                }
            }
        }
    }

    (String::from_utf8_lossy(&retained).into_owned(), truncated)
}

fn build_literal_command_source(program: &str, args: &[String]) -> String {
    let mut cmd = String::from("command -- ");
    cmd.push_str(&posix_single_quote(program));
    for arg in args {
        cmd.push(' ');
        cmd.push_str(&posix_single_quote(arg));
    }
    cmd
}

fn posix_single_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

fn resolve_path(cwd: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    }
}

fn list_dir_bounded(dir: &Path, max_bytes: usize) -> Result<(String, bool), ExecutorError> {
    let mut entries = Vec::new();
    for entry_res in std::fs::read_dir(dir)? {
        let entry = entry_res?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let meta = entry.file_type()?;
        let suffix = if meta.is_dir() {
            "/"
        } else if meta.is_symlink() {
            "@"
        } else {
            ""
        };
        entries.push(format!("{name}{suffix}"));
    }
    entries.sort();

    let mut out = String::new();
    let mut truncated = false;
    for item in entries {
        if out.len() + item.len() + 1 > max_bytes {
            truncated = true;
            break;
        }
        out.push_str(&item);
        out.push('\n');
    }
    Ok((out, truncated))
}

fn read_file_bounded(path: &Path, max_bytes: usize) -> Result<(String, bool), ExecutorError> {
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() {
        return Err(ExecutorError::Invalid(format!(
            "'{}' is not a regular file",
            path.display()
        )));
    }

    let mut file = File::open(path)?;
    let mut buf = Vec::with_capacity(max_bytes.min(65_536));
    let mut take = (&mut file).take((max_bytes as u64).saturating_add(1));
    take.read_to_end(&mut buf)?;

    let truncated = buf.len() > max_bytes;
    if truncated {
        buf.truncate(max_bytes);
    }
    Ok((String::from_utf8_lossy(&buf).into_owned(), truncated))
}

fn search_bounded(root: &Path, pattern: &str, max_bytes: usize) -> (String, bool) {
    let mut out = String::new();
    let mut truncated = false;
    let mut stack = vec![root.to_path_buf()];
    let mut files_visited = 0usize;

    while let Some(path) = stack.pop() {
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if let Some(name) = path.file_name().and_then(|n| n.to_str())
                && matches!(name, ".git" | "target" | "node_modules")
            {
                continue;
            }
            if let Ok(rd) = std::fs::read_dir(&path) {
                let mut children: Vec<PathBuf> =
                    rd.filter_map(|r| r.ok().map(|e| e.path())).collect();
                children.sort();
                children.reverse();
                stack.extend(children);
            }
        } else if meta.is_file() {
            files_visited += 1;
            if files_visited > MAX_SEARCH_FILES {
                truncated = true;
                break;
            }
            if meta.len() > MAX_SEARCH_FILE_BYTES {
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            if bytes.contains(&0) {
                continue;
            }
            let Ok(text) = std::str::from_utf8(&bytes) else {
                continue;
            };
            for (idx, line) in text.lines().enumerate() {
                if line.contains(pattern) {
                    let row = format!("{}:{}: {}\n", path.display(), idx + 1, line);
                    if out.len() + row.len() > max_bytes {
                        truncated = true;
                        return (out, truncated);
                    }
                    let _ = write!(out, "{row}");
                }
            }
        }
    }

    (out, truncated)
}

fn duration_ms_u64(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}
