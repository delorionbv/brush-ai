//! Typed tool actions, AST/path validation, and the approval policy gate.

use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};

use brush_ai::ToolCall;
use brush_parser::{Parser, ParserOptions, ast};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

/// Maximum default bytes for bounded `ReadFile` tool calls.
pub const DEFAULT_READ_MAX_BYTES: usize = 32_768;

/// Maximum command/script/argument payload size accepted from tool JSON.
pub const MAX_ACTION_TEXT_BYTES: usize = 65_536;

/// Sensitive filename or path components that interactive agent tools must never touch.
const SENSITIVE_COMPONENTS: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".git-credentials",
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".docker",
];

/// Privileged binaries blocked in interactive release.
const PRIVILEGED_BINARIES: &[&str] = &["sudo", "su", "doas", "pkexec", "dzdo"];

/// Instruction filenames whose modification by the agent is blocked by policy.
const PROTECTED_INSTRUCTION_FILES: &[&str] = &["AGENTS.md", "AGENTS.override.md", "BRUSH.md"];

/// Typed tool invocation parsed and validated from model output.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolAction {
    /// List entries inside a directory.
    ListDir {
        /// Target directory path.
        path: PathBuf,
    },
    /// Read bounded text contents from a regular file.
    ReadFile {
        /// Target file path.
        path: PathBuf,
        /// Maximum bytes to read.
        max_bytes: usize,
    },
    /// Search recursively for a literal substring in non-binary project files.
    Search {
        /// Root directory or file to search.
        root: PathBuf,
        /// Literal text pattern to search for.
        pattern: String,
    },
    /// Change the active shell working directory.
    ChangeDir {
        /// Destination directory path.
        path: PathBuf,
    },
    /// Execute an external program using literal `argv` (no shell interpolation).
    Execute {
        /// Executable program path or name.
        program: String,
        /// Literal argument vector.
        args: Vec<String>,
    },
    /// Execute shell source inside the active Brush shell (must be free of background jobs).
    ExecuteShell {
        /// Shell script text.
        source: String,
    },
    /// Pause agent execution and ask the user a clarifying question.
    AskUser {
        /// Clarifying question text.
        question: String,
    },
}

/// Errors encountered while parsing or validating a model [`ToolCall`].
#[derive(Debug, thiserror::Error)]
pub enum PolicyError {
    /// Tool name is unknown.
    #[error("unknown tool '{0}'")]
    UnknownTool(String),
    /// Arguments were not valid JSON or missed required fields.
    #[error("invalid arguments for tool '{tool}': {message}")]
    InvalidArguments {
        /// Tool name.
        tool: String,
        /// Parse/validation failure detail.
        message: String,
    },
    /// Shell source failed syntax parsing or AST checks.
    #[error("{0}")]
    InvalidShellSource(String),
}

/// An action that has passed [`PolicyGate`] checks (and user confirmation when required).
///
/// The inner constructor is module-private so arbitrary callers cannot forge an
/// [`ApprovedAction`] without going through policy evaluation or an explicit [`PendingApproval`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovedAction {
    action: ToolAction,
    cwd: PathBuf,
    digest: String,
}

impl ApprovedAction {
    const fn new(action: ToolAction, cwd: PathBuf, digest: String) -> Self {
        Self {
            action,
            cwd,
            digest,
        }
    }

    /// Returns the approved [`ToolAction`].
    #[must_use]
    pub const fn action(&self) -> &ToolAction {
        &self.action
    }

    /// Returns the shell working directory bound to this approval.
    #[must_use]
    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// Returns the SHA-256 digest binding the action payload and working directory.
    #[must_use]
    pub fn digest(&self) -> &str {
        &self.digest
    }
}

/// An action awaiting explicit user approval, bound to its computed digest and working directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingApproval {
    action: ToolAction,
    cwd: PathBuf,
    digest: String,
}

impl PendingApproval {
    /// Converts a pending action into an [`ApprovedAction`] only after checking that the
    /// current working directory still matches the directory captured when approval was requested.
    ///
    /// # Errors
    ///
    /// Returns [`PolicyError`] if the working directory changed before execution.
    pub fn approve(self, current_cwd: &Path) -> Result<ApprovedAction, PolicyError> {
        if current_cwd != self.cwd {
            return Err(PolicyError::InvalidArguments {
                tool: String::from("approval"),
                message: format!(
                    "working directory changed from '{}' to '{}' before approval completed",
                    self.cwd.display(),
                    current_cwd.display()
                ),
            });
        }
        Ok(ApprovedAction::new(self.action, self.cwd, self.digest))
    }

