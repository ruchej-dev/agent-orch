//! The supervisor: the one owner of agent streams and the only writer of their state.
//!
//! A stream is a config row ([`StreamSpec`]) plus a runtime that holds its status, its model, its
//! session handle, a bounded ring of recent events and the permission requests it waits on. Every
//! command goes through one loop thread, and backends report events back into the same loop, so a
//! stream blocked on a permission request never blocks another stream's commands (ADR 0001,
//! ADR 0003). The backend boundary ([`AgentBackend`], [`AgentSession`]) lives in `orch-backend` and
//! keeps the agent program's wire out of this crate's state machine (ADR 0002).
//!
//! There is no socket yet; task A3 puts the supervisor's commands on a Unix socket.

#![forbid(unsafe_code)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable
)]

mod config;
mod runtime;
mod supervisor;

pub use config::{ConfigError, StreamSpec, WorkspaceConfig};
pub use orch_backend::{AgentBackend, AgentSession, BackendError, EventSink, LaunchSpec, fake};
pub use runtime::{LoggedEvent, StreamView};
pub use supervisor::{SendCommand, SendOutcome, Supervisor, SupervisorConfig, SupervisorError, SupervisorEvent};
