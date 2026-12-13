//! Project instruction resolution (`AGENTS.override.md`, `AGENTS.md`, `BRUSH.md`)
//! and bounded context assembly for `brush-ai`.

pub mod resolver;

pub use resolver::{
    ContextError, FsReader, InstructionKind, InstructionSource, ResolveOptions, ResolvedContext,
    StdFs, resolve_instructions,
};