    /// Returns the underlying action.
    #[must_use]
    pub const fn action(&self) -> &ToolAction {
        &self.action
    }

    /// Returns the digest string identifying this action + cwd pair.
    #[must_use]
    pub fn digest(&self) -> &str {
        &self.digest
    }
}

/// Result of evaluating a [`ToolAction`] against [`PolicyGate`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActionDecision {
    /// Safe read-only operation within the approved project scope.
    AutoApprove(ApprovedAction),
    /// Requires explicit user confirmation in the interactive UI.
    AskUser {
        /// Human-readable rationale for why confirmation is required.
        reason: String,
        /// Exact formatted preview of what will execute.
        preview: String,
        /// Bound pending action token.
        pending: PendingApproval,
    },
    /// Blocked outright by hard policy rules.
    Deny {
        /// Human-readable reason for the denial.
        reason: String,
    },
}

/// Evaluates [`ToolAction`] requests against project scope and hard policy constraints.
#[derive(Clone, Debug)]
pub struct PolicyGate {
    trusted_root: PathBuf,
    max_observation_bytes: usize,
}

impl PolicyGate {
    /// Creates a policy gate scoped to `trusted_root` and `max_observation_bytes`.
    #[must_use]
    pub fn new(trusted_root: PathBuf, max_observation_bytes: usize) -> Self {
        let canonical_root = std::fs::canonicalize(&trusted_root).unwrap_or(trusted_root);
        Self {
            trusted_root: canonical_root,
            max_observation_bytes: max_observation_bytes.max(1024),
        }
    }

    /// Returns the trusted project root directory.
    #[must_use]
    pub fn trusted_root(&self) -> &Path {
        &self.trusted_root
    }

    /// Evaluates a candidate [`ToolAction`] relative to `cwd`.
    #[must_use]
    pub fn evaluate(&self, action: ToolAction, cwd: &Path) -> ActionDecision {
        let digest = compute_action_digest(&action, cwd);
        match action {
            ToolAction::ListDir { ref path } => {
                let path = path.clone();
                self.evaluate_read_path(&path, cwd, action, digest)
            }
            ToolAction::ReadFile { ref path, .. } => {
                let path = path.clone();
                self.evaluate_read_path(&path, cwd, action, digest)
            }
            ToolAction::Search {
                ref root,
                ref pattern,
            } => {
                if pattern.is_empty() {
                    return ActionDecision::Deny {
                        reason: String::from("search pattern must not be empty"),
                    };
                }
                let root = root.clone();
                self.evaluate_read_path(&root, cwd, action, digest)
            }
            ToolAction::ChangeDir { ref path } => {
                let resolved = resolve_against(cwd, path);
                ActionDecision::AskUser {
                    reason: String::from("changing shell working directory mutates session state"),
                    preview: format!("cd {}", resolved.display()),
                    pending: PendingApproval {
                        action,
                        cwd: cwd.to_path_buf(),
                        digest,
                    },
                }
            }
            ToolAction::Execute {
                ref program,
                ref args,
            } => {
                if let Some(reason) = check_execute_blocked(program, args) {
                    return ActionDecision::Deny { reason };
                }
                let preview = format_literal_argv(program, args);
                ActionDecision::AskUser {
                    reason: String::from("external command execution requires confirmation"),
                    preview,
                    pending: PendingApproval {
                        action,
                        cwd: cwd.to_path_buf(),
                        digest,
                    },
                }
            }
            ToolAction::ExecuteShell { ref source } => {
                if let Some(reason) = check_shell_source_blocked(source) {
                    return ActionDecision::Deny { reason };
                }
                let preview = source.clone();
                ActionDecision::AskUser {
                    reason: String::from(
                        "shell script execution can have arbitrary side effects and requires confirmation",
                    ),
                    preview,
                    pending: PendingApproval {
                        action,
                        cwd: cwd.to_path_buf(),
                        digest,
                    },
                }
            }
            ToolAction::AskUser { .. } => {
                // `AskUser` does not execute side effects; the loop handles it as NeedsInput.
                ActionDecision::AutoApprove(ApprovedAction::new(action, cwd.to_path_buf(), digest))
            }
        }
    }

