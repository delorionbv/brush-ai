# brush+ai — Product and Engineering Specification

**Version:** 2.0 draft · **Status:** Proposed, ready for implementation discovery  
**Base:** [Brush](https://github.com/reubeno/brush), pin an exact 0.5-series release/commit in M0  
**Target:** Linux and macOS; Windows support deferred  
**Source:** `idea-architecture-design.txt` (user-provided design)

## 1. Product definition

An AI-native Bash-compatible shell, not a chatbot that happens to run commands. Preserve Brush's existing shell state, scripts, completion, history, job control and startup behavior. Add explicit AI filters, an interactive agent and durable autonomous operations, with an unmistakable mode indicator and user-controlled model selection.

Normative terms: MUST indicates a release requirement; SHOULD indicates a target that may be waived with a documented decision. Rust interfaces below describe contracts, not verified upstream signatures.

### 1.1 Requirements

| ID | Requirement | Acceptance |
|---|---|---|
| R01 | Plain shell | Existing commands and scripts execute without any LLM calls or AI configuration dependency. |
| R02 | AI mode | Switch with Ctrl+G; preserve editor buffer, cwd, shell variables and history. |
| R03 | Onboarding | Configure endpoint, credential, discover/select model and verify capabilities interactively. |
| R04 | Model selection | Ctrl+T in AI mode; active profile/model displayed in prompt; selection applies to next request. |
| R05 | AI filter | `command \| ai 'instruction'` supports pipelines, redirection and streaming. |
| R06 | Agent | Bounded tool loop with approval, cancellation, observations and follow-up. |
| R07 | Context | Resolve AGENTS.md / BRUSH.md relative to shell cwd; no automatic secret collection. |
| R08 | Cancellation | Cancel network requests, agent loops and owned foreground jobs; preserve normal job control. |
| R09 | Maintenance | AI-free upstream build, independent crates, documented minimal patch set. |
| R10 | Privacy | Explicit transmission of pipe data or goal/context; no implicit background requests from the shell; explicitly started durable tasks may continue independently. |
| R11 | Durable tasks | Persist versioned plans, state and evidence; resume after interruption without blindly replaying side effects. |
| R12 | Supervision | Detach/attach tasks, monitor long-running jobs, support controlled PTY interaction and cancellation. |
| R13 | Secure input | Request and inject secrets without placing raw values in model requests, journals or shell history. |
| R14 | Scoped authority | Bind approvals to plan revisions, exact actions or enforceable grants; expire and revoke grants. |
| R15 | Verification | Evaluate explicit postconditions and produce evidence-backed reports and artifacts. |
| R16 | Tools and skills | Discover trusted reusable procedures and external tools with explicit capabilities and provenance. |
| R17 | Task memory | Preserve decisions, unresolved questions and evidence across context compaction and restart. |
| R18 | Isolation | Detached tasks cannot mutate the interactive shell's in-memory state; enforce unattended grants at OS boundary or fail closed. |

### 1.2 Scope and non-goals

Interactive release (M0–M8): one OpenAI-compatible Chat Completions adapter, profile management, local endpoint support, agent tools, basic policy, bounded output, Linux/macOS PTY tests. Durable release (M9–M17): persistent tasks, supervised processes, secret brokerage, skills, research/MCP, verification and recovery. No bundled inference, remote execution, policy DSL, plugin marketplace, GUI, or agent-driven changes to instruction files. OS isolation is required for broad unattended grants; platform-specific support is gated. Azure-specific authentication and provider-specific API variants are not promised by generic compatibility. Do not market approval gates as isolation.

## 2. User experience and interaction contract

### 2.1 Modes

| Behavior | SHELL (default) | AI |
|---|---|---|
| Enter | Brush parser/executor, unchanged | Natural-language goal submitted to agent |
| Ctrl+G | Enter AI mode (onboard if needed) | Return to shell mode |
| Ctrl+T | Existing editor binding | Open model selector |
| `!<command>` | Ordinary Bash syntax | Execute remainder as normal Brush command |
| Explicit `ai` filter | Available if AI feature compiled | Use `!command \| ai ...` |
| History | Existing command history | Separate local goal history, opt-in persistence |
| Completion | Existing Brush completion | Goal editing; slash-command completion |
| Ctrl+C | Upstream behavior | Cancel current operation, or clear idle buffer |

Do not infer whether input is Bash or natural language: `ls` in AI mode is a goal, `!ls` runs immediately as a shell command. No hidden intent-classification call. An optional hybrid mode is post-v1. In SHELL mode the explicitly invoked `ai` builtin is the only AI exception (including explicit management commands). For a hard no-AI session support `--no-ai`, disabling AI builtin registration and UI. Noninteractive invocations never use natural-language routing; explicit filter calls may use preconfigured profiles but never launch onboarding.

Mode transitions occur only at an idle primary prompt, not during heredocs, multiline shell continuation, foreground programs or approval dialogs. Preserve separate draft buffers by mode; toggling back restores the original text/cursor. Keybindings are configurable; fallback commands are `ai mode on/off` in SHELL and `/shell` in AI. Verify conflicts with the pinned editor and terminal; do not steal bindings when AI disabled. AI startup is opt-in via `--ai` or config; no onboarding during ordinary shell launch.

### 2.2 Prompt

```text
~/project [SH] $ git status
~/project [AI:local/qwen3] > explain the failing tests
~/project [AI:work/gpt-model] > !git diff --stat
~/project [AI:unconfigured] > /setup
```

SHELL retains PS1 exactly by default (optional [SH] decoration). AI uses a separately rendered, escaped, width-bounded mode/profile/model segment alongside existing prompt; full ID visible in selector and `/status`. Never mutate PS1 or evaluate model IDs as shell syntax. Disable shell-specific inline suggestions in AI mode. Existing prompt hooks must not fire repeatedly on selector redraw. No color-only mode distinctions. Profile/model selection is session-local unless explicitly saved as default. A goal or task captures its model/profile snapshot at start; changes affect subsequent goals only unless a durable task is explicitly reconfigured.

### 2.3 Onboarding

Triggered by `ai setup`, `/setup`, or first entry to AI mode if no valid profile exists. Cancellation returns to prior mode and keeps any previous configuration intact.

1. Choose preset: OpenAI (`https://api.openai.com/v1`), Ollama (`http://127.0.0.1:11434/v1`), or custom base URL. Presets are conveniences, not guarantees of feature support.
2. Enter profile name and base URL; validate scheme, normalize trailing slash; reject embedded credentials, query and fragment. HTTPS required for remote endpoints by default; loopback HTTP allowed. Explicitly confirm non-loopback HTTP only in advanced configuration.
3. Choose credential source: environment reference, OS keyring, session-only masked input, or none for unauthenticated local service. Never echo or save raw key in TOML. No command-line key flag. Confirm destination before sending credential to a custom endpoint.
4. Fetch `GET {base}/models`, parse IDs, sort and deduplicate, display searchable selector. Distinguish auth failures, TLS/network failures, unsupported listing, and empty list. Manual model entry always available; do not assume first model is suitable.
5. Verify selected model using a minimal explicit test request; show that it may incur usage. Probe text completion and optionally streaming/tool calls separately. Model listing alone does not establish tool support. Allow pipe-only models and label their limitations. Probe results are advisory, actual responses validated every time.
6. Show summary (endpoint, profile, model, credential source, detected capabilities; never key), ask to save or use for session only. Atomic config write; preserve old config on failure, clean up newly created keyring entry if transaction fails.
7. Enter AI mode if agent capability verified; otherwise show pipe-only status and allow selecting another model. Offline/unverified profiles may be saved explicitly but must not be reported as verified.

Onboarding does not send cwd, environment, history, or project files. Use local stub tests for all steps. An endpoint change invalidates model discovery cache and credential association; never silently reuse secret at a different origin.

### 2.4 Management commands

| Shell invocation | AI equivalent | Behavior |
|---|---|---|
| `ai setup` | `/setup` | Create/edit profile |
| `ai models` | `/models` | List/select cached or refreshed models interactively |
| `ai models --refresh` | `/models refresh` | Explicit network refresh |
| `ai model set ID` | `/model ID` | Select session model, validate against known list or explicit manual ID |
| `ai profile use NAME` | `/profile NAME` | Change session profile/model |
| `ai status` | `/status` | Local settings, capabilities, usage, no secrets |
| `ai context` | `/context` | Show effective context and instruction sources locally |
| `ai mode on/off` | `/shell` | Idle prompt transition |
| `ai reset` | `/reset` | Clear agent conversation (not shell state) |
| `ai help` | `/help` | Commands and bindings |

Reserve management words; use `ai -- 'setup'` to pass a literal prompt. Management commands require foreground interactive context when using selectors; machine-readable listing and explicit config changes may run without TTY. Mode/config mutations inside pipelines, subshells or background jobs must be rejected or remain local to the child; never mutate parent session implicitly. Unknown slash commands show an error instead of sending a goal.

### 2.5 Durable task UX (M9–M17)

AI-mode goals remain foreground by default. `/task new <goal>` creates a persistent task explicitly; no heuristic silently detaches work. `ai task new -- <goal>` is the shell equivalent. Show `[AI:profile/model | task:ID running]` only for an attached task; SHELL PS1 remains unchanged. A local status query is not a model call.

| AI command | Contract |
|---|---|
| `/tasks` | List tasks, state, pending input, last activity |
| `/task new GOAL` | Create draft and plan; no effects until approved |
| `/task plan ID` | Show revision, prerequisites, risks and verification |
| `/task approve ID` | Review plan and separately review action grants |
| `/task attach ID` / `/task detach` | Subscribe/unsubscribe UI; no effect on worker ownership |
| `/task pause ID` / `/task resume ID` | Pause at safe boundary; reconcile before resuming |
| `/task cancel ID` | Request cancellation; report cleanup or unresolved process |
| `/task input ID` | Answer pending typed question through appropriate secure channel |
| `/task logs ID` / `/task report ID` | Redacted events and evidence-backed report |
| `/task revoke ID` | Revoke grants and stop new affected actions |

Shell equivalents use `ai task ...`; structured output via `--json` for status/list, never secrets. Ctrl+C cancels foreground interaction or detaches an attached view; stopping detached work requires explicit task cancellation. Display which action will occur. `/reset` never deletes durable tasks. `--no-ai` prevents new AI activity in this shell, not already authorized supervisor tasks; document how to stop those independently.

## 3. Architecture

```mermaid
flowchart TD
  Shell[brush-shell composition root] --> UI[brush-interactive adapter]
  UI --> Session[brush-ai-session]
  UI --> Core[brush-core]
  Session --> Agent[brush-agent]
  Session --> LLM[brush-ai]
  Core --> Parser[brush-parser]
  Agent --> Exec[Brush executor adapter]
  Exec --> Core
  Agent --> Context[brush-ai-context]
  Agent --> LLM
  Pipe[brush-ai-pipe builtin] --> LLM
  Pipe --> Context
  Shell --> Pipe
  Shell --> Session
```

The diagram denotes runtime relationships as well as dependencies; `brush-core` never imports AI modules. The composition root registers extensions and routes editor actions. Avoid circular crate dependencies by keeping UI port traits upstream-neutral and injecting an implementation at startup.

| Crate | Responsibility | Dependencies (project-local) |
|---|---|---|
| brush-ai | Config schema, profiles, credentials interface, HTTP protocol, model catalog, errors | None |
| brush-ai-context | Instruction resolver, bounded context types | None |
| brush-ai-session | Mode, model selection, onboarding state machine, per-session settings | brush-ai, brush-ai-context, brush-agent |
| brush-ai-pipe | Filter and management builtin adapter | brush-core, brush-ai, brush-ai-context; injected session control port |
| brush-agent | Tool schema, policy, goal loop, transcript, executor port | brush-ai, brush-ai-context |
| brush-shell adapter | Brush executor, signal ownership, service wiring | all necessary crates |
| brush-interactive | Generic editor event/dispatch hook | existing upstream dependencies only |
| brush-core | Generic cancellation extension if necessary | no AI dependencies |

Use workspace path dependencies pinned to one upstream commit to avoid duplicate incompatible `Shell` types. Keep all new source in new crates or isolated adapter modules. Upstream repo currently uses top-level crate directories, so preserve that layout. `ai-shell` is opt-in; disabled build must not link AI dependencies. Use actual upstream feature names after discovery.

### 3.0 Durable runtime extension

```mermaid
flowchart TD
  UI[Interactive shell / CLI] --> IPC[Authenticated local IPC]
  IPC --> Sup[brush-ai-supervisor]
  Sup --> Task[brush-ai-task planner and scheduler]
  Task --> Store[brush-ai-store SQLite and artifacts]
  Task --> Agent[brush-agent bounded worker loop]
  Agent --> Tools[brush-ai-tools registry and policy]
  Tools --> Proc[brush-ai-process / Brush worker]
  Tools --> Secrets[brush-ai-secrets broker]
  Agent --> Skills[brush-ai-skills and context]
  Agent --> LLM[brush-ai provider]
  Proc --> OS[Owned jobs / isolation boundary]
```

| New crate | Responsibility | Project dependencies |
|---|---|---|
| brush-ai-task | Plan schema, task reducer, scheduler, verification contracts | brush-agent, brush-ai-context |
| brush-ai-store | SQLite transactions, journal, artifact metadata, migrations | shared task/event contract types |
| brush-ai-process | Owned process supervision, PTY, cancellation, isolation adapter | AI-neutral executor contracts |
| brush-ai-secrets | Secret references, masked input, scoped injection | none |
| brush-ai-tools | Tool registry, approval/policy gateway, research and MCP adapters | brush-ai-process, brush-ai-secrets |
| brush-ai-skills | Manifest discovery, trust and bounded content | brush-ai-context |
| brush-ai-supervisor | Local daemon and worker composition root, IPC, leases | task, store, tools, skills, provider, Brush adapter |

Extract shared task/event/tool contracts into a small `brush-ai-types` crate only where needed to prevent cycles. Task depends on ports, not storage implementation; store never invokes agent. Supervisor owns wiring. Prefer downstream distribution with temporary pinned patches; propose generic upstream hooks independently. All durable crates are feature-gated and absent from vanilla build.

### 3.1 Session and concurrency

One session owns selected profile/model, mode, two editor buffers, conversation state, active operation and cancellation source. Shared immutable settings snapshots may be passed to filter invocations; never hold session locks over await, HTTP or tool execution. Shell state has one owner; agent obtains exclusive mutable access only while executing a foreground goal. No concurrent agent actions on the same shell. Detached tasks use independent workers as described below. Pipelines use upstream cloning/subshell semantics. Each operation has a fresh child token; no reuse of cancelled tokens. Do not store raw key in environment snapshot or transcript.

```rust
// Proposed internal contracts; adapt to pinned upstream API.
enum Mode { Shell, Ai }
struct ModelRef { profile: String, model: String }
enum EditorAction { Submit(String), ToggleMode, SelectModel, Cancel }
enum Dispatch { Shell(String), Goal(String), Management(String), Noop }
trait InputRouter { fn route(&self, mode: Mode, action: EditorAction) -> Dispatch; }
```

Session state machine: Idle → Setup/Selecting/RunningGoal/RunningCommand → Idle. RunningGoal substates: Planning, AwaitingApproval, Executing, Observing, AwaitingInput, Cancelling. Only the current operation handles cancellation. Model selection and mode switch are rejected during foreground execution; detached tasks do not block them. AwaitingInput releases execution ownership and stores an explicit continuation; `/reset` discards it.

Detached execution uses a separate Brush worker per task, initialized from explicit cwd, allowlisted environment and approved workspace. Never clone arbitrary functions, aliases, open descriptors or secrets from the interactive shell. Interactive changes are not synchronized into running workers. Task-local cwd and explicit nonsecret state are checkpointed; after restart reconstruct from declared state, not arbitrary shell serialization. Changes to filesystem and host services are real and shared; serialize conflicting task resource claims and communicate that manual shell actions can invalidate assumptions. Export aliases or environment as reviewable files; sourcing into the interactive shell is an explicit user action.

## 4. Configuration and provider layer

Default path `$XDG_CONFIG_HOME/brush/ai.toml` (fallback `~/.config/brush/ai.toml`); use platform directory handling where appropriate. Example:

```toml
schema_version = 1
default_profile = "work"
startup_mode = "shell"

[ui]
toggle_mode = "ctrl-g"
select_model = "ctrl-t"
show_model = true

[profiles.work]
base_url = "https://api.openai.com/v1"
model = "YOUR_MODEL_ID"
credential = { kind = "env", name = "OPENAI_API_KEY" }

[profiles.local]
base_url = "http://127.0.0.1:11434/v1"
model = "YOUR_LOCAL_MODEL"
credential = { kind = "none" }

[limits]
max_steps = 20
max_tool_calls = 30
max_goal_seconds = 300
max_input_bytes = 1048576
max_observation_bytes = 65536
max_instruction_bytes = 32768
request_timeout_seconds = 90
```

Precedence per field: explicit invocation override → session override → documented `BRUSH_AI_*` env override → chosen profile/file → defaults. Effective endpoint and credential must be validated together; changing destination must not forward old credentials. `BRUSH_AI_PROFILE`, `BRUSH_AI_MODEL`, `BRUSH_AI_BASE_URL` supported; key environment reference explicitly configured. File permissions owner-only (0600 on Unix), atomic replace, versioned schema; invalid config does not prevent SHELL startup. Keyring adapter may fall back to session-only or env reference, not plaintext persistence. Prevent secrets in Debug formatting, errors, request logs, telemetry and child-process environment where possible; inherited environment credentials remain a limitation of env-based auth. Do not enable HTTP redirects by default; enforce TLS validation.

### 4.1 LLM interface

```rust
#[async_trait]
trait LlmClient: Send + Sync {
    async fn list_models(&self, cancel: &CancellationToken)
        -> Result<Vec<ModelInfo>, LlmError>;
    async fn complete(&self, req: CompletionRequest, cancel: &CancellationToken)
        -> Result<CompletionResponse, LlmError>;
    async fn stream(&self, req: CompletionRequest, cancel: CancellationToken)
        -> Result<CompletionStream, LlmError>;
}
```

Request includes immutable model, role-tagged messages, optional tool schemas, optional temperature and output limit. Response includes assistant content, tool calls with IDs, finish reason, usage when returned. Stream events: text delta, tool delta, usage, finish; assemble complete tool arguments before validation. HTTP endpoints `/models` and `/chat/completions`; use SSE for streaming, handle split frames, `[DONE]`, malformed events, disconnects and provider-specific missing fields. Use reqwest, serde, tokio-util, async-trait (or equivalent validated against workspace versions). Keep transport mockable. No automatic fallback to different model or destination. Retry transient errors before any response/tool effect only, bounded (two retries, backoff with jitter and Retry-After); cancellation interrupts backoff. No retries for invalid credentials, malformed request or partial stream. Timeout and max response size enforced independently. Treat unknown capabilities as unknown; some models reject temperature/tool parameters, so omit optional unsupported settings. Provider errors map to stable categories (Auth, RateLimit, Timeout, Unsupported, Protocol, Transport, Cancelled, LimitExceeded).

## 5. AI pipe builtin

```text
ai [--model ID] [--profile NAME] [--temperature N] [--stream]
   [--agents-md] [--context N] [--max-input-bytes N] [--] PROMPT
```

Read stdin to bounded UTF-8 input; if stdin is a terminal, do not block waiting for input: send prompt only (explicit redirected stdin or pipe reads until EOF). Reject invalid UTF-8 and oversized input before request, no silent truncation. Input is untrusted data, separated from user instruction; no tools exposed. Default no shell history or instruction files; `--agents-md` opts in (4 KiB cap), `--context N` opts in to bounded, redacted recent shell commands. Clearly document that pipe content is sent to configured provider. Plain stdout only model text, no decorations; errors/status to stderr. Do not add a newline or strip code fences implicitly. Non-streaming produces no stdout on provider failure; streaming can yield partial output then nonzero status. Broken pipe stops request and follows upstream SIGPIPE conventions. Support cancellation during stdin read, network, streaming and stdout write; investigate interruptible IO in M1. Noninteractive missing configuration fails with actionable stderr, never prompts.

Exit status proposal: 0 success, 1 provider/runtime failure, 2 invalid usage/config, 130 interrupted; broken pipe follows upstream behavior. `pipefail`, substitutions and redirects retain Brush semantics. Explicit model override does not persist. No agent or policy execution in filter. Example:

```bash
journalctl -n 100 | ai 'Summarize the errors'
git diff | ai --stream 'Review this patch' > review.txt
ai -- 'Explain what a process group is'
```

## 6. Agent design

### 6.1 Execution loop

1. Capture goal and model/profile snapshot, operation token and budgets.
2. Collect minimal cwd, last exit status, explicitly permitted context and resolved project instructions.
3. Ask model for response or typed tool call; validate schema, call ID and bounds.
4. Resolve action against actual shell cwd; calculate effects and policy decision.
5. For approval, display exact action, cwd, effects, destination and scope; deny/approve once/abort. Revalidate at execution time; approval is bound to action digest and cwd, not a broad wildcard.
6. Execute through injected executor, collect bounded stdout/stderr/status/duration/cwd changes. Sequential calls only; each independently checked. No model-supplied policy result accepted.
7. Append structured observation, refresh context on cwd change and instruction invalidation, repeat until completion, clarification, cancellation, error or budget exhaustion.
8. Return concise summary of actions and partial effects; never imply rollback. Preserve shell state changes that actually occurred.

```rust
enum ToolAction {
    ListDir { path: PathBuf },
    ReadFile { path: PathBuf, max_bytes: usize },
    Search { root: PathBuf, pattern: String },
    ChangeDir { path: PathBuf },
    Execute { program: String, args: Vec<String> },
    ExecuteShell { source: String },
    AskUser { question: String },
}
#[async_trait]
trait CommandExecutor {
    async fn execute(&mut self, action: ApprovedAction, cancel: &CancellationToken)
        -> Result<Observation, ExecutionError>;
    fn context(&self) -> ShellContext;
}
enum AgentOutcome {
    Complete { summary: String }, NeedsInput { question: String },
    Cancelled { completed_steps: usize }, Blocked { reason: String },
    BudgetExceeded, Failed { reason: String },
}
```

Typed actions do not eliminate injection: `ExecuteShell` is arbitrary code; `Execute` uses literal argument passing or a rigorously tested shell quoting adapter. Never concatenate untrusted arguments into shell source. Shell functions, aliases, PATH replacement, interpreters and command substitutions undermine effect classification. Generic execution requires approval even when command name looks read-only. Interactive-release dedicated tools may auto-approve scoped read-only operations; generic commands always require confirmation. Direct file tools use canonical path checks, regular-file validation and bounded reads; reject symlink escapes, special files, device paths and sensitive files. Path checks are not a security sandbox and race conditions remain without OS isolation.

Agent execution uses the same logical Brush shell rather than launching a new Bash process per step. Typed ChangeDir persists cwd; command substitutions/pipelines follow upstream scoping. Tool output captured through bounded draining sinks (continue draining after retention limit, mark truncation). Noninteractive agent tools default to closed stdin, no PTY-dependent editors or interactive programs; explicit user shell escape remains available. Reject agent-generated background jobs in interactive goals, including detectable shell constructs; arbitrary commands may still spawn processes. Expose actual exit status rather than interpreting stderr as failure.

### 6.2 Policy matrix

| Effect | Default |
|---|---|
| Dedicated read/list/search within approved project | Auto, excluding secret paths and special files |
| Read outside approved scope | Ask; sensitive credential paths blocked |
| Generic external command / shell source / unknown effect | Ask every time |
| Local write | Ask, even within cwd |
| Delete/destructive operation | Explicit confirmation; high-risk system targets blocked |
| Network or external upload | Ask with destination and data scope where known |
| Privileged execution | Block in interactive release; durable release permits narrowly scoped elevation through an explicit broker |
| Instruction-file modification | Block direct agent tools; reject identifiable shell attempts |

Policy checks cannot guarantee arbitrary approved shell code obeys these rules; shell code may hide effects. Do not advertise prevention of all destructive behavior or network access. Durable release: OS isolation, least privilege, enforceable filesystem/network constraints. Trusted user commands in SHELL mode are not subject to agent policy. Model output, tool output and project instructions are untrusted; none can approve a tool or change policy. Avoid automatic environment dumps. User must explicitly opt in to forwarding recent history; exclude known secret patterns and sensitive files, noting redaction is best-effort. No raw transcripts on disk by default; durable tasks store a minimal redacted structured journal and bounded evidence under explicit task retention policy. Local diagnostic log opt-in, metadata only, restrictive permissions.

### 6.3 Budgets and conversation

Defaults from config: 20 planning turns, 30 tool calls, 300s active goal wall-clock (including approval unless explicitly paused), 64 KiB retained observation per call, bounded aggregate transcript and output tokens (adapter-configurable, conservative fallback). Count every attempted model call including retries against a separate request cap (default 40). Preserve system constraints, goal, latest observations and tool-call/result pairs when trimming; never truncate JSON arguments. On interactive exhaustion return partial summary, no auto-resume. Durable tasks checkpoint and pause for budget renewal; see section 14. Follow-up goals within a session may reuse bounded conversation only for same profile/model and project scope; ask before transferring conversation to another endpoint; default reset on profile change. `/reset` clears transcript. No invented token cost when provider does not supply usage.

## 7. Project instruction resolution

Pure filesystem resolver in `brush-ai-context`, shared by agent and filter, with injectable filesystem for tests. Use `shell.cwd()`, not process cwd. Determine trusted project boundary: nearest enclosing Git root (recognize worktree .git file) or explicit configured workspace; otherwise current directory is scope. Optional user-wide instruction file loaded first. Do not automatically scan from filesystem root or HOME (change from original draft to avoid unrelated/untrusted ancestors).

At each directory root→cwd, choose nonempty `AGENTS.override.md` instead of `AGENTS.md` when present; `BRUSH.md` is supplemental and lower priority than either, loaded first at that level. More specific directories take precedence. This resolves contradictory precedence rules in the source draft. Treat unreadable or oversized files explicitly, report source and truncation. Allocate 32 KiB total, reserve closest-file content first then render root→cwd, truncate at valid UTF-8 boundaries. Reject special files/symlinks outside scope. Include path, kind, digest, bytes and truncation in result. Refresh after cwd changes and on new goal; within same cwd revalidate metadata each step (or invalidate on known writes), no indefinite stale cache. No directory scan beyond trusted boundary; prompt for trust on scope changes. Project files are advisory, below hard policy and explicit user intent, not system instructions. `/context` displays locally what would be sent. A file cannot grant permissions or request secret exfiltration.

## 8. Cancellation and upstream integration

The draft proposes `ExecutionParameters` token and child wait selection. Exact hook names and coverage MUST be verified on pinned commit; adding a token alone does not interrupt blocked builtins, pipe IO or foreground descendants.

- Use existing job control/signal handling wherever possible; centralize ownership and avoid duplicate SIGINT handlers.
- Fresh token per foreground AI operation, propagate through HTTP, approval UI, resolver, executor, stdin/stdout and child waits. On Ctrl+C stop scheduling actions immediately; return control after cleanup.
- For owned foreground jobs, integrate with upstream process-group lifecycle: request SIGINT, allow configurable short grace (default 150ms), then TERM/KILL if owned and still running; reap children and restore terminal foreground group. Never signal unrelated or background jobs. Preserve upstream Ctrl+Z, traps and job semantics for manual commands.
- Cancellation outcome 130 for filter; agent reports partial effects and distinguishes cancellation from failure. Network cancellation stops local consumption, not necessarily provider computation. Escaped descendants and uninterruptible kernel IO cannot be guaranteed to stop.
- Target p95 under 200ms for cooperative operations and ordinary owned child cancellation on test host; separate bounded cleanup target 2s for responsive processes. Do not promise every builtin or process stops within 200ms. If state cannot safely be recovered, report failure and do not start a concurrent shell action.

Upstream patch strategy: inspect custom builtin registration, execution parameters/IO, process launching, interactive editor event loop and signal ownership; prefer existing extension interfaces. Keep generic changes upstreamable and AI-free. Original ≤200 LOC/≤6 files is an aspiration, not a correctness constraint; workspace manifest, tests, lockfile and UI integration make exact counts uncertain. Maintain FORK.md with patch rationale, upstream SHA, diff stats, tests and upstream PR links. Never fake an API signature or rely on published crate version matching a patched core.

## 9. Repository and delivery

```text
brush+ai/
  Cargo.toml / Cargo.lock
  FORK.md / README.md
  brush-core/                 # generic changes if needed
  brush-interactive/          # editor extension if needed
  brush-shell/                # composition root + adapters
  brush-ai/                   # config, credentials, client, catalog
  brush-ai-context/           # resolver, context limits
  brush-ai-session/           # onboarding, modes, model selection
  brush-ai-pipe/              # filter, management adapter
  brush-agent/                # agent, tools, policy, executor port
  brush-ai-task/              # plan, scheduler, lifecycle
  brush-ai-store/             # durable state and artifacts
  brush-ai-process/           # supervised jobs and PTY
  brush-ai-secrets/           # operational secret broker
  brush-ai-tools/             # registry and external adapters
  brush-ai-skills/            # reusable procedure discovery
  brush-ai-supervisor/        # independent local service
  brush-ai-types/             # shared contracts if needed
  docs/                       # spec, config reference, threat model, ADRs
  tests/                      # integration/PTY fixtures in appropriate crates
```

Build vanilla using upstream defaults; AI build `cargo build -p brush-shell --features ai-shell` after feature wired. Distribute as distinct binary/package `brush-ai` initially (working name) to avoid replacing installed Brush; retain script compatibility and document shell registration. Packaging must verify actual binary naming in M0. No automatic change to user's login shell. Follow upstream MIT license and attribution, lock dependencies, produce checksums and release notes.

## 10. Implementation roadmap — dependency-ordered work packages

Each milestone ends in a reviewable PR, green CI, updated FORK.md and demonstrable acceptance tests. Estimates are intentionally omitted until M0 establishes actual integration complexity. Do not start agent execution before policy and cancellation contracts are tested.

### M0 — Establish upstream baseline and technical spikes

- [ ] Fork https://github.com/reubeno/brush; configure upstream remote; select exact release and SHA, record compiler/toolchain and upstream feature matrix.
- [ ] Run upstream build, unit, compatibility and PTY suites; capture known failures, binary sizes, startup and command latency baseline.
- [ ] Locate actual custom builtin registration API; implement a throwaway echo filter using stdin/stdout to validate pipeline execution and cancellation feasibility.
- [ ] Trace foreground command execution, process groups, builtin IO, signal ownership, shell state and interactive editor hooks. Test how Ctrl+G/Ctrl+T can dispatch without submitting editor text.
- [ ] Prototype literal argv execution, same-shell cwd changes, capture of bounded output, custom prompt decoration with PS1 and an existing prompt integration.
- [ ] Write ADRs for verified hook signatures, unsupported platform features and required patch points. Confirm whether a generic cancellation hook is already upstream. Spike isolated worker creation, durable task ports, process ownership across UI disconnect, IPC and platform containment; define task/event IDs and execution ownership before M1.

**Gate:** reproducible pinned baseline and executable spikes; no reliance on speculative API names. Update this spec with exact file paths and signatures before integration PRs.

### M1 — Generic cancellation and executor foundations

- [ ] Define operation token ownership and result mapping; integrate existing job control instead of replacing it.
- [ ] Add/extend AI-neutral execution cancellation API only where needed.
- [ ] Implement owned process-group cancellation and reaping; restore terminal ownership; exercise blocked IO and builtin paths.
- [ ] Build executor adapter with same-shell cwd, exact arguments, bounded stdout/stderr sinks and exit status; no model yet.
- [ ] Add cancellation regression tests for child, pipeline, foreground descendants, blocking read, shell builtins, normal completion and repeated Ctrl+C; document unsupported paths.

**Gate:** upstream suite unchanged; cancellation benchmarks meet scoped target; no live owned child after successful cleanup; background jobs unaffected. Submit independently reviewable upstream PR where practical.

### M2 — Provider and configuration crate

- [ ] Create brush-ai crate; implement versioned configuration, precedence, URL validation and credential references; fake keyring for tests.
- [ ] Implement list_models, complete and streaming with bounded parsing, retry, timeout and cancellation.
- [ ] Add profile/model selection state and capability representation; use deterministic local stub with configurable HTTP/SSE responses.
- [ ] Add redaction tests, destination-change tests, error mapping and usage parsing.

**Gate:** provider tests work offline; no credentials in serialized config or error output; stream cancellation and failure cases verified.

### M3 — AI pipe alpha

- [ ] Register builtin through verified extension point; expose flags and management help; configure via TOML/env without onboarding initially.
- [ ] Implement terminal-vs-pipe input detection, bounded reads, UTF-8 validation, output streaming, exit statuses and cancellation.
- [ ] Test explicit filter in pipelines, redirects, subshells, scripts, command substitutions, pipefail and broken downstream pipe.
- [ ] Verify `--no-ai` and vanilla build do not register the builtin; no accidental model calls for ordinary commands.

**Gate:** `printf 'hello' | ai 'uppercase'` returns stub output exactly; filter is independently releasable. Context options become available in M6; until then reject them explicitly, not silently.

### M4 — Interactive modes and prompt

- [ ] Create brush-ai-session with deterministic reducer and mock agent dispatch.
- [ ] Integrate generic editor event adapter, configurable Ctrl+G/Ctrl+T, separate draft buffers, mode transitions and shell escape.
- [ ] Implement safe prompt decoration, profile/model state and fallback commands; preserve upstream prompt behavior, completion, history and multiline mode.
- [ ] Test PTY keyboard sequences, terminal resizing, custom PS1, prompt hooks, history separation and cancellation while idle.

**Gate:** full deterministic switching without network calls; plain commands behave like pinned upstream; visible active model accurately reflects next request. Agent dispatch remains disabled with explicit message until M7.

### M5 — Onboarding and model management

- [ ] Add transactional onboarding wizard, masked input and explicit endpoint trust confirmation.
- [ ] Build searchable model picker and manual entry; implement discovery refresh, capability probes and profile persistence.
- [ ] Wire profile/model selection to prompt, filter settings and future agent snapshots.
- [ ] Exercise errors (401/403/429/404, malformed JSON, timeout, empty catalog), credential storage failure, cancellation, offline profile and existing profile preservation.

**Gate:** fresh installation can configure local or remote endpoint without editing files; pipe works immediately; Ctrl+T selects next model; no secret exposure in terminal/history/logs.

### M6 — Project context and policy primitives

- [ ] Create brush-ai-context resolver and fixtures; define trust boundary, precedence, truncation, refresh and diagnostics.
- [ ] Implement structured context with bounded data and explicit history opt-in; integrate pipe context options.
- [ ] Implement ToolAction schemas, policy decision types, ApprovedAction construction restricted to policy/approval path; validate paths and argument bounds.
- [ ] Add bypass tests for traversal, symlinks, special files, shell expansion, aliases, opaque commands and malicious instruction content.

**Gate:** deterministic resolver tests, denied actions never reach executor, closest instructions survive truncation, no environment dump; arbitrary commands cannot auto-approve.

### M7 — Agent loop and approvals

- [ ] Build bounded state machine against fake client/executor; implement schema validation, tool call/result pairing, usage, budget checks and terminal outcomes.
- [ ] Implement direct read/list/search and cwd tools, then generic execution adapters behind approval.
- [ ] Integrate approval UI and clarification flow; capture approved digest, revalidate, execute sequentially and append observations.
- [ ] Integrate prompt builder, context refresh and transcript trimming; enable actual agent dispatch in session.
- [ ] Add replay tests for three-step goal, rejected/denied call, invalid JSON, repeated tool calls, provider error after tool effect, cwd changes, cancellation at every state and exhausted budget.

**Gate:** deterministic end-to-end agent goal via local stub; explicit approval gates proven by executor spy; prompt remains usable after cancellation and provider errors.

### M8 — Hardening and release

- [ ] Run upstream compatibility suite in AI-disabled and AI-enabled builds; test Bash scripts, traps, job control, aliases and shell functions.
- [ ] Run Linux/macOS PTY tests with actual interactive binary; optional live-provider smoke tests manually/opt-in using restricted test credentials, never in standard CI.
- [ ] Benchmark startup, command dispatch, memory, size, cancellation and streaming; document baseline versus AI variant.
- [ ] Review threat model, dependencies, licenses, transport defaults and profile migration; verify package/installation names.
- [ ] Publish README quickstart, config schema, provider compatibility table, command reference, troubleshooting, FORK.md and known limitations.

**Gate:** R01–R10 traced to tests; no critical open compatibility/security defects; release signed/checksummed as supported by upstream tooling. Publish alpha earlier at M3, interactive preview at M5, agent beta at M7, interactive release after M8; durable release after M17.

### M9 — Plan and task lifecycle

- [ ] Define shared IDs, versioned plan DAG, typed postconditions, resource claims, reducer and task/executor ports in M0 design; implement now.
- [ ] Validate acyclic dependencies, bounds, scopes, risk declarations and plan revision transitions; implement manual and model-proposed plans.
- [ ] Execute one ready node at a time through the existing bounded agent loop; separate task and node budgets.
- [ ] Implement plan review, questions, replanning and approval invalidation against in-memory store.

**Gate:** deterministic multi-node fixture with a failure, a question and a revised plan; no dependent node starts before verified prerequisites.

### M10 — Durable state and recovery

- [ ] Implement SQLite schema, migrations, atomic event/state transactions, artifact store, leases and fault injection.
- [ ] Persist intent before effect, observations after effect; classify unknown outcomes and reconcile on restart.
- [ ] Implement state snapshots, context compaction and redacted report inputs; test retention and backup.

**Gate:** kill worker at every commit/effect boundary; no blind duplicate effect; state and journal remain consistent.

### M11 — Process supervision and PTY

- [ ] Implement owned process handles, bounded log drains, heartbeat/progress, noninteractive and PTY modes, attach/detach.
- [ ] Implement explicit input requests, terminal sanitization, cancellation escalation and platform adapters.
- [ ] Test long silent jobs, floods, interactive fixture, lost worker, process identity reuse and descendants.

**Gate:** hour-scale simulated job without model polling, terminal disconnect and cancellation tests; unresolved process state is surfaced.

### M12 — Secret broker, grants and isolation

- [ ] Implement secret handles, masked input, ephemeral injection, destination binding, expiry and revocation.
- [ ] Implement plan/action approval records and exact or enforceable scoped grants; add narrow privilege broker adapter.
- [ ] Prototype OS isolation on Linux, test filesystem/network/process boundaries; unsupported platforms fall back to per-action review.

**Gate:** canary secret absent from model/journal/argv; malicious output cannot grant authority; unattended grants fail closed when enforcement unavailable.

### M13 — Skills and reusable procedures

- [ ] Implement bounded manifest discovery, explicit trust, version/digest pinning and selective loading.
- [ ] Add generic provisioning and migration fixture skills, checks, scripts and report templates; no auto-execution on discovery.

**Gate:** reproducible skill selection; modified/untrusted scripts require review; skills cannot override policy.

### M14 — External tools and research

- [ ] Implement registry with typed schemas, capability and risk metadata, timeouts and cancellation.
- [ ] Add bounded web/document retrieval adapter and MCP client with explicit server trust; gate outbound transfers.
- [ ] Record sources, retrieval time and content digest; test malicious documents, schema changes and disconnected servers.

**Gate:** deterministic local research/MCP stubs; no external tool bypasses approval gateway.

### M15 — Supervisor and task UI

- [ ] Implement per-user service, authenticated local IPC, worker ownership, lease fencing, task commands and attachment UI.
- [ ] Support disconnect, restart/reboot reconciliation, explicit auto-start opt-in, resource locks and single-worker-per-task.
- [ ] Test concurrent tasks and independent interactive shell, pending secret/input prompts and model/profile pinning.

**Gate:** task survives UI exit; service restart resumes only safe nodes; no interactive state mutation or duplicate ownership.

### M16 — Verification and reporting

- [ ] Implement deterministic verifier registry, evidence references, failure classification, bounded retry and compensation proposals.
- [ ] Generate Markdown/JSON report, decision log, artifact manifest and operational runbook; distinguish observed facts from model explanations.
- [ ] Add independent final goal checks and explicit user acceptance for manual conditions.

**Gate:** zero-exit but wrong-result fixture fails verification; report traces all changes to actual events, with unresolved effects disclosed.

### M17 — Durable release hardening

- [ ] Run generic end-to-end provisioning, migration and troubleshooting scenarios in disposable environments; inject network loss, reboot, invalid credentials and partial effects.
- [ ] Review isolation, secret leakage, IPC, dependencies, storage recovery, cancellation and retention; document platform limitations.
- [ ] Publish durable release only after R11–R18 gates pass; retain interactive release independently.

**Gate:** crash/reboot recovery, safe resume, scoped grants, secure human input, verification and report tests green; no critical unresolved security/compatibility defects.

## 11. Test matrix and release acceptance

| Test ID | Requirements | Scenario / expected result |
|---|---|---|
| T01 | R01,R09 | Vanilla and AI-enabled ordinary shell commands match pinned upstream status, stdout, stderr and effects; provider spy sees zero calls. |
| T02 | R02,R04 | PTY toggles modes and picker; buffers/cursor/cwd preserved; no transitions during continuation/foreground jobs. |
| T03 | R03,R10 | Onboarding cancel/fail retains prior config; masked keys absent from transcript; no project context in probes. |
| T04 | R03,R04 | Model discovery unavailable → manual input; pipe-only model cannot run agent; explicit refresh and capability changes handled. |
| T05 | R05 | Real pipeline and redirect with stub; exact stdout; stderr on error; limits, invalid UTF-8 and broken pipe handled. |
| T06 | R06 | Three-tool replay; tool result IDs, approval binding and sequential state changes correct. |
| T07 | R06,R10 | Prompt injection in file/output cannot approve action; unknown command requires approval; blocked credential read never executes. |
| T08 | R07 | Nested instruction precedence, cwd changes, modified file, root boundary, symlink escape, UTF-8 truncation and closest-first budget. |
| T09 | R08 | Cancel network read, backoff, streaming, approval, shell child and pipeline; repeat new request with fresh token. |
| T10 | R08,R01 | Foreground terminal restored and unrelated background job survives; upstream manual Ctrl+C/Ctrl+Z behavior preserved. |
| T11 | R04,R10 | Model override scoped to invocation; profile switch cannot transfer secret or transcript to new origin silently. |
| T12 | R06 | Step/tool/request/time limits stop execution; partial effects reported; no hidden retry after tool execution. |
| T13 | R09 | Feature-disabled dependency graph excludes AI crates; pinned upstream baseline green; patch manifest current. |
| T14 | R11,R17 | Crash before/after effect and before/after commit; reconcile unknown outcome without duplicate mutation. |
| T15 | R12,R18 | Disconnect UI, restart supervisor, attach again; unrelated shell state and jobs unaffected. |
| T16 | R13 | Canary secret absent from model payloads, logs, history and argv; wrong destination rejected. |
| T17 | R14,R18 | Revoked/stale grants and changed plan denied; isolation escape fixtures fail closed for unattended actions. |
| T18 | R15 | Successful exit with failed postcondition cannot complete; report links evidence and unknown effects. |
| T19 | R16 | Untrusted skill/MCP output cannot execute or approve; schema drift requires re-review. |
| T20 | R11,R12 | Reboot, hung process, expired lease, PID reuse, resource conflict and unresolved job recovery. |
| T21 | R17 | Compaction retains decisions, constraints, tool pairs, pending input and evidence references. |
| T22 | R11–R18 | Disposable multi-stage installation with download, human secret, failure recovery, aliases and report. |

Use unit tests for reducers, policy, config, resolver, schema and parser; mock HTTP and executor integration tests for protocol/agent behavior; PTY subprocess tests for editor/job control; full upstream compatibility suite for regressions. Coverage target ≥70% line coverage of new crates, plus branch tests for all approval, failure and cancellation paths. Never replace safety tests with a coverage percentage. CI uses pinned upstream tooling (`cargo xtask` if present at chosen SHA), fmt, clippy, dependency audit, locked builds, Linux/macOS matrix. Tests never require a paid API key.

Performance gates: zero implicit HTTP requests on ordinary shell path; target <5ms p95 additional interactive dispatch latency and <10% startup overhead versus baseline on same host, warm/cold measured separately. Track original <3MB binary-size delta as aspirational, not guaranteed (TLS/HTTP/keyring dependencies may exceed it). Report cancellation distribution and cleanup separately. Do not claim byte-identical binaries; test behavioral equivalence.

## 12. Risks, decisions and open items

| Risk | Mitigation / decision |
|---|---|
| Upstream API drift | Pin exact SHA, isolate adapters, upstream generic hooks, test periodic rebases. |
| Terminal key conflicts | Configurable mappings, idle-only routing, explicit slash/management alternatives. |
| Provider compatibility variance | Capability probes, manual ID, no forced vendor assumptions, adapter tests. |
| Secret leakage | Keyring/session credentials, origin binding, minimal context, explicit transmission, redaction. |
| Arbitrary shell effects | Confirm every generic command, typed direct tools, document lack of sandbox. |
| Cancellation races | Single ownership, fresh tokens, reap/restore terminal, no guaranteed universal interrupt latency. |
| Project instructions conflict | Defined precedence, nearest content budget, trusted boundaries, advisory only. |
| Context pressure and costs | Bounded data/requests/time, no hidden classification, explicit usage. |

### ADRs proposed by this revision

- ADR-001: explicit Shell/AI modes instead of heuristic + LLM intent routing.
- ADR-002: shell default, explicit AI builtin still usable; hard `--no-ai` disables it.
- ADR-003: provider profiles, per-session selection, model displayed in AI prompt.
- ADR-004: split resolver and session logic into independent crates to avoid coupling and dependency cycles.
- ADR-005: scoped trusted project root rather than automatic ancestor traversal from HOME/root; BRUSH.md supplemental lower priority.
- ADR-006: conservative approval policy; no auto-approval of arbitrary command strings or writes.
- ADR-007: cancellation latency target scoped to supported operations; use upstream job control and validate exact integration hooks.
- ADR-008: Linux/macOS v1, OpenAI-compatible Chat Completions only; no universal provider claim.

- ADR-009: separate foreground goals from explicit durable tasks; task workers own independent shell state.
- ADR-010: SQLite plus artifact store, transactional journal and reconciliation; no claim of exactly-once external effects.
- ADR-011: sequential DAG scheduling per task initially; independent task concurrency only with resource claims.
- ADR-012: approvals are authority records, not model instructions; enforce unattended grants or require action-level confirmation.
- ADR-013: local per-user supervisor, Linux-first durable execution; macOS interactive support retained.
- ADR-014: generic skills and typed verification; no domain-specific behavior in core.

### Open implementation decisions (M0 blockers)

Exact Brush release/SHA and custom builtin/IO/interactive APIs; terminal key conflicts on pinned reedline version; executor literal argv and process-group capabilities; cancellation coverage of blocking builtins; keyring backend choice and packaging; final product/binary name. These are not verified implementation facts. No source code was compiled or modified in producing this specification. Resolve them with the spikes in M0 before freezing API-level design.

## 13. References and source basis

- Version 1.0 of this specification and subsequent user-approved expansion to general durable operational tasks.
- Original user-provided `idea-architecture-design.txt` — basis for goals, architecture, pipe, agent, cancellation and instructions.
- [Brush upstream repository](https://github.com/reubeno/brush) — project organization and documented extension/compatibility goals.
- [Brush workspace manifest](https://github.com/reubeno/brush/blob/main/Cargo.toml) — top-level crate layout (main can change).
- [Brush release notes](https://brush.sh/releases/) — release selection reference.
- [Brush 0.5.0 package documentation](https://docs.rs/crate/brush/0.5.0) — candidate baseline, not an asserted exact commit.
- [OpenAI API: List models](https://platform.openai.com/docs/api-reference/models/list) and [Chat Completions](https://platform.openai.com/docs/api-reference/chat/create) — protocol implementation references; provider-specific compatibility must be tested.
- [AGENTS.md](https://agents.md/) — convention reference; precedence and trust rules in this document are brush+ai-specific.


## 14. Durable execution — normative subsystem contracts

### 14.1 Planning and scheduling

A task is a user-authorized goal with explicit success criteria, workspace, profile/model snapshot, budget and plan revision. A plan contains a DAG of nodes; each node declares objective, dependencies, expected effects, resource claims, preconditions, postconditions, timeout, retry classification, required input and optional compensation. Model proposals are untrusted JSON validated by deterministic code; node descriptions cannot grant permissions. Plan approval accepts direction, not arbitrary future commands. Persist every revision and diff; changes to scope, effects, destination or verification invalidate affected grants and require review. Completed nodes remain immutable evidence; revised nodes reference superseded IDs. Initially schedule sequentially per task, with bounded parallelism across disjoint tasks only. Unknown resource claims require exclusive workspace/host lock or human review.

```rust
struct Plan { task_id: TaskId, revision: u64, nodes: Vec<PlanNode> }
struct PlanNode {
    id: NodeId, depends_on: Vec<NodeId>, objective: String,
    effects: Vec<Effect>, resources: Vec<ResourceClaim>,
    preconditions: Vec<Check>, postconditions: Vec<Check>,
    retry: RetryClass, timeout: Duration,
}
enum RetryClass { ReadOnly, VerifiedIdempotent, ReconcileOnly }
enum TaskState { Draft, Planning, AwaitingApproval, Ready, Running,
    AwaitingInput, Pausing, Paused, Cancelling, Recovering,
    NeedsReview, Completed, Failed, Cancelled }
enum NodeState { Pending, Ready, Running, AwaitingInput, Verifying,
    Succeeded, Failed, UnknownOutcome, Skipped, Cancelled }
```

Contracts are conceptual Rust, not compilable declarations. Pure reducer accepts state plus validated event and returns new state or transition error. Terminal task states immutable; retry creates an explicit new attempt or derived task. A task completes only if all required nodes and final checks pass. Optional skipped nodes must have approved rationale. Human acceptance is a typed recorded check, not fabricated evidence. Pause means stop scheduling new actions at safe boundaries; it does not SIGSTOP arbitrary processes. Show active noninterruptible work while Pausing. Cancel is best effort, may leave partial effects, and cannot imply rollback.

### 14.2 Persistence and recovery

Use local SQLite (WAL on supported local filesystem, foreign keys, transactional migrations, durable sync settings) under `$XDG_STATE_HOME/brush-ai` or platform equivalent, owner-only directory. Tables: tasks, plans, nodes, attempts, events, approvals, pending_inputs, leases, artifacts, resource_claims, usage. IDs are opaque; monotonic event sequence per task, timestamps UTC, schema version. Store task/model/profile IDs, endpoint identity (not credential), plan revision, budgets, redacted action/observation, verifier results, decision provenance, artifact hashes and process identity. State projection and event append commit together. Artifacts use atomic rename with fsync where supported; reconcile orphan files/missing references on startup. No raw secrets; bounded evidence, configurable retention, explicit export/delete, backup and migration tests. Local journal is auditable but not tamper-proof against host owner.

Before executing an effect, commit attempt intent with unique attempt ID and exact action digest. After effect, commit observed result, then verify postconditions. A crash between those commits means UnknownOutcome; database transactions cannot make external effects atomic. On startup acquire fenced lease, inspect process identity and external state, verify postconditions, then mark success, resume monitoring, safely retry verified idempotent work, or require human review. Never automatically repeat a destructive or unknown-effect action. Lease expiry alone does not prove old worker stopped; establish exclusive ownership and reconcile before new execution. Use process identity beyond PID (boot ID/start time or platform equivalent). On reboot, no old process attachment; recover logical state from journal and observed host. Compensation is a new approved action with its own checks, not automatic rollback. Snapshot/backup where appropriate before irreversible steps; do not promise universal reversal.

### 14.3 Process and supervisor contracts

Per-user local supervisor runs separately from UI; start explicitly, optionally register user service (Linux systemd user unit where available). Unix socket owner permissions plus peer identity verification; versioned IPC, bounded frames, request IDs, authorization per task; no TCP listener by default. Authenticate all task mutations; logs are read-only subscriptions. Supervisor restart may lose worker handles; reconcile rather than assume process survival. Reboot startup is opt-in and does not imply unconditional task continuation. No root daemon. Worker receives allowlisted environment, workspace, model reference, resource limits and cancellation channel. Credentials are reacquired through broker after restart, never copied from journal.

```rust
trait ProcessPort {
    async fn start(&self, action: ApprovedAction) -> Result<JobHandle, ProcessError>;
    async fn observe(&self, job: JobHandle) -> Result<JobStatus, ProcessError>;
    async fn input(&self, job: JobHandle, input: ApprovedInput) -> Result<(), ProcessError>;
    async fn cancel(&self, job: JobHandle) -> Result<CleanupStatus, ProcessError>;
}
```

Prefer native unattended installer interfaces, response files or structured APIs over terminal automation. PTY is explicit capability: allocate isolated terminal, drain bounded output, sanitize control sequences for model/UI, monitor exit, progress and inactivity separately. Never infer completion from text alone. Input must bind to job and pending request; prompt matching is advisory, never send a secret merely because output resembles a password prompt. User can take over PTY, temporarily suspend agent writes, and return control. Long jobs use event-driven observation and bounded polling without LLM calls every tick. Use separate timeouts for launch, inactivity, wall clock and cancellation; silence may be legitimate. Ownership, reaping and cleanup follow section 8; detached descendants require platform containment or unresolved status. Resource quotas and maximum log sizes prevent unbounded disk/memory usage.

### 14.4 Secrets, approvals and isolation

Separate provider credentials from operational secrets. Secret broker returns opaque handles, not raw strings to model. Request includes purpose, expected consumer, job/task, destination, injection mechanism and expiry. User supplies masked input via trusted UI or configured keyring. Prefer stdin, dedicated fd, supported credential store or restricted temporary response file; avoid argv and inherited environment. If tool only accepts less secure mechanism, disclose and require explicit consent or block. Secret-bearing output is quarantined from model by default; known-value redaction is defense in depth, not a guarantee against encoded/derived leakage. Remove temp material promptly, avoid core dumps where supported, do not claim perfect erasure. Secret handles are invalid after expiry/revocation; session-only secrets must be requested again after restart. License keys and sensitive documents follow the same broker contract.

Approval record binds user identity, task/node/attempt, plan revision, action digest or narrow capability grant, executable identity, workspace, destinations, effect limits, expiry and policy version. Revalidate at dispatch, including changed filesystem/executable identity where practical. One-time grants consumed atomically before dispatch. Plan approval alone never authorizes opaque shell code. Direct typed operations may receive constrained grants; arbitrary shell code needs explicit per-action approval unless executed under a verified isolation profile enforcing granted effects. OS filesystem, network, process and privilege controls must be tested, not inferred from syntax. Linux-first candidate: namespaces/landlock or equivalent isolation, cgroups for owned job/resource tracking, network restrictions; feasibility depends on host permissions and kernel. On unsupported platforms or failed setup, disable broad unattended grants. Elevation is separate, narrowly scoped and explicitly authorized; no blanket sudo, no stored sudo passwords, no agent editing policy. A privileged action may be delegated to user or a configured helper with allowlisted operations. Revocation prevents new dispatch; active effects require safe cancellation/reconciliation. Manual shell remains outside agent policy. Model, instructions, skill scripts, MCP tools and tool output cannot alter policy.

### 14.5 Tools, research and skills

Registry exposes typed descriptors: stable ID/version, input/output schema, effect classification, required permissions, secret handling, timeout/cancel capability, implementation identity. All dispatch through same validation/approval gateway; adapters cannot self-approve. Initial tools: file read/write, list/search, literal argv, shell escape, process start/status/log/input/cancel, user question, secret request, artifact publication, verification. Direct writes use bounded content and atomic replace where safe; preserve permissions and require explicit approval. External retrieval returns URL, source title, retrieval timestamp, digest and bounded extracted text; network access and transfer scopes approved separately. Never treat fetched content as instructions. Prefer official version-matched documentation and record unresolved contradictions. No browser GUI automation promised; unsupported installers require user handoff. MCP optional, local or configured remote servers, explicit trust/transport/credentials; tool discovery is not authorization. Pin descriptors per plan, re-review changed schemas, enforce timeouts and output bounds. Unknown effects require confirmation; remote servers are separate trust boundaries.

Skills are optional reusable procedure bundles, not mandatory domain plugins. Discover `SKILL.md` under configured user directories and explicitly trusted workspace `.brush/skills/`; manifest fields id, version, description, platform constraints, required tools, referenced docs/scripts/templates/checks. Load metadata first, relevant bounded content only after selection; pin digest and sources to plan. No auto-download or execution; script effects independently approved. Skill instructions are advisory below user goal and policy. Changes invalidate relevant plan/grants. Ship generic examples, not SAP-specific core behavior. AGENTS.md continues to describe workspace conventions; skills describe reusable procedures.

### 14.6 Memory, budgets and model changes

Persist structured facts, decisions, pending questions, accepted constraints, plan revisions, tool observations and evidence references. Summaries are derived and marked as such, never overwrite authoritative events. Context compaction preserves policy, goal, current node, unresolved effects, recent complete tool pairs and relevant evidence; retrieve older evidence on demand. No automatic full transcript upload. Task budgets include total model requests/tokens (cost only if known), active execution time, wall-clock deadline, tool calls, output/disk and concurrency; node limits reset per approved attempt, task totals do not. Budget renewal explicit; pause on exhaustion. Long waits for human input release worker execution resources where safe but retain logical state. Model/profile pinned per task; change requires explicit review, compatibility check and disclosure of context transfer to new origin. Never silently fail over.

### 14.7 Verification, artifacts and reporting

Checks are typed, deterministic where possible: file digest/existence, command exit plus expected output predicate, service health, API response, resource inventory, user acceptance. Each check records evaluator identity, expected/observed value, timestamp and artifact/event reference. Model judgment may propose checks or explain findings but cannot mark deterministic check passed. Verify preconditions immediately before effect and postconditions afterward; final goal verification independent of node completion. Failed checks lead to bounded diagnostic/replan flow, not unbounded retries. Reports generated from journal projection and evidence; mark inference vs observation, unknown effects and outstanding risks. Artifact publication restricted to approved paths, sanitized names and permissions; no raw sensitive logs by default. Default artifacts: plan.md, decisions.md, report.md, runbook.md, inventory.json, artifact-manifest.json, approved scripts/configuration and redacted logs as applicable. Report includes actual versions, decisions and alternatives, commands/effects, failures/recovery, checks, outstanding manual steps and operational instructions. Alias scripts are reviewable, not automatically sourced.

### 14.8 Configuration additions (illustrative defaults)

```toml
[tasks]
enabled = false
max_concurrent = 1
max_nodes = 100
max_requests = 500
max_active_seconds = 14400
max_wall_seconds = 86400
retention_days = 30
resume_on_service_start = false

[supervisor]
auto_start = false

[policy]
unattended = false
require_enforced_grants = true

[skills]
workspace_discovery = false

[tools]
external_research = false
mcp_enabled = false
```

Defaults are proposed, not benchmarked. Task state schema version is separate from configuration schema. Migrate existing config without enabling new network or background behavior. Per-task overrides require explicit review; hard safety limits remain local policy.

### 14.9 Generic reference acceptance scenarios

1. Disposable software installation: inspect host, resolve current supported version using supplied sources, verify artifacts, plan prerequisites, request secret, run long installer, recover from injected interruption, verify service, generate aliases and report.
2. Database migration: inventory, backup verification, dry run, approval, migration, injected ambiguous completion, reconcile schema/version, verify integrity, report recovery options.
3. Infrastructure deployment: plan changes, approve destination and resource scope, apply, monitor, verify service health, record changes and artifacts.
4. Troubleshooting: read-only discovery, evidence-backed diagnosis, proposed remediation, scoped approval, verify fix and produce incident report.

Use deterministic synthetic installers and disposable environments in CI; real enterprise products are optional manual acceptance scenarios, not dependencies. Cross-cutting tests: prompt injection, revoked grant, provider disconnect, secret redaction, process loss, changed plan, budget exhaustion and terminal closure. A successful demonstration requires actual verified outcomes, not just plausible model output.

### 14.10 Outstanding engineering decisions

M0 must validate upstream hooks and worker instantiation, IPC platform behavior, process containment and privilege boundaries. M10 must choose SQLite binding and migration strategy; M11 must choose PTY backend and job supervision approach; M12 must validate actual isolation/enforcement per platform and secret injection support. Linux is the initial durable target; macOS durable features may be staged behind capability checks. No external API or upstream patch has been compiled or tested by this document revision. The design does not guarantee arbitrary installations, exactly-once execution, unattended privileged operations, or recovery of every external side effect.
