# Fork Tracking (`brush-ai`)

- **Upstream repository:** `https://github.com/reubeno/brush`
- **Pinned upstream base:** `brush-shell-v0.5.0` (`c10a42388bced8949a905fb784040ca31eb1ae93`)
- **Pinned Rust toolchain:** `1.100.0` (`rust-toolchain.toml`)
- **Fork repository:** `https://github.com/delorionbv/brush-ai`
- **Active specification:** [`docs/brush-ai-spec-v2.md`](brush-ai-spec-v2.md)

## Design Constraints & Upstream Boundaries

- `brush-core` remains AI-free (zero new dependencies or AI-specific logic).
- Vanilla builds (`cargo build -p brush-shell`) compile identically to upstream without linking AI crates.
- All AI functionality is opt-in via `--features ai-shell` on `brush-shell`.

## Upstream Changes Summary

| Crate | Change | Rationale |
|---|---|---|
| `brush-interactive` | Added generic `InteractiveHook<SE>`, `HookLineAction`, and `PlainTextInputFlag` on `InteractiveShell`, `ReedlineValidator`, `ReedlineHighlighter`, and `MinimalInputBackend` | AI-neutral host extension points for prompt decoration, input routing, draft preservation, and bypassing shell syntax highlighting/quote continuation when editing plain text |
| `brush-shell` | Added optional `ai-shell` feature, `--ai` / `--no-ai` CLI flags, `ai_adapter.rs`, and `tests/ai_shell_tests.rs` | Composition root registering `ai` builtin, `Ctrl+G`/`Ctrl+T` bindings, `BrushCommandExecutor`, `TerminalAgentUi`, and `AiInteractiveHook` |
| `Cargo.toml` / `Cargo.lock` | Added five workspace crates + HTTP/TLS/crypto dependencies (`reqwest`, `tokio-util`, `sha2`) | Isolated provider, context, agent, session, and builtin modules |

## New Workspace Crates

- `brush-ai` — versioned `ai.toml` config schema, URL origin validation, redacted `SecretString` / `CredentialStore`, and OpenAI-compatible HTTP/SSE client.
- `brush-ai-context` — project root & `AGENTS.override.md` / `AGENTS.md` / `BRUSH.md` instruction resolver with symlink-escape rejection and UTF-8 byte budgeting.
- `brush-agent` — bounded multi-step `AgentLoop`, typed tool schemas, `brush-parser` AST background-job/redirection policy checks, and `ApprovedAction` enforcement.
- `brush-ai-session` — `SHELL` / `AI` session state machine, draft buffer swapping, slash command parser, onboarding wizard, and model picker.
- `brush-ai-pipe` — `ai` builtin (`ParseArgs` + `Builtin`) supporting piped filters, `--stream`, `--agents-md`, subshell guards, and management commands.