    fn evaluate_read_path(
        &self,
        raw_path: &Path,
        cwd: &Path,
        action: ToolAction,
        digest: String,
    ) -> ActionDecision {
        let resolved = resolve_against(cwd, raw_path);
        if let Some(reason) = check_sensitive_or_special_path(&resolved) {
            return ActionDecision::Deny { reason };
        }

        // Canonicalize to detect symlink escapes outside `trusted_root`.
        let canonical = match std::fs::canonicalize(&resolved) {
            Ok(p) => p,
            Err(_) => normalize_lexical(&resolved),
        };

        if let Some(reason) = check_sensitive_or_special_path(&canonical) {
            return ActionDecision::Deny { reason };
        }

        if canonical.starts_with(&self.trusted_root) {
            // Re-clamp ReadFile byte limit just in case.
            let clamped_action = match action {
                ToolAction::ReadFile { path, max_bytes } => ToolAction::ReadFile {
                    path,
                    max_bytes: max_bytes.clamp(1, self.max_observation_bytes),
                },
                other => other,
            };
            ActionDecision::AutoApprove(ApprovedAction::new(
                clamped_action,
                cwd.to_path_buf(),
                digest,
            ))
        } else {
            ActionDecision::AskUser {
                reason: format!(
                    "path '{}' is outside the trusted project root '{}'",
                    canonical.display(),
                    self.trusted_root.display()
                ),
                preview: format!("read/inspect '{}'", canonical.display()),
                pending: PendingApproval {
                    action,
                    cwd: cwd.to_path_buf(),
                    digest,
                },
            }
        }
    }
}

#[derive(Deserialize)]
struct PathArgs {
    path: Option<String>,
}

#[derive(Deserialize)]
struct ReadFileArgs {
    path: String,
    max_bytes: Option<usize>,
}

#[derive(Deserialize)]
struct SearchArgs {
    root: Option<String>,
    pattern: String,
}

#[derive(Deserialize)]
struct ExecuteArgs {
    program: String,
    #[serde(default)]
    args: Vec<String>,
}

#[derive(Deserialize)]
struct ExecuteShellArgs {
    source: String,
}

#[derive(Deserialize)]
struct AskUserArgs {
    question: String,
}

fn parse_json_args<T: serde::de::DeserializeOwned>(call: &ToolCall) -> Result<T, PolicyError> {
    serde_json::from_str(&call.arguments).map_err(|e| PolicyError::InvalidArguments {
        tool: call.name.clone(),
        message: e.to_string(),
    })
}

/// Parses a model [`ToolCall`] into a validated [`ToolAction`].
///
/// # Errors
///
/// Returns [`PolicyError`] if the tool name is unknown or JSON arguments are malformed or
/// out of bounds.
pub fn parse_tool_call(
    call: &ToolCall,
    max_observation_bytes: usize,
) -> Result<ToolAction, PolicyError> {
    match call.name.as_str() {
        "list_dir" => {
            let args: PathArgs = parse_json_args(call)?;
            let path = args.path.unwrap_or_else(|| String::from("."));
            validate_non_empty_no_nul(&call.name, "path", &path)?;
            Ok(ToolAction::ListDir {
                path: PathBuf::from(path),
            })
        }
        "read_file" => {
            let args: ReadFileArgs = parse_json_args(call)?;
            validate_non_empty_no_nul(&call.name, "path", &args.path)?;
            let max_bytes = args
                .max_bytes
                .unwrap_or(DEFAULT_READ_MAX_BYTES)
                .clamp(1, max_observation_bytes.max(1024));
            Ok(ToolAction::ReadFile {
                path: PathBuf::from(args.path),
                max_bytes,
            })
        }
        "search" => {
            let args: SearchArgs = parse_json_args(call)?;
            let root = args.root.unwrap_or_else(|| String::from("."));
            validate_non_empty_no_nul(&call.name, "root", &root)?;
            validate_non_empty_no_nul(&call.name, "pattern", &args.pattern)?;
            Ok(ToolAction::Search {
                root: PathBuf::from(root),
                pattern: args.pattern,
            })
        }
        "change_dir" => {
            let args: PathArgs = parse_json_args(call)?;
            let path = args.path.ok_or_else(|| PolicyError::InvalidArguments {
                tool: call.name.clone(),
                message: String::from("missing 'path' field"),
            })?;
            validate_non_empty_no_nul(&call.name, "path", &path)?;
            Ok(ToolAction::ChangeDir {
                path: PathBuf::from(path),
            })
        }
        "execute" => parse_execute_tool(call),
        "execute_shell" => {
            let args: ExecuteShellArgs = parse_json_args(call)?;
            validate_non_empty_no_nul(&call.name, "source", &args.source)?;
            Ok(ToolAction::ExecuteShell {
                source: args.source,
            })
        }
        "ask_user" => {
            let args: AskUserArgs = parse_json_args(call)?;
            validate_non_empty_no_nul(&call.name, "question", &args.question)?;
            Ok(ToolAction::AskUser {
                question: args.question,
            })
        }
        other => Err(PolicyError::UnknownTool(other.to_owned())),
    }
}

