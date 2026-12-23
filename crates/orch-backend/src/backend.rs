//! The boundary between the supervisor and one agent program.
//!
//! The supervisor knows only this trait; a backend turns its agent program's wire into
//! [`orch_core::AgentEvent`] values and accepts the commands the supervisor sends. Nothing in this
//! module names a particular agent program, model or provider.

use std::fmt;
use std::path::{Path, PathBuf};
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

/// The name the supervisor's own tool surface uses in backend configs and tool names.
pub const TOOL_SERVER_NAME: &str = "orch";

/// A stdio tool server a client-facing stream should receive, e.g. the chief agent's MCP tools.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolServer {
    /// The server name the backend registers it under.
    pub name: String,
    /// The executable that speaks the tool protocol on stdin/stdout.
    pub command: PathBuf,
    /// Arguments passed to `command`.
    pub args: Vec<String>,
}

/// The tool-permission profile a backend installs for a stream's agent.
///
/// Ordinary worker streams get no project permission override. The chief gets broad allows with
/// critical deny patterns; the assistant may read the project but may write only inside its own
/// workdir (its temp scratch lives there).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PermissionProfile {
    /// An ordinary worker stream.
    #[default]
    Standard,
    /// The chief agent.
    Chief,
    /// The assistant: read-only project access, writes confined to its own workdir.
    Assistant,
}

/// Extra allow/deny rules the person configured for a stream's own tool permissions.
///
/// Paths are glob patterns matching filesystem targets; commands are glob patterns matching shell
/// commands. A backend merges them with its built-in defaults, with deny winning on a collision.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PermissionRules {
    /// Extra filesystem paths the stream may read, write, edit or reach outside its workdir.
    pub allow_paths: Vec<String>,
    /// Filesystem paths the stream must not read, write, edit or reach.
    pub deny_paths: Vec<String>,
    /// Extra shell command patterns the stream may run.
    pub allow_commands: Vec<String>,
    /// Shell command patterns the stream must not run.
    pub deny_commands: Vec<String>,
}

impl PermissionRules {
    /// Whether no override rule was configured.
    pub fn is_empty(&self) -> bool {
        self.allow_paths.is_empty()
            && self.deny_paths.is_empty()
            && self.allow_commands.is_empty()
            && self.deny_commands.is_empty()
    }
}

/// The built-in chief permission rules a backend installs before project overrides apply.
///
/// They are reported for inspection (`/access`) and used only for the chief stream: broad allows
/// with critical deny patterns, plus project overrides from `orch.json` (deny wins on a collision).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChiefPermissionDefaults {
    /// Path patterns the chief may read, write, edit or reach.
    pub allow_paths: Vec<String>,
    /// Path patterns the chief must not touch.
    pub deny_paths: Vec<String>,
    /// Command patterns the chief may run.
    pub allow_commands: Vec<String>,
    /// Command patterns the chief must not run.
    pub deny_commands: Vec<String>,
}

impl From<PermissionRules> for ChiefPermissionDefaults {
    fn from(rules: PermissionRules) -> Self {
        Self {
            allow_paths: rules.allow_paths,
            deny_paths: rules.deny_paths,
            allow_commands: rules.allow_commands,
            deny_commands: rules.deny_commands,
        }
    }
}

impl From<ChiefPermissionDefaults> for PermissionRules {
    fn from(defaults: ChiefPermissionDefaults) -> Self {
        Self {
            allow_paths: defaults.allow_paths,
            deny_paths: defaults.deny_paths,
            allow_commands: defaults.allow_commands,
            deny_commands: defaults.deny_commands,
        }
    }
}

