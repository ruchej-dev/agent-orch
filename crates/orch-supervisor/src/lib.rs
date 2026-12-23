//! The supervisor: the one owner of agent streams and the only writer of their state.
//!
//! A stream is a config row ([`StreamSpec`]) plus a runtime that holds its status, its model, its
//! session handle, a bounded ring of recent events and the permission requests it waits on. Every
//! command goes through one loop thread, and backends report events back into the same loop, so a
//! stream blocked on a permission request never blocks another stream's commands (ADR 0001,
//! ADR 0003). The backend boundary ([`AgentBackend`], [`AgentSession`]) lives in `orch-backend` and
//! keeps the agent program's wire out of this crate's state machine (ADR 0002).
//!
//! [`server`] and [`client`] put the same commands on a local Unix socket as JSONL records, so the
//! console, the CLI and the chief agent use one door.

#![forbid(unsafe_code)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable
)]

mod assistant;
mod chief;
mod client;
mod config;
mod journal;
pub mod protocol;
mod resources;
mod runtime;
pub mod server;
mod state;
mod supervisor;
mod tasks;

pub use assistant::{assistant_system_prompt, ensure_assistant};
pub use chief::{chief_system_prompt, ensure_chief};
pub use client::{ClientError, SocketClient};
pub use config::{ChiefPermissionPolicy, ConfigError, StreamSpec, WorkspaceConfig};
pub use orch_backend::{
    AgentBackend, AgentSession, BackendError, EventSink, LaunchSpec, ModelCatalog, PermissionProfile, PermissionRules,
    TOOL_SERVER_NAME, ToolServer, fake,
};
pub use runtime::{LoggedEvent, StreamView};
pub use server::{ServerError, SocketServer};
pub use supervisor::{
    ChiefAccess, ChiefAccessRule, ChiefAccessUpdate, OpenPermission, ReloadSummary, SendCommand, SendOutcome,
    Supervisor, SupervisorConfig, SupervisorError, SupervisorEvent,
};
pub use tasks::{Task, TaskStatus, TaskUpdate};