fn parse_execute_tool(call: &ToolCall) -> Result<ToolAction, PolicyError> {
    let args: ExecuteArgs = parse_json_args(call)?;
    validate_non_empty_no_nul(&call.name, "program", &args.program)?;
    for (idx, a) in args.args.iter().enumerate() {
        if a.contains('\0') || a.len() > MAX_ACTION_TEXT_BYTES {
            return Err(PolicyError::InvalidArguments {
                tool: call.name.clone(),
                message: format!("argument {idx} contains NUL byte or exceeds max length"),
            });
        }
    }
    Ok(ToolAction::Execute {
        program: args.program,
        args: args.args,
    })
}

fn validate_non_empty_no_nul(tool: &str, field: &str, value: &str) -> Result<(), PolicyError> {
    if value.trim().is_empty() {
        return Err(PolicyError::InvalidArguments {
            tool: tool.to_owned(),
            message: format!("'{field}' must not be empty"),
        });
    }
    if value.contains('\0') {
        return Err(PolicyError::InvalidArguments {
            tool: tool.to_owned(),
            message: format!("'{field}' must not contain NUL bytes"),
        });
    }
    if value.len() > MAX_ACTION_TEXT_BYTES {
        return Err(PolicyError::InvalidArguments {
            tool: tool.to_owned(),
            message: format!("'{field}' exceeds maximum size of {MAX_ACTION_TEXT_BYTES} bytes"),
        });
    }
    Ok(())
}

fn resolve_against(cwd: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    }
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp);
                }
            }
            other => out.push(other),
        }
    }
    out
}

fn check_sensitive_or_special_path(path: &Path) -> Option<String> {
    let s = path.to_string_lossy();
    if s == "/dev"
        || s.starts_with("/dev/")
        || s == "/proc"
        || s.starts_with("/proc/")
        || s == "/sys"
        || s.starts_with("/sys/")
    {
        return Some(format!(
            "access to special kernel/device path '{}' is blocked",
            path.display()
        ));
    }

    if s == "/etc/shadow" || s == "/etc/gshadow" || s == "/etc/sudoers" {
        return Some(format!(
            "access to sensitive system file '{}' is blocked",
            path.display()
        ));
    }

    for comp in path.components() {
        let text = comp.as_os_str().to_string_lossy();
        if SENSITIVE_COMPONENTS.iter().any(|s| *s == text) {
            return Some(format!(
                "access to sensitive credential path '{}' is blocked",
                path.display()
            ));
        }
        if text == ".env" || text.starts_with(".env.") {
            return Some(format!(
                "access to environment secret file '{}' is blocked",
                path.display()
            ));
        }
        if text == "ai.toml"
            && path
                .parent()
                .and_then(Path::file_name)
                .is_some_and(|p| p == "brush")
        {
            return Some(format!(
                "access to brush-ai config '{}' is blocked",
                path.display()
            ));
        }
    }

    None
}