/// What a backend needs to launch one stream's agent session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchSpec {
    /// The stream this session belongs to.
    pub key: StreamKey,
    /// The directory the agent works in.
    pub workdir: PathBuf,
    /// The provider and model the session starts with.
    pub model: ModelChoice,
    /// An opaque session reference the backend may resume, when it supports resuming.
    pub resume: Option<String>,
    /// The supervisor tool server this stream should reach as tools, for the chief agent only.
    pub tool_server: Option<ToolServer>,
    /// Extra role/system instructions for this session, when the stream needs them.
    pub instructions: Option<String>,
    /// Extra tool permission rules for this session, when the stream needs them.
    pub permissions: PermissionRules,
    /// Which built-in tool-permission profile the backend installs for this stream.
    pub permission_profile: PermissionProfile,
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
    /// Starts a fresh session for this stream (like pi `/new`), resetting the conversation context.
    fn new_session(&mut self) -> Result<(), BackendError> {
        Err(BackendError::new("this backend does not support starting a new session"))
    }
    /// Sets the thinking level the agent uses for its next responses.
    fn set_thinking_level(&mut self, level: String) -> Result<(), BackendError> {
        let _ = level;
        Err(BackendError::new("this backend does not support changing the thinking level"))
    }
    /// Answers an open permission request.
    fn answer_permission(&mut self, answer: PermissionAnswer) -> Result<(), BackendError>;
    /// Runs a terminal command in the session's work directory; output and completion arrive as events.
    fn run_command(&mut self, command: String, exclude_from_context: bool) -> Result<(), BackendError> {
        let _ = (command, exclude_from_context);
        Err(BackendError::new("this backend does not support running terminal commands"))
    }
    /// The opaque session reference this session can be resumed with, when the backend has one.
    fn session_token(&self) -> Option<String> {
        None
    }
    /// The agent process id the supervisor can sample CPU and memory for, when the backend has one.
    fn process_id(&self) -> Option<u32> {
        None
    }
    /// Releases the agent process; called when the supervisor shuts down.
    fn shutdown(&mut self) -> Result<(), BackendError>;
}

/// The models and providers a backend can name, as reported by the agent program itself.
///
/// A backend that cannot enumerate its catalog returns the default empty value, which the
/// supervisor treats as "accept whatever the profile names"; a non-empty catalog is checked against
/// the stream's config profile so an unknown provider or model is a named config error.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelCatalog {
    /// The providers the backend knows, sorted and unique.
    pub providers: Vec<String>,
    /// The models the backend offers, each naming its provider when it has one.
    pub models: Vec<ModelChoice>,
}

impl ModelCatalog {
    /// Whether the catalog can vouch for `choice`; an empty catalog vouches for nothing and is
    /// therefore not a restriction.
    pub fn accepts(&self, choice: &ModelChoice) -> bool {
        self.check(choice).is_ok()
    }

    /// Refuses an unknown provider or model with a sentence the config error can quote.
    pub fn check(&self, choice: &ModelChoice) -> Result<(), String> {
        if self.providers.is_empty() && self.models.is_empty() {
            return Ok(());
        }
        if let Some(provider) = &choice.provider
            && !self.providers.is_empty()
            && !self.providers.iter().any(|known| known == provider)
        {
            return Err(format!("unknown provider `{provider}` (known providers: {})", self.providers.join(", ")));
        }
        if self.models.is_empty() {
            return Ok(());
        }
        let matches = |candidate: &ModelChoice| match (&choice.provider, candidate.provider.as_deref()) {
            (Some(provider), Some(known)) => known == provider.as_str() && candidate.model == choice.model,
            (None, _) => {
                if candidate.model == choice.model {
                    return true;
                }
                match choice.model.split_once('/') {
                    Some((provider, id)) => candidate.provider.as_deref() == Some(provider) && candidate.model == id,
                    None => false,
                }
            }
            _ => false,
        };
        if self.models.iter().any(matches) {
            return Ok(());
        }
        let wanted = match &choice.provider {
            Some(provider) => format!("{provider}/{}", choice.model),
            None => choice.model.clone(),
        };
        Err(format!("unknown model `{wanted}`"))
    }
}

/// The agent program adapter the supervisor launches sessions through.
pub trait AgentBackend: Send {
    /// The name a stream's config uses to select this backend.
    fn name(&self) -> &'static str;
    /// The models and providers the backend can name for a stream working in `workdir`.
    ///
    /// The default returns an empty catalog, meaning the backend does not enumerate its models and
    /// the supervisor accepts the profile as configured.
    fn available_models(&self, _workdir: &Path) -> Result<ModelCatalog, BackendError> {
        Ok(ModelCatalog::default())
    }
    /// Whether this backend can resume a session from the reference stored in a stream snapshot.
    fn supports_resume(&self) -> bool {
        false
    }
    /// The built-in chief permission rules this backend installs before `orch.json` overrides.
    ///
    /// The default is empty; a backend that grants the chief a default policy reports it here so
    /// clients can show the effective rules and their sources.
    fn chief_permission_defaults(&self) -> ChiefPermissionDefaults {
        ChiefPermissionDefaults::default()
    }
    /// Starts one session for `spec`; events emitted through `events` belong to that stream.
    fn launch(&self, spec: LaunchSpec, events: Arc<dyn EventSink>) -> Result<Box<dyn AgentSession>, BackendError>;
}
