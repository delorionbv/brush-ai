//! Create for brush, an executable bash-compatible shell.

#![allow(dead_code)]

#[cfg(feature = "ai-shell")]
mod ai_adapter;
mod args;
mod brushctl;
pub mod bundled;
pub mod config;
pub mod entry;
mod error_formatter;
mod events;
mod productinfo;