fn check_execute_blocked(program: &str, args: &[String]) -> Option<String> {
    let base = Path::new(program)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(program);

    if PRIVILEGED_BINARIES.contains(&base) {
        return Some(format!(
            "privileged command '{base}' is blocked in interactive mode"
        ));
    }

    // Block identifiable destructive root operations.
    if base == "rm" && args.iter().any(|a| a == "/" || a == "/*") {
        return Some(String::from(
            "refusing destructive removal of root filesystem",
        ));
    }

    // Block direct instruction file modification via common file-writing utilities.
    if is_write_utility(base) {
        for arg in args {
            if mentions_protected_instruction_file(arg) {
                return Some(format!(
                    "modifying protected instruction file '{arg}' is blocked by policy"
                ));
            }
        }
    }

    None
}

fn is_write_utility(base: &str) -> bool {
    matches!(
        base,
        "tee" | "cp" | "mv" | "rm" | "touch" | "truncate" | "chmod" | "chown" | "ln" | "install"
    )
}

fn mentions_protected_instruction_file(path_like: &str) -> bool {
    let name = Path::new(path_like)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(path_like);
    PROTECTED_INSTRUCTION_FILES.contains(&name)
}

/// Validates shell source using `brush-parser` AST checks:
/// - Must parse cleanly without syntax errors.
/// - Must not contain asynchronous background jobs (`&`) or `coproc`.
/// - Must not invoke privileged elevation commands (`sudo`, `doas`, `su`, `pkexec`).
/// - Must not redirect output to protected instruction files (`AGENTS.md`, `AGENTS.override.md`, `BRUSH.md`).
fn check_shell_source_blocked(source: &str) -> Option<String> {
    let cursor = std::io::Cursor::new(source.as_bytes());
    let mut parser = Parser::new(cursor, &ParserOptions::default());
    let program = match parser.parse_program() {
        Ok(p) => p,
        Err(e) => {
            return Some(format!("shell source failed to parse: {e}"));
        }
    };

    for list in &program.complete_commands {
        if let Some(reason) = scan_compound_list(list) {
            return Some(reason);
        }
    }

    None
}

fn scan_compound_list(list: &ast::CompoundList) -> Option<String> {
    for item in &list.0 {
        if matches!(item.1, ast::SeparatorOperator::Async) {
            return Some(String::from(
                "background jobs (&) are not permitted inside interactive agent shell calls",
            ));
        }
        if let Some(reason) = scan_and_or_list(&item.0) {
            return Some(reason);
        }
    }
    None
}

fn scan_and_or_list(list: &ast::AndOrList) -> Option<String> {
    if let Some(reason) = scan_pipeline(&list.first) {
        return Some(reason);
    }
    for entry in &list.additional {
        let pipeline = match entry {
            ast::AndOr::And(p) | ast::AndOr::Or(p) => p,
        };
        if let Some(reason) = scan_pipeline(pipeline) {
            return Some(reason);
        }
    }
    None
}

fn scan_pipeline(pipeline: &ast::Pipeline) -> Option<String> {
    for cmd in &pipeline.seq {
        if let Some(reason) = scan_command(cmd) {
            return Some(reason);
        }
    }
    None
}

fn scan_command(cmd: &ast::Command) -> Option<String> {
    match cmd {
        ast::Command::Simple(simple) => scan_simple_command(simple),
        ast::Command::Compound(compound, redirects) => {
            if let Some(r) = redirects
                && let Some(reason) = scan_redirect_list(r)
            {
                return Some(reason);
            }
            scan_compound_command(compound)
        }
        ast::Command::Function(func) => {
            if let Some(r) = &func.body.1
                && let Some(reason) = scan_redirect_list(r)
            {
                return Some(reason);
            }
            scan_compound_command(&func.body.0)
        }
    }
}

fn scan_simple_command(simple: &ast::SimpleCommand) -> Option<String> {
    let mut words = Vec::new();

    if let Some(prefix) = &simple.prefix {
        for item in &prefix.0 {
            if let Some(reason) = scan_prefix_or_suffix_item(item, &mut words) {
                return Some(reason);
            }
        }
    }
    if let Some(word) = &simple.word_or_name {
        words.push(word.value.clone());
    }
    if let Some(suffix) = &simple.suffix {
        for item in &suffix.0 {
            if let Some(reason) = scan_prefix_or_suffix_item(item, &mut words) {
                return Some(reason);
            }
        }
    }

    if let Some(cmd_word) = words.first() {
        let base = Path::new(cmd_word)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(cmd_word);
        if PRIVILEGED_BINARIES.contains(&base) {
            return Some(format!(
                "privileged command '{base}' is blocked in interactive mode"
            ));
        }
        if is_write_utility(base)
            && words
                .iter()
                .skip(1)
                .any(|w| mentions_protected_instruction_file(w))
        {
            return Some(String::from(
                "modifying protected instruction files (AGENTS.md / BRUSH.md) is blocked",
            ));
        }
    }

    None
}

