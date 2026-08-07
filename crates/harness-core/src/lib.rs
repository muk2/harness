//! # harness-core
//!
//! The stateful heart of `harnessd`: the [`provider`] layer (LLM backends behind one
//! trait), the [`store`] (SQLite append-only event log), and the [`runtime`] (the
//! agent loop). The daemon crate is a thin transport shell around this crate; the TUI
//! and iOS clients never link it — they speak [`harness_proto`] over the wire.
//!
//! ## What's implemented (M1)
//!
//! * Neutral provider trait with a deterministic [`provider::mock`] backend and a
//!   native streaming [`provider::anthropic`] backend.
//! * A SQLite event log with append + replay ([`store::Store`]).
//! * A native chat loop ([`runtime::Runtime`]) that streams provider output into the
//!   log and a live broadcast bus.
//!
//! ## Where later milestones plug in (marked in-source)
//!
//! * M2 — tool calls, MCP hub, and approval gates in [`runtime`].
//! * M3 — OpenAI-compatible + delegated subprocess (Claude Code) backends in
//!   [`provider`].

pub mod config;
pub mod error;
pub mod policy;
pub mod preset;
pub mod provider;
pub mod runtime;
pub mod secret;
pub mod store;
pub mod tool;

pub use config::Config;
pub use error::{CoreError, Result};
pub use policy::ToolPolicy;
pub use runtime::Runtime;
pub use store::Store;
