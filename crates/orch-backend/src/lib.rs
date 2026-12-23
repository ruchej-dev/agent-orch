//! The backend boundary between the supervisor and one agent program.
//!
//! The supervisor knows only [`AgentBackend`] and [`AgentSession`]; a backend adapter turns its
//! agent program's wire into [`orch_core::AgentEvent`] values and accepts the supervisor's
//! commands. Nothing in this crate names a particular agent program, model or provider (ADR 0002).

#![forbid(unsafe_code)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable
)]

pub mod backend;
pub mod fake;

pub use backend::{
    AgentBackend, AgentSession, BackendError, ChiefPermissionDefaults, EventSink, LaunchSpec, ModelCatalog,
    PermissionProfile, PermissionRules, TOOL_SERVER_NAME, ToolServer,
};