fn scan_prefix_or_suffix_item(
    item: &ast::CommandPrefixOrSuffixItem,
    words: &mut Vec<String>,
) -> Option<String> {
    match item {
        ast::CommandPrefixOrSuffixItem::IoRedirect(redir) => scan_redirect(redir),
        ast::CommandPrefixOrSuffixItem::Word(word) => {
            words.push(word.value.clone());
            None
        }
        ast::CommandPrefixOrSuffixItem::AssignmentWord(_, word) => {
            words.push(word.value.clone());
            None
        }
        ast::CommandPrefixOrSuffixItem::ProcessSubstitution(_, sub) => {
            scan_compound_list(&sub.list)
        }
    }
}

fn scan_redirect_list(list: &ast::RedirectList) -> Option<String> {
    for r in &list.0 {
        if let Some(reason) = scan_redirect(r) {
            return Some(reason);
        }
    }
    None
}

fn scan_redirect(redir: &ast::IoRedirect) -> Option<String> {
    match redir {
        ast::IoRedirect::File(
            _,
            ast::IoFileRedirectKind::Write
            | ast::IoFileRedirectKind::Append
            | ast::IoFileRedirectKind::Clobber
            | ast::IoFileRedirectKind::ReadAndWrite,
            ast::IoFileRedirectTarget::Filename(word),
        ) => {
            if mentions_protected_instruction_file(&word.value) {
                return Some(format!(
                    "redirecting output to protected instruction file '{}' is blocked",
                    word.value
                ));
            }
            None
        }
        ast::IoRedirect::OutputAndError(word, _)
            if mentions_protected_instruction_file(&word.value) =>
        {
            Some(format!(
                "redirecting output to protected instruction file '{}' is blocked",
                word.value
            ))
        }
        _ => None,
    }
}

fn scan_compound_command(cmd: &ast::CompoundCommand) -> Option<String> {
    match cmd {
        ast::CompoundCommand::Coprocess(_) => Some(String::from(
            "coproc background execution is not permitted inside interactive agent shell calls",
        )),
        ast::CompoundCommand::BraceGroup(bg) => scan_compound_list(&bg.list),
        ast::CompoundCommand::Subshell(sub) => scan_compound_list(&sub.list),
        ast::CompoundCommand::ForClause(fc) => scan_compound_list(&fc.body.list),
        ast::CompoundCommand::ArithmeticForClause(afc) => scan_compound_list(&afc.body.list),
        ast::CompoundCommand::CaseClause(cc) => {
            for item in &cc.cases {
                if let Some(ref c) = item.cmd
                    && let Some(reason) = scan_compound_list(c)
                {
                    return Some(reason);
                }
            }
            None
        }
        ast::CompoundCommand::IfClause(ic) => {
            if let Some(reason) = scan_compound_list(&ic.condition) {
                return Some(reason);
            }
            if let Some(reason) = scan_compound_list(&ic.then) {
                return Some(reason);
            }
            if let Some(elses) = &ic.elses {
                for ec in elses {
                    if let Some(ref cond) = ec.condition
                        && let Some(reason) = scan_compound_list(cond)
                    {
                        return Some(reason);
                    }
                    if let Some(reason) = scan_compound_list(&ec.body) {
                        return Some(reason);
                    }
                }
            }
            None
        }
        ast::CompoundCommand::WhileClause(wc) | ast::CompoundCommand::UntilClause(wc) => {
            if let Some(reason) = scan_compound_list(&wc.0) {
                return Some(reason);
            }
            scan_compound_list(&wc.1.list)
        }
        ast::CompoundCommand::Arithmetic(_) | ast::CompoundCommand::ExtendedTest(_) => None,
    }
}

