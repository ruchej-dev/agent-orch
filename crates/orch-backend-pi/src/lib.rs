//! `orch-backend-pi`: the first agent backend adapter.
//!
//! The `pi` program's RPC wire, its record names and its launch flags live inside this crate only;
//! callers above the backend trait see `AgentBackend`, `AgentSession` and `orch-core` types (ADR
//! 0002).

#![forbid(unsafe_code)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable
)]

mod jsonl;
mod pi;

pub use pi::PiRpc;
