//! The boundary between the supervisor and one agent program.
//!
//! The supervisor knows only this trait; a backend turns its agent program's wire into
//! [`orch_core::AgentEvent`] values and accepts the commands the supervisor sends. Nothing in this
//! module names a particular agent program, model or provider.

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use orch_core::{AgentEvent, ModelChoice, PermissionAnswer, StreamKey};

/// A backend could not launch a session or refused a command, in a sentence a reader can act on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackendError(pub String);

impl BackendError {
    /// Wraps a sentence describing what went wrong.
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for BackendError {}

/// What a backend needs to launch one stream's agent session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchSpec {
    /// The stream this session belongs to.
    pub key: StreamKey,
    /// The directory the agent works in.
    pub workdir: PathBuf,
    /// The provider and model the session starts with.
    pub model: ModelChoice,
}

/// Where a backend reports the events of one session.
///
/// The sink is cheap to clone and safe to call from the threads a backend owns; the supervisor
/// receives the events in the order it gets them and never blocks the backend's sender.
pub trait EventSink: Send + Sync {
    /// Reports one normalised agent event.
    fn emit(&self, event: AgentEvent);
}

/// One running agent session of one stream.
///
/// The supervisor owns the session value and calls its methods from one place at a time; a backend
/// may keep its own reader/writer threads behind it.
pub trait AgentSession: Send {
    /// Starts one turn with the person's prompt.
    fn prompt(&mut self, text: String) -> Result<(), BackendError>;
    /// Adds a message to the turn that is already running.
    fn steer(&mut self, text: String) -> Result<(), BackendError>;
    /// Asks the agent to stop the running turn.
    fn abort(&mut self) -> Result<(), BackendError>;
    /// Switches the model the next turn uses.
    fn set_model(&mut self, model: ModelChoice) -> Result<(), BackendError>;
    /// Answers an open permission request.
    fn answer_permission(&mut self, answer: PermissionAnswer) -> Result<(), BackendError>;
    /// Releases the agent process; called when the supervisor shuts down.
    fn shutdown(&mut self) -> Result<(), BackendError>;
}

/// The agent program adapter the supervisor launches sessions through.
pub trait AgentBackend: Send {
    /// The name a stream's config uses to select this backend.
    fn name(&self) -> &'static str;
    /// Starts one session for `spec`; events emitted through `events` belong to that stream.
    fn launch(&self, spec: LaunchSpec, events: Arc<dyn EventSink>) -> Result<Box<dyn AgentSession>, BackendError>;
}