fn compute_action_digest(action: &ToolAction, cwd: &Path) -> String {
    let mut hasher = Sha256::new();
    hasher.update(cwd.to_string_lossy().as_bytes());
    hasher.update(b"\0");
    if let Ok(json) = serde_json::to_vec(action) {
        hasher.update(&json);
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn format_literal_argv(program: &str, args: &[String]) -> String {
    let mut parts = Vec::with_capacity(1 + args.len());
    parts.push(shell_quote_preview(program));
    for arg in args {
        parts.push(shell_quote_preview(arg));
    }
    parts.join(" ")
}

fn shell_quote_preview(s: &str) -> String {
    if !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./:=@,".contains(&b))
    {
        s.to_owned()
    } else {
        let escaped = s.replace('\'', "'\\''");
        format!("'{escaped}'")
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn auto_approves_read_within_trusted_root_and_asks_outside() {
        let root = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let inside_file = root.path().join("README.md");
        let outside_file = outside.path().join("other.txt");
        std::fs::write(&inside_file, "hi").unwrap();
        std::fs::write(&outside_file, "out").unwrap();

        let gate = PolicyGate::new(root.path().to_path_buf(), 65_536);

        let inside = gate.evaluate(
            ToolAction::ReadFile {
                path: PathBuf::from("README.md"),
                max_bytes: 1024,
            },
            root.path(),
        );
        assert!(matches!(inside, ActionDecision::AutoApprove(_)));

        let external = gate.evaluate(
            ToolAction::ReadFile {
                path: outside_file,
                max_bytes: 1024,
            },
            root.path(),
        );
        assert!(matches!(external, ActionDecision::AskUser { .. }));
    }

    #[cfg(unix)]
    #[test]
    fn symlink_escape_requires_approval() {
        let root = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let secret = outside.path().join("secret.txt");
        std::fs::write(&secret, "top-secret").unwrap();
        let link = root.path().join("escape.txt");
        std::os::unix::fs::symlink(&secret, &link).unwrap();

        let gate = PolicyGate::new(root.path().to_path_buf(), 65_536);
        let decision = gate.evaluate(
            ToolAction::ReadFile {
                path: link,
                max_bytes: 1024,
            },
            root.path(),
        );
        assert!(matches!(decision, ActionDecision::AskUser { .. }));
    }

    #[test]
    fn blocks_sensitive_paths_and_background_jobs() {
        let root = TempDir::new().unwrap();
        let gate = PolicyGate::new(root.path().to_path_buf(), 65_536);

        let ssh_read = gate.evaluate(
            ToolAction::ReadFile {
                path: PathBuf::from("/home/user/.ssh/id_ed25519"),
                max_bytes: 1024,
            },
            root.path(),
        );
        assert!(matches!(ssh_read, ActionDecision::Deny { .. }));

        let bg_shell = gate.evaluate(
            ToolAction::ExecuteShell {
                source: String::from("sleep 10 &"),
            },
            root.path(),
        );
        assert!(matches!(bg_shell, ActionDecision::Deny { .. }));

        let nested_bg = gate.evaluate(
            ToolAction::ExecuteShell {
                source: String::from("if true; then (echo hi &); fi"),
            },
            root.path(),
        );
        assert!(matches!(nested_bg, ActionDecision::Deny { .. }));

        let sudo_exec = gate.evaluate(
            ToolAction::Execute {
                program: String::from("sudo"),
                args: vec![String::from("ls")],
            },
            root.path(),
        );
        assert!(matches!(sudo_exec, ActionDecision::Deny { .. }));

        let write_agents = gate.evaluate(
            ToolAction::ExecuteShell {
                source: String::from("echo bad > AGENTS.md"),
            },
            root.path(),
        );
        assert!(matches!(write_agents, ActionDecision::Deny { .. }));
    }

    #[test]
    fn pending_approval_rejects_cwd_drift() {
        let root = TempDir::new().unwrap();
        let other = TempDir::new().unwrap();
        let gate = PolicyGate::new(root.path().to_path_buf(), 65_536);

        let decision = gate.evaluate(
            ToolAction::Execute {
                program: String::from("git"),
                args: vec![String::from("status")],
            },
            root.path(),
        );
        let ActionDecision::AskUser { pending, .. } = decision else {
            unreachable!("expected AskUser");
        };
        assert!(pending.approve(other.path()).is_err());
    }
}
