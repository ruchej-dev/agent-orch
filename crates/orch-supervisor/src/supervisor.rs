//! The supervisor's message loop and public command surface.
//!
//! One thread owns every stream's runtime, its session handle, its event ring and the open
//! permission requests. Clients send commands to that thread and receive a reply; backends report
//! events through a sink that posts into the same queue. A stream waiting on a permission request
//! holds no lock and blocks no other stream's commands or events.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use orch_backend::{
    AgentBackend, AgentSession, EventSink, LaunchSpec, ModelCatalog, PermissionProfile, PermissionRules, ToolServer,
};
use orch_core::{AgentEvent, ModelChoice, PermissionAnswer, PermissionRequest, ResourceUsage, Status, StreamKey};

use crate::assistant::{assistant_system_prompt, ensure_assistant};
use crate::chief::{chief_system_prompt, ensure_chief};
use crate::config::{ChiefPermissionPolicy, StreamSpec, WorkspaceConfig};
use crate::journal::Journal;
use crate::runtime::{LoggedEvent, StreamRuntime, StreamView};
use crate::state::{LoadedStream, StateStore, StreamRecord};
use crate::tasks::{self, Task, TaskStatus, TaskUpdate};

/// A supervisor command failed, with a sentence a reader can act on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SupervisorError(pub String);

impl SupervisorError {
    /// Wraps a sentence describing what went wrong.
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for SupervisorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SupervisorError {}

/// How the supervisor is configured at start-up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SupervisorConfig {
    /// How many recent events each stream's ring keeps.
    pub event_ring: usize,
    /// The append-only permission decision journal to write, when configured.
    pub journal: Option<PathBuf>,
    /// The directory holding stream snapshots and event logs, when configured.
    pub state_dir: Option<PathBuf>,
    /// The stream that should receive the supervisor's tool server, when configured.
    pub chief: Option<StreamKey>,
    /// The scratch assistant stream, when configured.
    pub assistant: Option<StreamKey>,
    /// The tool server handed to the chief stream's backend launch.
    pub tool_server: Option<ToolServer>,
    /// The restricted tool server handed to the assistant stream's backend launch.
    pub assistant_tool_server: Option<ToolServer>,
    /// Role/system instructions handed to the assistant stream's backend launch.
    pub assistant_instructions: Option<String>,
    /// Role/system instructions handed to the chief stream's backend launch.
    pub chief_instructions: Option<String>,
    /// Extra tool permission rules handed to the chief stream's backend launch.
    pub chief_permissions: PermissionRules,
    /// Whether the chief may answer permission requests itself or must ask the owner.
    pub chief_permission_policy: ChiefPermissionPolicy,
    /// Project guidance lines for the chief's permission decisions.
    pub chief_permission_rules: Vec<String>,
    /// How often the supervisor samples each stream's CPU and memory.
    pub resource_sample_interval: Duration,
    /// How long an idle non-chief stream keeps its agent process before it sleeps.
    pub stream_idle_sleep: Duration,
    /// The workspace config file watched and read by live reload, when configured.
    pub config_path: Option<PathBuf>,
    /// A custom argv for powering off the host; `None` uses the OS default.
    pub poweroff_command: Option<Vec<String>>,
}

impl Default for SupervisorConfig {
    fn default() -> Self {
        Self {
            event_ring: 256,
            journal: None,
            state_dir: None,
            chief: None,
            assistant: None,
            tool_server: None,
            assistant_tool_server: None,
            assistant_instructions: None,
            chief_instructions: None,
            chief_permissions: PermissionRules::default(),
            chief_permission_policy: ChiefPermissionPolicy::Ask,
            chief_permission_rules: Vec::new(),
            resource_sample_interval: Duration::from_secs(1),
            stream_idle_sleep: Duration::from_secs(30 * 60),
            config_path: None,
            poweroff_command: None,
        }
    }
}

/// What one live config reload changed, by stream key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReloadSummary {
    /// Streams added by the reloaded config.
    pub added: Vec<StreamKey>,
    /// Streams whose settings or model changed.
    pub updated: Vec<StreamKey>,
    /// Streams removed from the supervisor and its state directory.
    pub removed: Vec<StreamKey>,
}

/// One open permission request in the supervisor's single inbox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenPermission {
    /// The stream whose agent asked.
    pub stream: StreamKey,
    /// The question the agent waits on.
    pub request: PermissionRequest,
}

/// One effective chief permission rule as the console shows it, with its source and shadow state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChiefAccessRule {
    /// Whether this is a filesystem path rule or a shell command rule.
    pub kind: String,
    /// `allow` or `deny`.
    pub action: String,
    /// The glob pattern the rule names.
    pub pattern: String,
    /// Where the rule came from: `built-in` or `orch.json`.
    pub source: String,
    /// True when an allow rule is overridden by a deny rule with the same pattern.
    pub shadowed: bool,
}

/// The chief's effective access policy, rules and permission overrides for the console.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChiefAccess {
    /// The configured chief stream key, when there is one.
    pub chief: Option<String>,
    /// `ask` or `auto`.
    pub policy: String,
    /// Project guidance lines for the chief's permission decisions.
    pub rules: Vec<String>,
    /// Path and command overrides from `orch.json`.
    pub overrides: PermissionRules,
    /// Built-in default path and command rules reported by the chief's backend.
    pub builtin: PermissionRules,
    /// Effective path and command rules with their sources and shadow state.
    pub effective: Vec<ChiefAccessRule>,
    /// The workspace config file path, when the supervisor has one configured.
    pub config_path: Option<String>,
}

/// A validated request to edit the chief's access settings in `orch.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChiefAccessUpdate {
    /// New `chief.permission_policy`, when changing it.
    pub policy: Option<ChiefPermissionPolicy>,
    /// New `chief.permission_rules` guidance lines, when changing them.
    pub permission_rules: Option<Vec<String>>,
    /// New `chief.permission` path/command overrides, when changing them.
    pub overrides: Option<PermissionRules>,
}

/// A command sent to one stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendCommand {
    /// Start a turn; during a running turn the prompt is queued until it ends.
    Prompt(String),
    /// Add to the turn that is already running.
    Steer(String),
    /// Ask the agent to stop the running turn.
    Abort,
}

/// What the supervisor did with a [`SendCommand`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendOutcome {
    /// The prompt started a new turn.
    Started,
    /// The prompt waits for the running turn to end.
    Queued,
    /// The steering message was handed to the running turn.
    Steered,
    /// The abort was handed to the running turn.
    Aborted,
    /// There was no running turn to abort.
    Idle,
}

/// Something the supervisor reports to its subscribers, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SupervisorEvent {
    /// A new stream was added.
    StreamAdded {
        /// The new stream's key.
        key: StreamKey,
    },
    /// An existing stream's settings changed on a live config reload.
    StreamUpdated {
        /// The updated stream's key.
        key: StreamKey,
    },
    /// A stream removed from the reloaded config was stopped and dropped from the board.
    StreamRemoved {
        /// The removed stream's key.
        key: StreamKey,
    },
    /// A stream's status changed.
    StatusChanged {
        /// The stream whose status changed.
        key: StreamKey,
        /// Its new status.
        status: Status,
    },
    /// A stream logged one agent event with its per-stream sequence number.
    Agent {
        /// The stream the event belongs to.
        key: StreamKey,
        /// The event's sequence number in that stream.
        seq: u64,
        /// The normalised agent event.
        event: AgentEvent,
    },
    /// A stream's model profile changed.
    ModelChanged {
        /// The stream whose model changed.
        key: StreamKey,
        /// The provider and model now in effect.
        model: ModelChoice,
    },
    /// A permission answer passed validation and reached the backend.
    PermissionAnswered {
        /// The stream whose request was answered.
        key: StreamKey,
        /// The validated answer handed to the backend.
        answer: PermissionAnswer,
        /// Who answered: the person or a named client such as the chief agent.
        answered_by: String,
    },
    /// A crashed stream was relaunched.
    Restarted {
        /// The stream that was relaunched.
        key: StreamKey,
    },
    /// A stream started a fresh agent session (like pi `/new`).
    SessionReset {
        /// The stream whose session was reset.
        key: StreamKey,
    },
    /// A client asked to attract the owner's attention.
    Notice {
        /// Who sent the notice (a stream key, actor or `person`).
        from: String,
        /// The notice text.
        message: String,
    },
    /// A stream's latest CPU and memory sample changed.
    ResourcesChanged {
        /// The stream whose process tree was sampled.
        key: StreamKey,
        /// The latest sample, or `None` when the process has no readable statistics.
        resources: Option<ResourceUsage>,
    },
    /// A stream's ephemeral latest-reasoning buffer changed or was marked finished/cleared.
    Reasoning {
        /// The stream whose reasoning changed.
        key: StreamKey,
        /// The bounded latest reasoning text, or `None` when cleared.
        reasoning: Option<String>,
        /// Whether the latest reasoning block finished (for example at turn end).
        finished: bool,
    },
    /// The chief's ordered task list changed.
    Tasks {
        /// The whole ordered task list, top to bottom.
        tasks: Vec<Task>,
    },
}

enum Command {
    RegisterBackend {
        name: String,
        backend: Box<dyn AgentBackend>,
    },
    AddStream(StreamSpec),
    Send {
        key: StreamKey,
        sent_by: String,
        action: SendCommand,
    },
    SetModel {
        key: StreamKey,
        model: ModelChoice,
    },
    SetGroup {
        key: StreamKey,
        group: Option<String>,
    },
    SetThinkingLevel {
        key: StreamKey,
        level: String,
    },
    Answer {
        key: StreamKey,
        answered_by: String,
        answer: PermissionAnswer,
    },
    Restart(StreamKey),
    NewSession {
        key: StreamKey,
        by: String,
    },
    StartStream {
        key: StreamKey,
        by: String,
    },
    StopStream {
        key: StreamKey,
        by: String,
    },
    Shell {
        key: StreamKey,
        command: String,
        exclude_from_context: bool,
    },
    Notify {
        from: String,
        message: String,
    },
    Reload,
    ListStreams,
    ListPermissions,
    Stream(StreamKey),
    AvailableModels(StreamKey),
    RecentEvents {
        key: StreamKey,
        limit: Option<usize>,
    },
    ChiefAccess,
    UpdateChiefAccess {
        actor: String,
        update: ChiefAccessUpdate,
    },
    ListTasks,
    AddTask {
        actor: String,
        id: String,
        title: String,
        stream: Option<String>,
        status: TaskStatus,
        position: Option<usize>,
    },
    UpdateTask {
        actor: String,
        id: String,
        update: TaskUpdate,
    },
    RemoveTask {
        actor: String,
        id: String,
    },
    ShutdownHost {
        actor: String,
    },
    Subscribe,
}

enum Response {
    Unit,
    Outcome(SendOutcome),
    Stream(Box<StreamView>),
    Streams(Vec<StreamView>),
    Permissions(Vec<OpenPermission>),
    Models(ModelCatalog),
    Events(Vec<LoggedEvent>),
    Subscription(Receiver<SupervisorEvent>),
    Reloaded(ReloadSummary),
    ChiefAccess(Box<ChiefAccess>),
    Tasks(Vec<Task>),
}

enum Message {
    Command { command: Command, reply: mpsc::SyncSender<Result<Response, SupervisorError>> },
    BackendEvent { key: StreamKey, generation: u64, event: AgentEvent },
    Shutdown,
}

/// The supervisor handle: every stream record and command is owned by its loop thread.
///
/// Dropping the handle shuts the loop down and releases every backend session.
pub struct Supervisor {
    tx: Sender<Message>,
    join: Option<JoinHandle<()>>,
}

impl Supervisor {
    /// Starts a supervisor with the default configuration.
    pub fn new() -> Result<Self, SupervisorError> {
        Self::with_config(SupervisorConfig::default())
    }

    /// Starts a supervisor with `config`; the event ring must hold at least one event.
    pub fn with_config(config: SupervisorConfig) -> Result<Self, SupervisorError> {
        if config.event_ring == 0 {
            return Err(SupervisorError::new("the event ring capacity must be at least 1"));
        }
        let (loaded, tasks) = match &config.state_dir {
            Some(dir) => {
                let store = StateStore::new(dir.clone());
                (store.load(config.event_ring)?, store.load_tasks()?)
            }
            None => (Vec::new(), Vec::new()),
        };
        let (tx, rx) = mpsc::channel();
        let loop_tx = tx.clone();
        let join = std::thread::Builder::new()
            .name("orch-supervisor".to_owned())
            .spawn(move || run_loop(rx, loop_tx, config, loaded, tasks))
            .map_err(|error| SupervisorError::new(format!("cannot start the supervisor thread: {error}")))?;
        Ok(Self { tx, join: Some(join) })
    }

    /// Registers the backend a stream's config names.
    pub fn register_backend(
        &self,
        name: impl Into<String>,
        backend: Box<dyn AgentBackend>,
    ) -> Result<(), SupervisorError> {
        let response = self.request(Command::RegisterBackend { name: name.into(), backend })?;
        expect_unit(response, "register_backend")
    }

    /// Registers a backend under the name it reports for itself.
    pub fn register(&self, backend: Box<dyn AgentBackend>) -> Result<(), SupervisorError> {
        let name = backend.name();
        self.register_backend(name, backend)
    }

    /// Adds the streams of `config` in order, stopping at the first refused row; a stream whose
    /// workdir is missing is added as crashed with a named failure instead of being refused.
    pub fn add_streams(&self, config: &WorkspaceConfig) -> Result<Vec<StreamView>, SupervisorError> {
        let mut views = Vec::with_capacity(config.streams.len());
        for spec in &config.streams {
            views.push(self.add_stream(spec.clone())?);
        }
        Ok(views)
    }

    /// Adds one stream and launches its agent session, or adds it as crashed when its workdir
    /// is missing.
    pub fn add_stream(&self, spec: StreamSpec) -> Result<StreamView, SupervisorError> {
        match self.request(Command::AddStream(spec))? {
            Response::Stream(view) => Ok(*view),
            other => Err(wrong_reply("add_stream", &other)),
        }
    }

    /// Every registered stream in config order.
    pub fn list_streams(&self) -> Result<Vec<StreamView>, SupervisorError> {
        match self.request(Command::ListStreams)? {
            Response::Streams(views) => Ok(views),
            other => Err(wrong_reply("list_streams", &other)),
        }
    }

    /// One stream's current record.
    pub fn stream(&self, key: &StreamKey) -> Result<StreamView, SupervisorError> {
        match self.request(Command::Stream(key.clone()))? {
            Response::Stream(view) => Ok(*view),
            other => Err(wrong_reply("stream", &other)),
        }
    }

    /// The stream's recent events, newest last; `limit` keeps only the last that many.
    pub fn recent_events(&self, key: &StreamKey, limit: Option<usize>) -> Result<Vec<LoggedEvent>, SupervisorError> {
        match self.request(Command::RecentEvents { key: key.clone(), limit })? {
            Response::Events(events) => Ok(events),
            other => Err(wrong_reply("recent_events", &other)),
        }
    }

    /// The models and providers the stream's backend reports for its working directory.
    pub fn available_models(&self, key: &StreamKey) -> Result<ModelCatalog, SupervisorError> {
        match self.request(Command::AvailableModels(key.clone()))? {
            Response::Models(catalog) => Ok(catalog),
            other => Err(wrong_reply("available_models", &other)),
        }
    }

    /// Sends a prompt, steering message or abort to one stream as the person.
    pub fn send(&self, key: &StreamKey, action: SendCommand) -> Result<SendOutcome, SupervisorError> {
        self.send_by(key, "person", action)
    }

    /// Sends a prompt, steering message or abort as a named client; a non-person action is
    /// journaled with who sent it.
    pub fn send_by(
        &self,
        key: &StreamKey,
        sent_by: impl Into<String>,
        action: SendCommand,
    ) -> Result<SendOutcome, SupervisorError> {
        let sent_by = sent_by.into();
        if sent_by.trim().is_empty() {
            return Err(SupervisorError::new("a send command needs a non-empty `sent_by`"));
        }
        match self.request(Command::Send { key: key.clone(), sent_by, action })? {
            Response::Outcome(outcome) => Ok(outcome),
            other => Err(wrong_reply("send", &other)),
        }
    }

    /// Switches a stream's model profile and asks the backend to apply it.
    pub fn set_model(&self, key: &StreamKey, model: ModelChoice) -> Result<(), SupervisorError> {
        let response = self.request(Command::SetModel { key: key.clone(), model })?;
        expect_unit(response, "set_model")
    }

    /// Assigns a stream to a named group, or removes it from its group with `None`, saving the
    /// changed row in the workspace config and updating the live stream without relaunching it.
    pub fn set_group(&self, key: &StreamKey, group: Option<String>) -> Result<StreamView, SupervisorError> {
        match self.request(Command::SetGroup { key: key.clone(), group })? {
            Response::Stream(view) => Ok(*view),
            other => Err(wrong_reply("set_group", &other)),
        }
    }

    /// Asks a stream's backend to change its thinking level.
    pub fn set_thinking_level(&self, key: &StreamKey, level: String) -> Result<(), SupervisorError> {
        let response = self.request(Command::SetThinkingLevel { key: key.clone(), level })?;
        expect_unit(response, "set_thinking_level")
    }

    /// Validates, journals and forwards the person's answer to one open permission request.
    pub fn answer(&self, key: &StreamKey, answer: PermissionAnswer) -> Result<(), SupervisorError> {
        self.answer_by(key, "person", answer)
    }

    /// Answers an open permission request on behalf of a named client.
    pub fn answer_by(
        &self,
        key: &StreamKey,
        answered_by: impl Into<String>,
        answer: PermissionAnswer,
    ) -> Result<(), SupervisorError> {
        let answered_by = answered_by.into();
        if answered_by.trim().is_empty() {
            return Err(SupervisorError::new("an answer needs a non-empty `answered_by`"));
        }
        let response = self.request(Command::Answer { key: key.clone(), answered_by, answer })?;
        expect_unit(response, "answer")
    }

    /// Every open permission request across all streams, in stream and arrival order.
    pub fn open_permissions(&self) -> Result<Vec<OpenPermission>, SupervisorError> {
        match self.request(Command::ListPermissions)? {
            Response::Permissions(permissions) => Ok(permissions),
            other => Err(wrong_reply("open_permissions", &other)),
        }
    }

    /// Relaunches a crashed stream's session and clears its crash record.
    pub fn restart(&self, key: &StreamKey) -> Result<StreamView, SupervisorError> {
        match self.request(Command::Restart(key.clone()))? {
            Response::Stream(view) => Ok(*view),
            other => Err(wrong_reply("restart", &other)),
        }
    }

    /// Runs a terminal command in a stream's working directory through its backend.
    pub fn run_command(
        &self,
        key: &StreamKey,
        command: impl Into<String>,
        exclude_from_context: bool,
    ) -> Result<(), SupervisorError> {
        let command = command.into();
        if command.trim().is_empty() {
            return Err(SupervisorError::new("a terminal command cannot be empty"));
        }
        let response = self.request(Command::Shell { key: key.clone(), command, exclude_from_context })?;
        expect_unit(response, "run_command")
    }

    /// Starts a sleeping stream's agent process as the person.
    pub fn start_stream(&self, key: &StreamKey) -> Result<StreamView, SupervisorError> {
        self.start_stream_by(key, "person")
    }

    /// Starts a sleeping stream's agent process on behalf of a named client and journals it.
    pub fn start_stream_by(&self, key: &StreamKey, by: impl Into<String>) -> Result<StreamView, SupervisorError> {
        let by = by.into();
        if by.trim().is_empty() {
            return Err(SupervisorError::new("starting a stream needs a non-empty `sent_by`"));
        }
        match self.request(Command::StartStream { key: key.clone(), by })? {
            Response::Stream(view) => Ok(*view),
            other => Err(wrong_reply("start_stream", &other)),
        }
    }

    /// Stops a sleeping-eligible stream's agent process as the person, keeping its resume token.
    pub fn stop_stream(&self, key: &StreamKey) -> Result<StreamView, SupervisorError> {
        self.stop_stream_by(key, "person")
    }

    /// Stops a stream's agent process on behalf of a named client and journals it.
    pub fn stop_stream_by(&self, key: &StreamKey, by: impl Into<String>) -> Result<StreamView, SupervisorError> {
        let by = by.into();
        if by.trim().is_empty() {
            return Err(SupervisorError::new("stopping a stream needs a non-empty `sent_by`"));
        }
        match self.request(Command::StopStream { key: key.clone(), by })? {
            Response::Stream(view) => Ok(*view),
            other => Err(wrong_reply("stop_stream", &other)),
        }
    }

    /// Starts a fresh session for an idle stream as the person.
    pub fn new_session(&self, key: &StreamKey) -> Result<(), SupervisorError> {
        self.new_session_by(key, "person")
    }

    /// Starts a fresh session for an idle stream on behalf of a named client.
    pub fn new_session_by(&self, key: &StreamKey, by: impl Into<String>) -> Result<(), SupervisorError> {
        let by = by.into();
        if by.trim().is_empty() {
            return Err(SupervisorError::new("a new session needs a non-empty `sent_by`"));
        }
        let response = self.request(Command::NewSession { key: key.clone(), by })?;
        expect_unit(response, "new_session")
    }

    /// Journals and executes a host power-off request on behalf of a named client.
    pub fn shutdown_host(&self, actor: impl Into<String>) -> Result<(), SupervisorError> {
        let actor = actor.into();
        if actor.trim().is_empty() {
            return Err(SupervisorError::new("powering off the host needs a non-empty `actor`"));
        }
        let response = self.request(Command::ShutdownHost { actor })?;
        expect_unit(response, "shutdown_host")
    }

    /// Broadcasts an attention notice from a named client and journals it.
    pub fn notify(&self, from: impl Into<String>, message: impl Into<String>) -> Result<(), SupervisorError> {
        let from = from.into();
        let message = message.into();
        if from.trim().is_empty() {
            return Err(SupervisorError::new("a notice needs a non-empty `from`"));
        }
        if message.trim().is_empty() {
            return Err(SupervisorError::new("a notice needs a non-empty `message`"));
        }
        let response = self.request(Command::Notify { from, message })?;
        expect_unit(response, "notify")
    }

    /// Returns the chief's effective access policy, rules, overrides and built-in defaults.
    pub fn chief_access(&self) -> Result<ChiefAccess, SupervisorError> {
        match self.request(Command::ChiefAccess)? {
            Response::ChiefAccess(access) => Ok(*access),
            other => Err(wrong_reply("chief_access", &other)),
        }
    }

    /// Validates, atomically saves and applies an edit to the chief's access settings.
    pub fn update_chief_access(
        &self,
        actor: impl Into<String>,
        update: ChiefAccessUpdate,
    ) -> Result<ChiefAccess, SupervisorError> {
        let actor = actor.into();
        if actor.trim().is_empty() {
            return Err(SupervisorError::new("a chief access update needs a non-empty actor"));
        }
        match self.request(Command::UpdateChiefAccess { actor, update })? {
            Response::ChiefAccess(access) => Ok(*access),
            other => Err(wrong_reply("update_chief_access", &other)),
        }
    }

    /// The chief's ordered task list, top to bottom.
    pub fn list_tasks(&self) -> Result<Vec<Task>, SupervisorError> {
        match self.request(Command::ListTasks)? {
            Response::Tasks(tasks) => Ok(tasks),
            other => Err(wrong_reply("list_tasks", &other)),
        }
    }

    /// Adds a task to the ordered list on behalf of a named client and returns the whole list.
    #[allow(clippy::too_many_arguments)]
    pub fn add_task(
        &self,
        actor: impl Into<String>,
        id: impl Into<String>,
        title: impl Into<String>,
        stream: Option<String>,
        status: TaskStatus,
        position: Option<usize>,
    ) -> Result<Vec<Task>, SupervisorError> {
        let actor = actor.into();
        if actor.trim().is_empty() {
            return Err(SupervisorError::new("a task change needs a non-empty `actor`"));
        }
        let command = Command::AddTask { actor, id: id.into(), title: title.into(), stream, status, position };
        match self.request(command)? {
            Response::Tasks(tasks) => Ok(tasks),
            other => Err(wrong_reply("add_task", &other)),
        }
    }

    /// Applies a title, stream, status or position change to one task and returns the whole list.
    pub fn update_task(
        &self,
        actor: impl Into<String>,
        id: impl Into<String>,
        update: TaskUpdate,
    ) -> Result<Vec<Task>, SupervisorError> {
        let actor = actor.into();
        if actor.trim().is_empty() {
            return Err(SupervisorError::new("a task change needs a non-empty `actor`"));
        }
        match self.request(Command::UpdateTask { actor, id: id.into(), update })? {
            Response::Tasks(tasks) => Ok(tasks),
            other => Err(wrong_reply("update_task", &other)),
        }
    }

    /// Removes one task from the ordered list and returns the whole list.
    pub fn remove_task(&self, actor: impl Into<String>, id: impl Into<String>) -> Result<Vec<Task>, SupervisorError> {
        let actor = actor.into();
        if actor.trim().is_empty() {
            return Err(SupervisorError::new("a task change needs a non-empty `actor`"));
        }
        match self.request(Command::RemoveTask { actor, id: id.into() })? {
            Response::Tasks(tasks) => Ok(tasks),
            other => Err(wrong_reply("remove_task", &other)),
        }
    }

    /// Reloads the workspace config file, applying new streams, settings and removals live.
    pub fn reload(&self) -> Result<ReloadSummary, SupervisorError> {
        match self.request(Command::Reload)? {
            Response::Reloaded(summary) => Ok(summary),
            other => Err(wrong_reply("reload", &other)),
        }
    }

    /// Subscribes to status changes, agent events and other supervisor reports.
    pub fn subscribe(&self) -> Result<Receiver<SupervisorEvent>, SupervisorError> {
        match self.request(Command::Subscribe)? {
            Response::Subscription(receiver) => Ok(receiver),
            other => Err(wrong_reply("subscribe", &other)),
        }
    }

    fn request(&self, command: Command) -> Result<Response, SupervisorError> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.tx
            .send(Message::Command { command, reply: reply_tx })
            .map_err(|_| SupervisorError::new("the supervisor loop has stopped"))?;
        reply_rx.recv().map_err(|_| SupervisorError::new("the supervisor loop stopped before answering"))?
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        let _ = self.tx.send(Message::Shutdown);
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

fn expect_unit(response: Response, command: &str) -> Result<(), SupervisorError> {
    match response {
        Response::Unit => Ok(()),
        other => Err(wrong_reply(command, &other)),
    }
}

fn wrong_reply(command: &str, response: &Response) -> SupervisorError {
    let kind = match response {
        Response::Unit => "unit",
        Response::Outcome(_) => "an outcome",
        Response::Stream(_) => "a stream",
        Response::Streams(_) => "a stream list",
        Response::Permissions(_) => "a permission list",
        Response::Models(_) => "a model catalog",
        Response::Events(_) => "events",
        Response::Subscription(_) => "a subscription",
        Response::Reloaded(_) => "a reload summary",
        Response::ChiefAccess(_) => "the chief access summary",
        Response::Tasks(_) => "a task list",
    };
    SupervisorError::new(format!("the supervisor answered `{command}` with {kind} instead of its own reply"))
}

fn run_loop(
    receiver: Receiver<Message>,
    tx: Sender<Message>,
    config: SupervisorConfig,
    loaded: Vec<LoadedStream>,
    tasks: Vec<Task>,
) {
    let SupervisorConfig {
        event_ring,
        journal,
        state_dir,
        chief,
        assistant,
        tool_server,
        assistant_tool_server,
        assistant_instructions,
        chief_instructions,
        chief_permissions,
        chief_permission_policy,
        chief_permission_rules,
        resource_sample_interval,
        stream_idle_sleep,
        config_path,
        poweroff_command,
    } = config;
    let mut streams = HashMap::new();
    let mut order = Vec::new();
    for item in loaded {
        let key = item.record.spec.key.clone();
        let mut runtime = StreamRuntime::restore(
            item.record.spec,
            event_ring,
            item.record.exit_code,
            item.record.resume_token,
            item.record.usage,
            item.events,
        );
        if chief.is_some() && chief.as_ref() != Some(&key) {
            runtime.set_status(Status::Sleeping);
        }
        order.push(key.clone());
        streams.insert(key, runtime);
    }
    let config_modified =
        config_path.as_ref().and_then(|path| std::fs::metadata(path).ok()).and_then(|meta| meta.modified().ok());
    let mut state = LoopState {
        event_ring,
        journal: Journal::new(journal),
        state: state_dir.map(StateStore::new),
        chief,
        assistant,
        pending_wakes: Vec::new(),
        tool_server,
        assistant_tool_server,
        assistant_instructions,
        chief_instructions,
        chief_permissions,
        chief_permission_policy,
        chief_permission_rules,
        stream_idle_sleep,
        config_path,
        config_modified,
        poweroff_command,
        next_generation: 0,
        tx,
        backends: HashMap::new(),
        streams,
        order,
        tasks,
        subscribers: Vec::new(),
    };
    let interval = resource_sample_interval.max(Duration::from_millis(1));
    let mut next_tick = Instant::now() + interval;
    loop {
        match receiver.recv_timeout(interval) {
            Ok(Message::Command { command, reply }) => {
                let result = state.handle_command(command);
                let _ = reply.send(result);
            }
            Ok(Message::BackendEvent { key, generation, event }) => state.handle_backend_event(&key, generation, event),
            Ok(Message::Shutdown) => break,
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
        if Instant::now() >= next_tick {
            state.tick();
            next_tick = Instant::now() + interval;
        }
    }
    state.shutdown_sessions();
}

struct LoopState {
    event_ring: usize,
    journal: Journal,
    state: Option<StateStore>,
    chief: Option<StreamKey>,
    assistant: Option<StreamKey>,
    pending_wakes: Vec<String>,
    tool_server: Option<ToolServer>,
    assistant_tool_server: Option<ToolServer>,
    assistant_instructions: Option<String>,
    chief_instructions: Option<String>,
    chief_permissions: PermissionRules,
    chief_permission_policy: ChiefPermissionPolicy,
    chief_permission_rules: Vec<String>,
    stream_idle_sleep: Duration,
    config_path: Option<PathBuf>,
    config_modified: Option<SystemTime>,
    poweroff_command: Option<Vec<String>>,
    next_generation: u64,
    tx: Sender<Message>,
    backends: HashMap<String, Box<dyn AgentBackend>>,
    streams: HashMap<StreamKey, StreamRuntime>,
    order: Vec<StreamKey>,
    tasks: Vec<Task>,
    subscribers: Vec<Sender<SupervisorEvent>>,
}

impl LoopState {
    fn handle_command(&mut self, command: Command) -> Result<Response, SupervisorError> {
        match command {
            Command::RegisterBackend { name, backend } => {
                if name.trim().is_empty() {
                    return Err(SupervisorError::new("a backend needs a non-empty name"));
                }
                if self.backends.contains_key(&name) {
                    return Err(SupervisorError::new(format!("backend `{name}` is already registered")));
                }
                self.backends.insert(name.clone(), backend);
                let pending: Vec<StreamKey> = self
                    .order
                    .iter()
                    .filter(|key| {
                        self.streams.get(*key).is_some_and(|runtime| {
                            runtime.status == Status::Resuming
                                && runtime.session.is_none()
                                && runtime.spec.backend == name
                        })
                    })
                    .cloned()
                    .collect();
                for key in pending {
                    self.resume_stream(&key);
                }
                Ok(Response::Unit)
            }
            Command::AddStream(spec) => self.add_stream(spec).map(|view| Response::Stream(Box::new(view))),
            Command::Send { key, sent_by, action } => {
                self.send_to_stream(&key, &sent_by, action).map(Response::Outcome)
            }
            Command::SetModel { key, model } => self.set_stream_model(&key, model).map(|()| Response::Unit),
            Command::SetGroup { key, group } => {
                self.set_stream_group(&key, group).map(|view| Response::Stream(Box::new(view)))
            }
            Command::SetThinkingLevel { key, level } => {
                self.set_stream_thinking_level(&key, level).map(|()| Response::Unit)
            }
            Command::Answer { key, answered_by, answer } => {
                self.answer_stream(&key, &answered_by, answer).map(|()| Response::Unit)
            }
            Command::Restart(key) => self.restart_stream(&key).map(|view| Response::Stream(Box::new(view))),
            Command::NewSession { key, by } => self.new_session_stream(&key, &by).map(|()| Response::Unit),
            Command::StartStream { key, by } => {
                self.start_stream_on(&key, &by).map(|view| Response::Stream(Box::new(view)))
            }
            Command::StopStream { key, by } => {
                self.stop_stream_on(&key, &by).map(|view| Response::Stream(Box::new(view)))
            }
            Command::Shell { key, command, exclude_from_context } => {
                self.run_command_stream(&key, command, exclude_from_context).map(|()| Response::Unit)
            }
            Command::Notify { from, message } => {
                self.journal.record_notice(&from, &message)?;
                broadcast(&mut self.subscribers, SupervisorEvent::Notice { from, message });
                Ok(Response::Unit)
            }
            Command::Reload => self.reload_config().map(Response::Reloaded),
            Command::ListStreams => {
                let views =
                    self.order.iter().filter_map(|key| self.streams.get(key)).map(StreamRuntime::view).collect();
                Ok(Response::Streams(views))
            }
            Command::ListPermissions => {
                let mut permissions = Vec::new();
                for stream in &self.order {
                    if let Some(runtime) = self.streams.get(stream) {
                        for request in runtime.open_permissions() {
                            permissions.push(OpenPermission { stream: stream.clone(), request: request.clone() });
                        }
                    }
                }
                Ok(Response::Permissions(permissions))
            }
            Command::Stream(key) => {
                let runtime = self.streams.get(&key).ok_or_else(|| unknown_stream(&key))?;
                Ok(Response::Stream(Box::new(runtime.view())))
            }
            Command::AvailableModels(key) => {
                let runtime = self.streams.get(&key).ok_or_else(|| unknown_stream(&key))?;
                let backend = self.backends.get(&runtime.spec.backend).ok_or_else(|| {
                    SupervisorError::new(format!("unknown backend `{}` for stream `{key}`", runtime.spec.backend))
                })?;
                if let Some(message) = runtime.spec.missing_workdir_message() {
                    return Err(SupervisorError::new(message));
                }
                let catalog = backend.available_models(&runtime.spec.workdir).map_err(|error| {
                    SupervisorError::new(format!(
                        "could not list models for stream `{key}` from backend `{}`: {error}",
                        runtime.spec.backend
                    ))
                })?;
                Ok(Response::Models(catalog))
            }
            Command::RecentEvents { key, limit } => {
                let runtime = self.streams.get(&key).ok_or_else(|| unknown_stream(&key))?;
                Ok(Response::Events(runtime.events.recent(limit)))
            }
            Command::ChiefAccess => Ok(Response::ChiefAccess(Box::new(self.build_chief_access()))),
            Command::UpdateChiefAccess { actor, update } => {
                self.update_chief_access(&actor, update).map(|access| Response::ChiefAccess(Box::new(access)))
            }
            Command::ListTasks => Ok(Response::Tasks(self.tasks.clone())),
            Command::AddTask { actor, id, title, stream, status, position } => {
                self.add_task(&actor, &id, &title, stream.as_deref(), status, position).map(Response::Tasks)
            }
            Command::UpdateTask { actor, id, update } => self.update_task(&actor, &id, update).map(Response::Tasks),
            Command::RemoveTask { actor, id } => self.remove_task(&actor, &id).map(Response::Tasks),
            Command::ShutdownHost { actor } => self.shutdown_host(&actor).map(|()| Response::Unit),
            Command::Subscribe => {
                let (sender, receiver) = mpsc::channel();
                self.subscribers.push(sender);
                Ok(Response::Subscription(receiver))
            }
        }
    }

    fn add_task(
        &mut self,
        actor: &str,
        id: &str,
        title: &str,
        stream: Option<&str>,
        status: TaskStatus,
        position: Option<usize>,
    ) -> Result<Vec<Task>, SupervisorError> {
        let next = tasks::add_task(&self.tasks, id, title, stream, status, position).map_err(SupervisorError::new)?;
        let at = position.unwrap_or(self.tasks.len());
        let task =
            next.get(at).cloned().ok_or_else(|| SupervisorError::new("the added task is missing from the list"))?;
        self.commit_tasks("add", actor, next, &task, position)
    }

    fn update_task(&mut self, actor: &str, id: &str, update: TaskUpdate) -> Result<Vec<Task>, SupervisorError> {
        let position = update.position;
        let next = tasks::update_task(&self.tasks, id, update).map_err(SupervisorError::new)?;
        let wanted = id.trim();
        let task = next
            .iter()
            .find(|task| task.id == wanted)
            .cloned()
            .ok_or_else(|| SupervisorError::new(format!("task `{wanted}` is missing after the update")))?;
        self.commit_tasks("update", actor, next, &task, position)
    }

    fn remove_task(&mut self, actor: &str, id: &str) -> Result<Vec<Task>, SupervisorError> {
        let (next, removed) = tasks::remove_task(&self.tasks, id).map_err(SupervisorError::new)?;
        self.commit_tasks("remove", actor, next, &removed, None)
    }

    fn commit_tasks(
        &mut self,
        action: &str,
        actor: &str,
        next: Vec<Task>,
        task: &Task,
        position: Option<usize>,
    ) -> Result<Vec<Task>, SupervisorError> {
        if actor.trim().is_empty() {
            return Err(SupervisorError::new("a task change needs a non-empty `actor`"));
        }
        if let Some(store) = &self.state {
            store.write_tasks(&next)?;
        }
        self.journal.record_task(actor, action, task, position)?;
        self.tasks = next;
        broadcast(&mut self.subscribers, SupervisorEvent::Tasks { tasks: self.tasks.clone() });
        Ok(self.tasks.clone())
    }

    fn build_chief_access(&self) -> ChiefAccess {
        let chief = self.chief.clone();
        let backend_name =
            chief.as_ref().and_then(|key| self.streams.get(key)).map(|runtime| runtime.spec.backend.clone());
        let builtin = backend_name
            .as_deref()
            .and_then(|name| self.backends.get(name))
            .map(|backend| backend.chief_permission_defaults())
            .unwrap_or_default();
        let builtin: PermissionRules = builtin.into();
        let overrides = self.chief_permissions.clone();
        let effective = effective_chief_rules(&builtin, &overrides);
        ChiefAccess {
            chief: chief.map(|key| key.to_string()),
            policy: self.chief_permission_policy.word().to_owned(),
            rules: self.chief_permission_rules.clone(),
            overrides,
            builtin,
            effective,
            config_path: self.config_path.as_ref().map(|path| path.display().to_string()),
        }
    }

    fn shutdown_host(&mut self, actor: &str) -> Result<(), SupervisorError> {
        if actor.trim().is_empty() {
            return Err(SupervisorError::new("powering off the host needs a non-empty `actor`"));
        }
        let attempts = match &self.poweroff_command {
            Some(argv) => vec![argv.clone()],
            None => default_poweroff_commands(),
        };
        self.journal.record_host_shutdown(actor)?;
        run_poweroff(&attempts)
    }

    fn update_chief_access(&mut self, actor: &str, update: ChiefAccessUpdate) -> Result<ChiefAccess, SupervisorError> {
        let Some(path) = self.config_path.clone() else {
            return Err(SupervisorError::new(
                "this supervisor has no config file to edit; start `orch serve --config <path>`",
            ));
        };
        if let Some(chief) = &self.chief
            && let Some(runtime) = self.streams.get(chief)
            && is_busy_status(runtime.status)
        {
            return Err(SupervisorError::new(format!(
                "cannot change chief access while stream `{chief}` is {}; finish or abort its turn first",
                runtime.status.word()
            )));
        }
        let mut workspace = WorkspaceConfig::load(&path).map_err(|error| {
            SupervisorError::new(format!("cannot read config `{}` before editing: {}", path.display(), error.0))
        })?;
        if let Some(policy) = update.policy {
            workspace.chief_permission_policy = policy;
        }
        if let Some(rules) = update.permission_rules {
            if rules.iter().any(|rule| rule.trim().is_empty()) {
                return Err(SupervisorError::new("every `chief.permission_rules` entry must be non-empty"));
            }
            workspace.chief_permission_rules = rules;
        }
        if let Some(overrides) = update.overrides {
            workspace.chief_permissions = overrides;
        }
        // Round-trip through WorkspaceConfig::parse so the exact schema validation applies.
        let text = workspace.to_json_string();
        let validated = WorkspaceConfig::parse(&text)
            .map_err(|error| SupervisorError::new(format!("chief access update is invalid: {}", error.0)))?;
        validated.save(&path).map_err(|error| {
            SupervisorError::new(format!("cannot save chief access to `{}`: {}", path.display(), error.0))
        })?;
        self.reload_config()?;
        self.journal
            .record_chief_access(
                actor,
                self.chief_permission_policy.word(),
                &self.chief_permission_rules,
                &self.chief_permissions,
            )
            .map_err(|error| {
                SupervisorError::new(format!("chief access was saved but could not be journaled: {}", error.0))
            })?;
        Ok(self.build_chief_access())
    }

    fn add_stream(&mut self, spec: StreamSpec) -> Result<StreamView, SupervisorError> {
        if self.streams.contains_key(&spec.key) {
            return Err(SupervisorError::new(format!("stream `{}` already exists", spec.key)));
        }
        let backend = self.backends.get(&spec.backend).ok_or_else(|| {
            SupervisorError::new(format!("unknown backend `{}` for stream `{}`", spec.backend, spec.key))
        })?;
        let missing_workdir = spec.missing_workdir_message();
        if missing_workdir.is_none() {
            let catalog = backend.available_models(&spec.workdir).map_err(|error| {
                SupervisorError::new(format!(
                    "could not list models for stream `{}` from backend `{}`: {error}",
                    spec.key, spec.backend
                ))
            })?;
            if let Err(reason) = catalog.check(&spec.model) {
                return Err(SupervisorError::new(format!(
                    "stream `{}` has an invalid model profile: {reason}",
                    spec.key
                )));
            }
        }
        let mut runtime = StreamRuntime::new(spec.clone(), self.event_ring);
        let mut out = Vec::new();
        let mut logged_for_disk = Vec::new();
        if let Some(message) = missing_workdir {
            runtime.set_status(Status::Crashed);
            let failed = runtime.record(AgentEvent::Failed { message });
            out.push(SupervisorEvent::Agent { key: spec.key.clone(), seq: failed.seq, event: failed.event.clone() });
            out.push(SupervisorEvent::StatusChanged { key: spec.key.clone(), status: Status::Crashed });
            logged_for_disk.push(failed);
        } else if self.uses_sleep() && !self.is_chief(&spec.key) {
            runtime.set_status(Status::Sleeping);
            out.push(SupervisorEvent::StatusChanged { key: spec.key.clone(), status: Status::Sleeping });
        } else {
            let tool_server = self.tool_server_for(&spec.key);
            let instructions = self.instructions_for(&spec.key);
            let permissions = self.permissions_for(&spec.key);
            let permission_profile = self.permission_profile_for(&spec.key);
            let generation = self.next_generation();
            runtime.generation = generation;
            match launch_session(
                &self.backends,
                &self.tx,
                &spec,
                None,
                LaunchOptions { tool_server, instructions, permissions, permission_profile, generation },
            ) {
                Ok(session) => {
                    let token = session.session_token();
                    runtime.session = Some(session);
                    if token.is_some() {
                        runtime.set_resume_token(token);
                    }
                }
                Err(error) => {
                    runtime.set_status(Status::Crashed);
                    let failed = runtime.record(AgentEvent::Failed { message: error.0 });
                    out.push(SupervisorEvent::Agent {
                        key: spec.key.clone(),
                        seq: failed.seq,
                        event: failed.event.clone(),
                    });
                    out.push(SupervisorEvent::StatusChanged { key: spec.key.clone(), status: Status::Crashed });
                    logged_for_disk.push(failed);
                }
            }
        }
        let view = runtime.view();
        let key = spec.key.clone();
        self.streams.insert(key.clone(), runtime);
        self.order.push(key.clone());
        for logged in &logged_for_disk {
            self.persist_event(&key, logged);
        }
        self.persist_record(&key);
        broadcast(&mut self.subscribers, SupervisorEvent::StreamAdded { key });
        for event in out {
            broadcast(&mut self.subscribers, event);
        }
        Ok(view)
    }

    fn tool_server_for(&self, key: &StreamKey) -> Option<ToolServer> {
        if self.chief.as_ref() == Some(key) {
            self.tool_server.clone()
        } else if self.assistant.as_ref() == Some(key) {
            self.assistant_tool_server.clone()
        } else {
            None
        }
    }

    fn instructions_for(&self, key: &StreamKey) -> Option<String> {
        if self.chief.as_ref() == Some(key) {
            self.chief_instructions.clone()
        } else if self.assistant.as_ref() == Some(key) {
            self.assistant_instructions.clone()
        } else {
            None
        }
    }

    fn permissions_for(&self, key: &StreamKey) -> PermissionRules {
        if self.chief.as_ref() == Some(key) { self.chief_permissions.clone() } else { PermissionRules::default() }
    }

    fn permission_profile_for(&self, key: &StreamKey) -> PermissionProfile {
        if self.chief.as_ref() == Some(key) {
            PermissionProfile::Chief
        } else if self.assistant.as_ref() == Some(key) {
            PermissionProfile::Assistant
        } else {
            PermissionProfile::Standard
        }
    }

    fn uses_sleep(&self) -> bool {
        self.chief.is_some()
    }

    fn is_chief(&self, key: &StreamKey) -> bool {
        self.chief.as_ref() == Some(key)
    }

    fn next_generation(&mut self) -> u64 {
        self.next_generation = self.next_generation.saturating_add(1);
        self.next_generation
    }

    /// Launches the agent process of a sleeping stream, keeping its resume token when supported.
    fn launch_runtime_session(&mut self, key: &StreamKey) -> Result<(), SupervisorError> {
        let tool_server = self.tool_server_for(key);
        let instructions = self.instructions_for(key);
        let permissions = self.permissions_for(key);
        let permission_profile = self.permission_profile_for(key);
        let generation = self.next_generation();
        let mut out = Vec::new();
        let mut logged_for_disk = Vec::new();
        let result = (|| -> Result<(), SupervisorError> {
            let runtime = self.streams.get_mut(key).ok_or_else(|| unknown_stream(key))?;
            if runtime.session.is_some() {
                return Ok(());
            }
            let spec = runtime.spec.clone();
            let supports_resume = self.backends.get(&spec.backend).is_some_and(|backend| backend.supports_resume());
            let resume = if supports_resume { runtime.resume_token() } else { None };
            runtime.generation = generation;
            match launch_session(
                &self.backends,
                &self.tx,
                &spec,
                resume,
                LaunchOptions { tool_server, instructions, permissions, permission_profile, generation },
            ) {
                Ok(session) => {
                    let token = session.session_token();
                    runtime.session = Some(session);
                    if token.is_some() {
                        runtime.set_resume_token(token);
                    }
                    runtime.clear_waiting("the stream was started anew");
                    runtime.clear_pending_prompts();
                    runtime.exit_code = None;
                    runtime.touch(Instant::now());
                    if runtime.set_status(Status::Idle) {
                        out.push(SupervisorEvent::StatusChanged { key: key.clone(), status: Status::Idle });
                    }
                    Ok(())
                }
                Err(error) => {
                    runtime.set_status(Status::Crashed);
                    let failed = runtime.record(AgentEvent::Failed { message: error.0.clone() });
                    out.push(SupervisorEvent::Agent { key: key.clone(), seq: failed.seq, event: failed.event.clone() });
                    out.push(SupervisorEvent::StatusChanged { key: key.clone(), status: Status::Crashed });
                    logged_for_disk.push(failed);
                    Err(error)
                }
            }
        })();
        for logged in &logged_for_disk {
            self.persist_event(key, logged);
        }
        self.persist_record(key);
        for event in out {
            broadcast(&mut self.subscribers, event);
        }
        result
    }

    fn start_stream_on(&mut self, key: &StreamKey, by: &str) -> Result<StreamView, SupervisorError> {
        {
            let runtime = self.streams.get(key).ok_or_else(|| unknown_stream(key))?;
            match runtime.status {
                Status::Sleeping => {}
                Status::Crashed => {
                    return Err(SupervisorError::new(format!(
                        "stream `{key}` is crashed; restart it before starting it"
                    )));
                }
                Status::Resuming => {
                    return Err(SupervisorError::new(format!(
                        "stream `{key}` is resuming; wait for its first event before starting it"
                    )));
                }
                status => {
                    return Err(SupervisorError::new(format!(
                        "stream `{key}` is already running (status: {})",
                        status.word()
                    )));
                }
            }
        }
        self.launch_runtime_session(key)?;
        if by != "person" {
            self.journal.record_send(key, "start_stream", "", by)?;
        }
        let view = self.streams.get(key).ok_or_else(|| unknown_stream(key))?.view();
        Ok(view)
    }

    fn stop_stream_on(&mut self, key: &StreamKey, by: &str) -> Result<StreamView, SupervisorError> {
        self.stop_stream_internal(key, Some(by))
    }

    fn stop_stream_internal(&mut self, key: &StreamKey, by: Option<&str>) -> Result<StreamView, SupervisorError> {
        if self.is_chief(key) {
            return Err(SupervisorError::new("the chief stream always stays running and cannot be stopped"));
        }
        let session = {
            let runtime = self.streams.get_mut(key).ok_or_else(|| unknown_stream(key))?;
            match runtime.status {
                Status::Sleeping => {
                    return Err(SupervisorError::new(format!("stream `{key}` is already sleeping")));
                }
                Status::Working | Status::WaitingForPermission => {
                    return Err(SupervisorError::new(format!(
                        "stream `{key}` is busy (status: {}); abort the turn before stopping it",
                        runtime.status.word()
                    )));
                }
                Status::Crashed => {
                    return Err(SupervisorError::new(format!(
                        "stream `{key}` is crashed; restart it before stopping it"
                    )));
                }
                Status::Resuming => {
                    return Err(SupervisorError::new(format!(
                        "stream `{key}` is resuming; wait for its first event before stopping it"
                    )));
                }
                Status::Idle => {}
            }
            let session = runtime.session.take();
            runtime.clear_waiting("the stream was stopped");
            runtime.clear_pending_prompts();
            runtime.clear_resources();
            runtime.clear_reasoning();
            runtime.exit_code = None;
            runtime.set_status(Status::Sleeping);
            session
        };
        if let Some(mut session) = session {
            let _ = session.shutdown();
        }
        if let Some(by) = by.filter(|by| *by != "person") {
            self.journal.record_send(key, "stop_stream", "", by)?;
        }
        self.persist_record(key);
        broadcast(&mut self.subscribers, SupervisorEvent::StatusChanged { key: key.clone(), status: Status::Sleeping });
        broadcast(&mut self.subscribers, SupervisorEvent::ResourcesChanged { key: key.clone(), resources: None });
        broadcast(
            &mut self.subscribers,
            SupervisorEvent::Reasoning { key: key.clone(), reasoning: None, finished: false },
        );
        let view = self.streams.get(key).ok_or_else(|| unknown_stream(key))?.view();
        Ok(view)
    }

    fn poll_config_file(&mut self) {
        let Some(path) = self.config_path.clone() else {
            return;
        };
        let modified = std::fs::metadata(&path).ok().and_then(|meta| meta.modified().ok());
        if modified == self.config_modified {
            return;
        }
        self.config_modified = modified;
        if let Err(error) = self.reload_config() {
            broadcast(
                &mut self.subscribers,
                SupervisorEvent::Notice {
                    from: "supervisor".to_owned(),
                    message: format!("config reload failed: {}", error.0),
                },
            );
        }
    }

    fn reload_config(&mut self) -> Result<ReloadSummary, SupervisorError> {
        let Some(path) = self.config_path.clone() else {
            return Err(SupervisorError::new(
                "this supervisor has no config file to reload; start `orch serve --config <path>`",
            ));
        };
        let root = path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
        let root_abs = std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf());
        let mut workspace = WorkspaceConfig::load(&path)
            .map_err(|error| SupervisorError::new(format!("cannot reload config `{}`: {}", path.display(), error.0)))?;
        let new_chief = ensure_chief(&mut workspace, &root_abs).map_err(|error| {
            SupervisorError::new(format!("cannot prepare the chief stream from `{}`: {error}", path.display()))
        })?;
        if let Some(old) = &self.chief
            && old != &new_chief
        {
            return Err(SupervisorError::new(format!(
                "changing `chief.stream` from `{old}` to `{new_chief}` requires a supervisor restart"
            )));
        }
        let assistant_configured = self.assistant.is_some()
            || workspace.assistant.is_some()
            || workspace.streams.iter().any(|spec| spec.key.as_str() == "assistant");
        let new_assistant = if assistant_configured {
            let key = ensure_assistant(&mut workspace, &root_abs).map_err(|error| {
                SupervisorError::new(format!("cannot prepare the assistant stream from `{}`: {error}", path.display()))
            })?;
            if let Some(old) = &self.assistant
                && old != &key
            {
                return Err(SupervisorError::new(format!(
                    "changing `assistant.stream` from `{old}` to `{key}` requires a supervisor restart"
                )));
            }
            Some(key)
        } else {
            None
        };
        let new_assistant_instructions = new_assistant.as_ref().map(|_| assistant_system_prompt(&workspace, &root_abs));
        let assistant_changed = new_assistant_instructions != self.assistant_instructions;
        if assistant_changed
            && let Some(key) = &new_assistant
            && let Some(runtime) = self.streams.get(key)
            && is_busy_status(runtime.status)
        {
            return Err(SupervisorError::new(format!(
                "cannot apply changed assistant settings while stream `{key}` is {}; finish or abort its turn first",
                runtime.status.word()
            )));
        }
        let new_instructions = Some(chief_system_prompt(&workspace));
        let new_policy = workspace.chief_permission_policy;
        let new_rules = workspace.chief_permission_rules.clone();
        let new_permissions = workspace.chief_permissions.clone();
        let new_idle_sleep = workspace
            .idle_sleep_seconds
            .map(Duration::from_secs)
            .unwrap_or_else(|| SupervisorConfig::default().stream_idle_sleep);
        let chief_changed = new_instructions != self.chief_instructions || new_permissions != self.chief_permissions;
        if chief_changed
            && let Some(runtime) = self.streams.get(&new_chief)
            && is_busy_status(runtime.status)
        {
            return Err(SupervisorError::new(format!(
                "cannot apply changed chief settings while stream `{new_chief}` is {}; finish or abort its turn first",
                runtime.status.word()
            )));
        }
        let new_by_key: HashMap<StreamKey, &StreamSpec> =
            workspace.streams.iter().map(|spec| (spec.key.clone(), spec)).collect();
        let removed: Vec<StreamKey> = self.order.iter().filter(|key| !new_by_key.contains_key(*key)).cloned().collect();
        for key in &removed {
            if let Some(runtime) = self.streams.get(key)
                && is_busy_status(runtime.status)
            {
                return Err(SupervisorError::new(format!(
                    "cannot remove stream `{key}` while it is {}; finish or abort its turn first",
                    runtime.status.word()
                )));
            }
        }
        for spec in &workspace.streams {
            let existing = self.streams.get(&spec.key);
            let spec_relaunch = existing
                .is_some_and(|runtime| runtime.spec.workdir != spec.workdir || runtime.spec.backend != spec.backend);
            if spec_relaunch
                && let Some(runtime) = existing
                && is_busy_status(runtime.status)
            {
                return Err(SupervisorError::new(format!(
                    "cannot change workdir or backend of stream `{}` while it is {}; finish or abort its turn first",
                    spec.key,
                    runtime.status.word()
                )));
            }
            let needs_check = match existing {
                None => true,
                Some(runtime) => spec_relaunch || runtime.spec.model != spec.model,
            };
            if needs_check {
                if let Some(message) = spec.missing_workdir_message() {
                    return Err(SupervisorError::new(message));
                }
                let backend = self.backends.get(&spec.backend).ok_or_else(|| {
                    SupervisorError::new(format!("unknown backend `{}` for stream `{}`", spec.backend, spec.key))
                })?;
                let catalog = backend.available_models(&spec.workdir).map_err(|error| {
                    SupervisorError::new(format!(
                        "could not list models for stream `{}` from backend `{}`: {error}",
                        spec.key, spec.backend
                    ))
                })?;
                if let Err(reason) = catalog.check(&spec.model) {
                    return Err(SupervisorError::new(format!(
                        "stream `{}` has an invalid model profile: {reason}",
                        spec.key
                    )));
                }
            }
        }
        if self.chief.is_none() {
            self.chief = Some(new_chief.clone());
        }
        if self.assistant.is_none()
            && let Some(key) = &new_assistant
        {
            self.assistant = Some(key.clone());
        }
        let mut summary = ReloadSummary::default();
        let policy_changed = new_policy != self.chief_permission_policy;
        let rules_changed = new_rules != self.chief_permission_rules;
        if chief_changed {
            self.chief_instructions = new_instructions;
            self.chief_permissions = new_permissions;
        }
        if assistant_changed {
            self.assistant_instructions = new_assistant_instructions;
        }
        if policy_changed {
            self.chief_permission_policy = new_policy;
            update_tool_server_policy(&mut self.tool_server, new_policy);
        }
        if rules_changed {
            self.chief_permission_rules = new_rules;
        }
        self.stream_idle_sleep = new_idle_sleep;
        for key in removed {
            let mut runtime = self.streams.remove(&key).ok_or_else(|| unknown_stream(&key))?;
            if let Some(mut session) = runtime.session.take() {
                let _ = session.shutdown();
            }
            if let Some(store) = &self.state {
                store.remove_record(&key)?;
            }
            broadcast(&mut self.subscribers, SupervisorEvent::StreamRemoved { key: key.clone() });
            summary.removed.push(key);
        }
        let specs = workspace.streams.clone();
        let mut chief_relaunched = false;
        for spec in &specs {
            let generation = self.next_generation();
            let tool_server = self.tool_server_for(&spec.key);
            let instructions = self.instructions_for(&spec.key);
            let permissions = self.permissions_for(&spec.key);
            let permission_profile = self.permission_profile_for(&spec.key);
            let mut out_events = Vec::new();
            let mut logged_failed = None;
            {
                let Some(runtime) = self.streams.get_mut(&spec.key) else {
                    continue;
                };
                let old_spec = runtime.spec.clone();
                let relaunch = old_spec.workdir != spec.workdir || old_spec.backend != spec.backend;
                let model_changed = old_spec.model != spec.model;
                let label_changed = old_spec.label != spec.label;
                let group_changed = old_spec.group != spec.group;
                if !relaunch && !model_changed && !label_changed && !group_changed {
                    continue;
                }
                let mut updated = false;
                if model_changed && !relaunch {
                    if let Some(session) = runtime.session.as_mut() {
                        session.set_model(spec.model.clone()).map_err(|error| {
                            SupervisorError::new(format!(
                                "stream `{}` refused model `{}`: {error}",
                                spec.key, spec.model.model
                            ))
                        })?;
                    }
                    runtime.spec.model = spec.model.clone();
                    out_events.push(SupervisorEvent::ModelChanged { key: spec.key.clone(), model: spec.model.clone() });
                    updated = true;
                }
                if label_changed {
                    runtime.spec.label = spec.label.clone();
                    updated = true;
                }
                if group_changed {
                    runtime.spec.group = spec.group.clone();
                    updated = true;
                }
                if relaunch {
                    if old_spec.backend != spec.backend {
                        runtime.set_resume_token(None);
                    }
                    runtime.spec = spec.clone();
                    updated = true;
                    if model_changed {
                        out_events
                            .push(SupervisorEvent::ModelChanged { key: spec.key.clone(), model: spec.model.clone() });
                    }
                    if runtime.status == Status::Idle && runtime.session.is_some() {
                        if let Some(mut old_session) = runtime.session.take() {
                            let _ = old_session.shutdown();
                        }
                        let supports_resume =
                            self.backends.get(&spec.backend).is_some_and(|backend| backend.supports_resume());
                        let resume = if supports_resume { runtime.resume_token() } else { None };
                        runtime.generation = generation;
                        match launch_session(
                            &self.backends,
                            &self.tx,
                            spec,
                            resume,
                            LaunchOptions { tool_server, instructions, permissions, permission_profile, generation },
                        ) {
                            Ok(session) => {
                                let token = session.session_token();
                                runtime.session = Some(session);
                                if token.is_some() {
                                    runtime.set_resume_token(token);
                                }
                            }
                            Err(error) => {
                                runtime.set_status(Status::Crashed);
                                let failed = runtime.record(AgentEvent::Failed { message: error.0 });
                                out_events.push(SupervisorEvent::Agent {
                                    key: spec.key.clone(),
                                    seq: failed.seq,
                                    event: failed.event.clone(),
                                });
                                out_events.push(SupervisorEvent::StatusChanged {
                                    key: spec.key.clone(),
                                    status: Status::Crashed,
                                });
                                logged_failed = Some(failed);
                            }
                        }
                    }
                    if spec.key == new_chief && chief_changed {
                        chief_relaunched = true;
                    }
                }
                if updated {
                    summary.updated.push(spec.key.clone());
                    out_events.push(SupervisorEvent::StreamUpdated { key: spec.key.clone() });
                }
            }
            if let Some(logged) = logged_failed {
                self.persist_event(&spec.key, &logged);
            }
            self.persist_record(&spec.key);
            for event in out_events {
                broadcast(&mut self.subscribers, event);
            }
        }
        for spec in &specs {
            if !self.streams.contains_key(&spec.key) {
                self.add_stream(spec.clone())?;
                summary.added.push(spec.key.clone());
            }
        }
        if chief_changed && !chief_relaunched {
            let key = new_chief.clone();
            let generation = self.next_generation();
            let tool_server = self.tool_server_for(&key);
            let instructions = self.instructions_for(&key);
            let permissions = self.permissions_for(&key);
            let permission_profile = self.permission_profile_for(&key);
            let mut out_events = Vec::new();
            let mut logged_failed = None;
            if let Some(runtime) = self.streams.get_mut(&key)
                && runtime.status == Status::Idle
                && runtime.session.is_some()
            {
                if let Some(mut old_session) = runtime.session.take() {
                    let _ = old_session.shutdown();
                }
                let supports_resume =
                    self.backends.get(&runtime.spec.backend).is_some_and(|backend| backend.supports_resume());
                let resume = if supports_resume { runtime.resume_token() } else { None };
                let spec = runtime.spec.clone();
                runtime.generation = generation;
                match launch_session(
                    &self.backends,
                    &self.tx,
                    &spec,
                    resume,
                    LaunchOptions { tool_server, instructions, permissions, permission_profile, generation },
                ) {
                    Ok(session) => {
                        let token = session.session_token();
                        runtime.session = Some(session);
                        if token.is_some() {
                            runtime.set_resume_token(token);
                        }
                    }
                    Err(error) => {
                        runtime.set_status(Status::Crashed);
                        let failed = runtime.record(AgentEvent::Failed { message: error.0 });
                        out_events.push(SupervisorEvent::Agent {
                            key: key.clone(),
                            seq: failed.seq,
                            event: failed.event.clone(),
                        });
                        out_events.push(SupervisorEvent::StatusChanged { key: key.clone(), status: Status::Crashed });
                        logged_failed = Some(failed);
                    }
                }
            }
            if let Some(logged) = logged_failed {
                self.persist_event(&key, &logged);
            }
            if chief_changed && !summary.updated.contains(&key) {
                summary.updated.push(key.clone());
            }
            self.persist_record(&key);
            for event in out_events {
                broadcast(&mut self.subscribers, event);
            }
        }
        self.order = specs.iter().map(|spec| spec.key.clone()).filter(|key| self.streams.contains_key(key)).collect();
        let modified = std::fs::metadata(&path).ok().and_then(|meta| meta.modified().ok());
        self.config_modified = modified;
        for key in &self.order {
            self.persist_record(key);
        }
        Ok(summary)
    }

    fn tick(&mut self) {
        let now = Instant::now();
        self.sample_resources(now);
        self.poll_config_file();
        let Some(chief) = self.chief.clone() else {
            return;
        };
        let timeout = self.stream_idle_sleep;
        if timeout.is_zero() {
            return;
        }
        let expired: Vec<StreamKey> = self
            .order
            .iter()
            .filter(|key| {
                *key != &chief
                    && self.streams.get(*key).is_some_and(|runtime| {
                        runtime.status == Status::Idle
                            && runtime.session.is_some()
                            && now.saturating_duration_since(runtime.last_active) >= timeout
                    })
            })
            .cloned()
            .collect();
        for key in expired {
            let _ = self.stop_stream_internal(&key, None);
        }
    }

    fn new_session_stream(&mut self, key: &StreamKey, by: &str) -> Result<(), SupervisorError> {
        {
            let runtime = self.streams.get_mut(key).ok_or_else(|| unknown_stream(key))?;
            match runtime.status {
                Status::Working | Status::WaitingForPermission => {
                    return Err(SupervisorError::new(format!(
                        "stream `{key}` is busy (status: {}); abort or wait for the turn to end before starting a new session",
                        runtime.status.word()
                    )));
                }
                Status::Crashed => {
                    return Err(SupervisorError::new(format!(
                        "stream `{key}` is crashed; restart it before starting a new session"
                    )));
                }
                Status::Resuming => {
                    return Err(SupervisorError::new(format!(
                        "stream `{key}` is resuming; wait for its first event before starting a new session"
                    )));
                }
                Status::Sleeping => {
                    runtime.begin_new_session(None);
                }
                Status::Idle => {
                    let session = runtime.session.as_mut().ok_or_else(|| no_session(key))?;
                    session.new_session().map_err(|error| {
                        SupervisorError::new(format!("stream `{key}` refused the new session: {error}"))
                    })?;
                    let token = session.session_token();
                    runtime.begin_new_session(token);
                }
            }
        }
        if by != "person" {
            self.journal.record_send(key, "new_session", "", by)?;
        }
        if let Some(store) = &self.state {
            store.reset_log(key)?;
        }
        self.persist_record(key);
        broadcast(&mut self.subscribers, SupervisorEvent::SessionReset { key: key.clone() });
        broadcast(
            &mut self.subscribers,
            SupervisorEvent::Reasoning { key: key.clone(), reasoning: None, finished: false },
        );
        self.flush_pending_wakes();
        Ok(())
    }

    fn run_command_stream(
        &mut self,
        key: &StreamKey,
        command: String,
        exclude_from_context: bool,
    ) -> Result<(), SupervisorError> {
        let command = command.trim().to_owned();
        if command.is_empty() {
            return Err(SupervisorError::new("a terminal command cannot be empty"));
        }
        let sleeping = self.streams.get(key).is_some_and(|runtime| runtime.status == Status::Sleeping);
        if sleeping {
            self.launch_runtime_session(key)?;
        }
        let mut out = Vec::new();
        let mut logged_for_disk = Vec::new();
        let failure = {
            let runtime = self.streams.get_mut(key).ok_or_else(|| unknown_stream(key))?;
            match runtime.status {
                Status::Crashed => {
                    return Err(SupervisorError::new(format!(
                        "stream `{key}` is crashed; restart it before running a terminal command"
                    )));
                }
                Status::Resuming => {
                    return Err(SupervisorError::new(format!(
                        "stream `{key}` is resuming; wait for its first event before running a terminal command"
                    )));
                }
                Status::Sleeping => {
                    return Err(SupervisorError::new(format!(
                        "stream `{key}` is sleeping; start it before running a terminal command"
                    )));
                }
                _ => {}
            }
            runtime.touch(Instant::now());
            let logged = runtime.record(AgentEvent::Command { command: command.clone(), exclude_from_context });
            out.push(SupervisorEvent::Agent { key: key.clone(), seq: logged.seq, event: logged.event.clone() });
            logged_for_disk.push(logged);
            let Some(session) = runtime.session.as_mut() else {
                return Err(no_session(key));
            };
            let failure = session.run_command(command, exclude_from_context).err();
            if let Some(error) = &failure {
                let failed = runtime.record(AgentEvent::Failed {
                    message: format!("could not run terminal command on stream `{key}`: {}", error.0),
                });
                out.push(SupervisorEvent::Agent { key: key.clone(), seq: failed.seq, event: failed.event.clone() });
                logged_for_disk.push(failed);
            }
            failure
        };
        for logged in &logged_for_disk {
            self.persist_event(key, logged);
        }
        self.persist_record(key);
        for event in out {
            broadcast(&mut self.subscribers, event);
        }
        if let Some(error) = failure {
            return Err(SupervisorError::new(format!("stream `{key}` refused the terminal command: {}", error.0)));
        }
        Ok(())
    }

    fn sample_resources(&mut self, now: Instant) {
        let order = self.order.clone();
        let mut changed = Vec::new();
        for key in &order {
            let Some(runtime) = self.streams.get_mut(key) else {
                continue;
            };
            let before = runtime.resources;
            let after = runtime.sample_resources(now);
            if after != before {
                changed.push((key.clone(), after));
            }
        }
        for (key, resources) in changed {
            broadcast(&mut self.subscribers, SupervisorEvent::ResourcesChanged { key, resources });
        }
    }

    fn persist_record(&self, key: &StreamKey) {
        let (Some(store), Some(runtime)) = (&self.state, self.streams.get(key)) else {
            return;
        };
        let order = self.order.iter().position(|known| known == key).unwrap_or(0);
        let record = StreamRecord {
            spec: runtime.spec.clone(),
            status: runtime.status,
            exit_code: runtime.exit_code,
            resume_token: runtime.resume_token.clone(),
            usage: runtime.usage.clone(),
            order,
        };
        let _ = store.write_record(&record);
    }

    fn persist_event(&self, key: &StreamKey, logged: &LoggedEvent) {
        if let Some(store) = &self.state {
            let _ = store.append_event(key, logged);
        }
    }

    fn resume_stream(&mut self, key: &StreamKey) {
        let mut out = Vec::new();
        let mut logged_for_disk = Vec::new();
        let tool_server = self.tool_server_for(key);
        let instructions = self.instructions_for(key);
        let permissions = self.permissions_for(key);
        let permission_profile = self.permission_profile_for(key);
        let generation = self.next_generation();
        {
            let Some(runtime) = self.streams.get_mut(key) else {
                return;
            };
            if runtime.status != Status::Resuming || runtime.session.is_some() {
                return;
            }
            let spec = runtime.spec.clone();
            let supports_resume = self.backends.get(&spec.backend).is_some_and(|backend| backend.supports_resume());
            if let Some(message) = spec.missing_workdir_message() {
                runtime.set_status(Status::Crashed);
                let failed = runtime.record(AgentEvent::Failed { message });
                out.push(SupervisorEvent::Agent { key: key.clone(), seq: failed.seq, event: failed.event.clone() });
                out.push(SupervisorEvent::StatusChanged { key: key.clone(), status: Status::Crashed });
                logged_for_disk.push(failed);
            } else {
                let resume = if supports_resume { runtime.resume_token() } else { None };
                runtime.generation = generation;
                match launch_session(
                    &self.backends,
                    &self.tx,
                    &spec,
                    resume,
                    LaunchOptions { tool_server, instructions, permissions, permission_profile, generation },
                ) {
                    Ok(session) => {
                        let token = session.session_token();
                        runtime.session = Some(session);
                        if token.is_some() {
                            runtime.set_resume_token(token);
                        }
                    }
                    Err(error) => {
                        runtime.set_status(Status::Crashed);
                        let failed = runtime.record(AgentEvent::Failed { message: error.0 });
                        out.push(SupervisorEvent::Agent {
                            key: key.clone(),
                            seq: failed.seq,
                            event: failed.event.clone(),
                        });
                        out.push(SupervisorEvent::StatusChanged { key: key.clone(), status: Status::Crashed });
                        logged_for_disk.push(failed);
                    }
                }
            }
        }
        for logged in &logged_for_disk {
            self.persist_event(key, logged);
        }
        self.persist_record(key);
        for event in out {
            broadcast(&mut self.subscribers, event);
        }
    }

    fn send_to_stream(
        &mut self,
        key: &StreamKey,
        sent_by: &str,
        action: SendCommand,
    ) -> Result<SendOutcome, SupervisorError> {
        let action_word = match &action {
            SendCommand::Prompt(_) => "prompt",
            SendCommand::Steer(_) => "steer",
            SendCommand::Abort => "abort",
        };
        let action_text = match &action {
            SendCommand::Prompt(text) | SendCommand::Steer(text) => text.clone(),
            SendCommand::Abort => String::new(),
        };
        let mut out = Vec::new();
        let mut logged_for_disk = Vec::new();
        let wake = matches!(&action, SendCommand::Prompt(_))
            && self.streams.get(key).is_some_and(|runtime| runtime.status == Status::Sleeping);
        if wake {
            self.launch_runtime_session(key)?;
        }
        let outcome = {
            let runtime = self.streams.get_mut(key).ok_or_else(|| unknown_stream(key))?;
            runtime.touch(Instant::now());
            match action {
                SendCommand::Prompt(text) => match runtime.status {
                    Status::Crashed => {
                        return Err(SupervisorError::new(format!(
                            "stream `{key}` is crashed; restart it before sending a prompt"
                        )));
                    }
                    Status::Resuming => {
                        return Err(SupervisorError::new(format!(
                            "stream `{key}` is resuming; wait for its first event before sending a prompt"
                        )));
                    }
                    Status::Sleeping => {
                        return Err(SupervisorError::new(format!(
                            "stream `{key}` is sleeping; start it before sending a prompt"
                        )));
                    }
                    Status::Idle => {
                        let session = runtime.session.as_mut().ok_or_else(|| no_session(key))?;
                        session.prompt(text.clone()).map_err(|error| {
                            SupervisorError::new(format!("stream `{key}` refused the prompt: {error}"))
                        })?;
                        let logged = runtime.record(AgentEvent::Prompt { sent_by: sent_by.to_owned(), text });
                        out.push(SupervisorEvent::Agent {
                            key: key.clone(),
                            seq: logged.seq,
                            event: logged.event.clone(),
                        });
                        logged_for_disk.push(logged);
                        if runtime.set_status(Status::Working) {
                            out.push(SupervisorEvent::StatusChanged { key: key.clone(), status: Status::Working });
                        }
                        SendOutcome::Started
                    }
                    Status::Working | Status::WaitingForPermission => {
                        if runtime.pending_prompt_count() >= MAX_QUEUED_PROMPTS {
                            return Err(SupervisorError::new(format!(
                                "stream `{key}` already has {MAX_QUEUED_PROMPTS} queued prompts"
                            )));
                        }
                        runtime.pending_prompt(text.clone());
                        let logged = runtime.record(AgentEvent::Prompt { sent_by: sent_by.to_owned(), text });
                        out.push(SupervisorEvent::Agent {
                            key: key.clone(),
                            seq: logged.seq,
                            event: logged.event.clone(),
                        });
                        logged_for_disk.push(logged);
                        SendOutcome::Queued
                    }
                },
                SendCommand::Steer(text) => match runtime.status {
                    Status::Idle | Status::Sleeping => {
                        return Err(SupervisorError::new(format!(
                            "stream `{key}` is {0}; there is no running turn to steer",
                            runtime.status.word()
                        )));
                    }
                    Status::Crashed => {
                        return Err(SupervisorError::new(format!(
                            "stream `{key}` is crashed; restart it before steering"
                        )));
                    }
                    Status::Resuming => {
                        return Err(SupervisorError::new(format!(
                            "stream `{key}` is resuming; wait for its first event before steering"
                        )));
                    }
                    Status::Working | Status::WaitingForPermission => {
                        let session = runtime.session.as_mut().ok_or_else(|| no_session(key))?;
                        session.steer(text.clone()).map_err(|error| {
                            SupervisorError::new(format!("stream `{key}` refused the steering message: {error}"))
                        })?;
                        let logged = runtime.record(AgentEvent::Prompt { sent_by: sent_by.to_owned(), text });
                        out.push(SupervisorEvent::Agent {
                            key: key.clone(),
                            seq: logged.seq,
                            event: logged.event.clone(),
                        });
                        logged_for_disk.push(logged);
                        SendOutcome::Steered
                    }
                },
                SendCommand::Abort => match runtime.status {
                    Status::Idle | Status::Resuming | Status::Sleeping => SendOutcome::Idle,
                    Status::Crashed => {
                        return Err(SupervisorError::new(format!(
                            "stream `{key}` is crashed; there is no running turn to abort"
                        )));
                    }
                    Status::Working | Status::WaitingForPermission => {
                        let session = runtime.session.as_mut().ok_or_else(|| no_session(key))?;
                        session.abort().map_err(|error| {
                            SupervisorError::new(format!("stream `{key}` refused the abort: {error}"))
                        })?;
                        if !runtime.open_permissions().is_empty() {
                            runtime.clear_open_permissions("cancelled by abort");
                            let restored = runtime.restore_after_permissions();
                            out.push(SupervisorEvent::StatusChanged { key: key.clone(), status: restored });
                        }
                        SendOutcome::Aborted
                    }
                },
            }
        };
        if sent_by != "person" {
            self.journal.record_send(key, action_word, &action_text, sent_by)?;
        }
        for logged in &logged_for_disk {
            self.persist_event(key, logged);
        }
        self.persist_record(key);
        for event in out {
            broadcast(&mut self.subscribers, event);
        }
        Ok(outcome)
    }

    fn set_stream_group(&mut self, key: &StreamKey, group: Option<String>) -> Result<StreamView, SupervisorError> {
        let group = match group {
            Some(name) => {
                let trimmed = name.trim();
                if trimmed.is_empty() {
                    return Err(SupervisorError::new(
                        "a group name must not be empty; omit `group` to remove the stream from its group",
                    ));
                }
                Some(trimmed.to_owned())
            }
            None => None,
        };
        if !self.streams.contains_key(key) {
            return Err(unknown_stream(key));
        }
        let Some(path) = self.config_path.clone() else {
            return Err(SupervisorError::new(
                "this supervisor has no config file to edit; start `orch serve --config <path>`",
            ));
        };
        let mut workspace = WorkspaceConfig::load(&path).map_err(|error| {
            SupervisorError::new(format!("cannot read config `{}` before editing: {}", path.display(), error.0))
        })?;
        let Some(spec) = workspace.streams.iter_mut().find(|spec| &spec.key == key) else {
            return Err(SupervisorError::new(format!(
                "stream `{key}` has no row in `{}` to assign a group; add a stream row to the config",
                path.display()
            )));
        };
        spec.group = group.clone();
        let text = workspace.to_json_string();
        let validated = WorkspaceConfig::parse(&text)
            .map_err(|error| SupervisorError::new(format!("group update is invalid: {}", error.0)))?;
        validated
            .save(&path)
            .map_err(|error| SupervisorError::new(format!("cannot save group to `{}`: {}", path.display(), error.0)))?;
        self.config_modified = std::fs::metadata(&path).ok().and_then(|meta| meta.modified().ok());
        if let Some(runtime) = self.streams.get_mut(key) {
            runtime.spec.group = group;
        }
        self.persist_record(key);
        broadcast(&mut self.subscribers, SupervisorEvent::StreamUpdated { key: key.clone() });
        self.streams.get(key).map(StreamRuntime::view).ok_or_else(|| unknown_stream(key))
    }

    fn set_stream_model(&mut self, key: &StreamKey, model: ModelChoice) -> Result<(), SupervisorError> {
        let mut out = Vec::new();
        {
            let runtime = self.streams.get_mut(key).ok_or_else(|| unknown_stream(key))?;
            if runtime.status == Status::Crashed {
                return Err(SupervisorError::new(format!(
                    "stream `{key}` is crashed; restart it before changing its model"
                )));
            }
            if runtime.status == Status::Resuming {
                return Err(SupervisorError::new(format!(
                    "stream `{key}` is resuming; wait for its first event before changing its model"
                )));
            }
            if let Some(session) = runtime.session.as_mut() {
                session.set_model(model.clone()).map_err(|error| {
                    SupervisorError::new(format!("stream `{key}` refused model `{}`: {error}", model.model))
                })?;
            }
            if runtime.spec.model != model {
                runtime.spec.model = model.clone();
                out.push(SupervisorEvent::ModelChanged { key: key.clone(), model });
            }
        }
        self.persist_record(key);
        for event in out {
            broadcast(&mut self.subscribers, event);
        }
        Ok(())
    }

    fn set_stream_thinking_level(&mut self, key: &StreamKey, level: String) -> Result<(), SupervisorError> {
        {
            let runtime = self.streams.get_mut(key).ok_or_else(|| unknown_stream(key))?;
            if runtime.status == Status::Crashed {
                return Err(SupervisorError::new(format!(
                    "stream `{key}` is crashed; restart it before changing its thinking level"
                )));
            }
            if runtime.status == Status::Resuming {
                return Err(SupervisorError::new(format!(
                    "stream `{key}` is resuming; wait for its first event before changing its thinking level"
                )));
            }
            if let Some(session) = runtime.session.as_mut() {
                session.set_thinking_level(level.clone()).map_err(|error| {
                    SupervisorError::new(format!("stream `{key}` refused thinking level `{level}`: {error}"))
                })?;
            }
            runtime.thinking_level = Some(level);
        }
        self.persist_record(key);
        Ok(())
    }

    fn answer_stream(
        &mut self,
        key: &StreamKey,
        answered_by: &str,
        answer: PermissionAnswer,
    ) -> Result<(), SupervisorError> {
        let mut out = Vec::new();
        {
            let runtime = self.streams.get_mut(key).ok_or_else(|| unknown_stream(key))?;
            let Some(index) = runtime.find_permission(&answer.request_id) else {
                return Err(no_open_permission(runtime, key, &answer.request_id));
            };
            let Some(request) = runtime.open_permissions().get(index) else {
                return Err(no_open_permission(runtime, key, &answer.request_id));
            };
            request
                .accepts(&answer)
                .map_err(|error| SupervisorError::new(format!("stream `{key}` refused the answer: {error}")))?;
            if runtime.session.is_none() {
                return Err(no_session(key));
            }
            self.journal.record_permission_answer(key, &answer.request_id, &answer.choice, answered_by)?;
            let session = runtime.session.as_mut().ok_or_else(|| no_session(key))?;
            session.answer_permission(answer.clone()).map_err(|error| {
                SupervisorError::new(format!("stream `{key}` did not accept the permission answer: {error}"))
            })?;
            let _ = runtime.take_permission(index, "already answered");
            runtime.touch(Instant::now());
            if runtime.open_permissions().is_empty() && runtime.status == Status::WaitingForPermission {
                let restored = runtime.restore_after_permissions();
                out.push(SupervisorEvent::StatusChanged { key: key.clone(), status: restored });
            }
            out.push(SupervisorEvent::PermissionAnswered {
                key: key.clone(),
                answer,
                answered_by: answered_by.to_owned(),
            });
        }
        self.persist_record(key);
        for event in out {
            broadcast(&mut self.subscribers, event);
        }
        Ok(())
    }

    fn restart_stream(&mut self, key: &StreamKey) -> Result<StreamView, SupervisorError> {
        let mut out = Vec::new();
        let tool_server = self.tool_server_for(key);
        let instructions = self.instructions_for(key);
        let permissions = self.permissions_for(key);
        let permission_profile = self.permission_profile_for(key);
        let generation = self.next_generation();
        let view = {
            let runtime = self.streams.get_mut(key).ok_or_else(|| unknown_stream(key))?;
            if runtime.status != Status::Crashed {
                return Err(SupervisorError::new(format!(
                    "stream `{key}` is not crashed (status: {})",
                    runtime.status.word()
                )));
            }
            let spec = runtime.spec.clone();
            if let Some(message) = spec.missing_workdir_message() {
                return Err(SupervisorError::new(message));
            }
            let supports_resume = self.backends.get(&spec.backend).is_some_and(|backend| backend.supports_resume());
            let resume = if supports_resume { runtime.resume_token() } else { None };
            runtime.generation = generation;
            let session = launch_session(
                &self.backends,
                &self.tx,
                &spec,
                resume,
                LaunchOptions { tool_server, instructions, permissions, permission_profile, generation },
            )?;
            let token = session.session_token();
            runtime.session = Some(session);
            if token.is_some() {
                runtime.set_resume_token(token);
            }
            runtime.exit_code = None;
            runtime.clear_waiting("the stream was restarted");
            runtime.clear_pending_prompts();
            runtime.set_status(Status::Idle);
            out.push(SupervisorEvent::StatusChanged { key: key.clone(), status: Status::Idle });
            out.push(SupervisorEvent::Restarted { key: key.clone() });
            runtime.view()
        };
        self.persist_record(key);
        for event in out {
            broadcast(&mut self.subscribers, event);
        }
        self.flush_pending_wakes();
        Ok(view)
    }

    fn handle_backend_event(&mut self, key: &StreamKey, generation: u64, event: AgentEvent) {
        let mut out = Vec::new();
        let mut wake: Option<String> = None;
        let logged_for_disk;
        let is_chief = self.chief.as_ref() == Some(key);
        let is_assistant = self.assistant.as_ref() == Some(key);
        {
            let Some(runtime) = self.streams.get_mut(key) else {
                return;
            };
            if runtime.generation != generation {
                return;
            }
            if runtime.status == Status::Sleeping && runtime.session.is_none() {
                return;
            }
            runtime.touch(Instant::now());
            if let AgentEvent::Reasoning { text } = &event {
                runtime.note_reasoning(text);
                out.push(SupervisorEvent::Reasoning {
                    key: key.clone(),
                    reasoning: runtime.reasoning.clone(),
                    finished: runtime.reasoning_finished,
                });
                logged_for_disk = None;
            } else {
                let name = describe_stream(key, runtime.spec.label.as_deref());
                let logged = runtime.record(event);
                logged_for_disk = Some(logged.clone());
                out.push(SupervisorEvent::Agent { key: key.clone(), seq: logged.seq, event: logged.event.clone() });
                if runtime.status == Status::Resuming
                    && !matches!(logged.event, AgentEvent::Exited { .. })
                    && runtime.set_status(Status::Idle)
                {
                    out.push(SupervisorEvent::StatusChanged { key: key.clone(), status: Status::Idle });
                }
                match logged.event {
                    AgentEvent::Permission(request) => {
                        if runtime.status != Status::Crashed {
                            let request_id = request.id.clone();
                            let title = request.title.clone();
                            runtime.push_permission(request);
                            if runtime.set_status(Status::WaitingForPermission) {
                                out.push(SupervisorEvent::StatusChanged {
                                    key: key.clone(),
                                    status: Status::WaitingForPermission,
                                });
                            }
                            if !is_chief && !is_assistant {
                                wake = Some(format!(
                                    "{name} is waiting for a permission request `{request_id}`: {title}."
                                ));
                            }
                        }
                    }
                    AgentEvent::Exited { code } => {
                        runtime.session = None;
                        runtime.exit_code = code;
                        let reason = match code {
                            Some(code) => format!("the agent process exited with code {code}"),
                            None => "the agent process exited".to_owned(),
                        };
                        runtime.clear_waiting(&reason);
                        runtime.clear_pending_prompts();
                        if runtime.finish_reasoning() {
                            out.push(SupervisorEvent::Reasoning {
                                key: key.clone(),
                                reasoning: runtime.reasoning.clone(),
                                finished: true,
                            });
                        }
                        if runtime.set_status(Status::Crashed) {
                            out.push(SupervisorEvent::StatusChanged { key: key.clone(), status: Status::Crashed });
                        }
                        if !is_chief && !is_assistant {
                            wake = Some(format!("{name} crashed: {reason}."));
                        }
                    }
                    AgentEvent::TurnEnded => {
                        if runtime.status != Status::Crashed {
                            if runtime.finish_reasoning() {
                                out.push(SupervisorEvent::Reasoning {
                                    key: key.clone(),
                                    reasoning: runtime.reasoning.clone(),
                                    finished: true,
                                });
                            }
                            if !runtime.open_permissions().is_empty() {
                                runtime.clear_waiting("the turn ended without an answer");
                            }
                            if runtime.set_status(Status::Idle) {
                                out.push(SupervisorEvent::StatusChanged { key: key.clone(), status: Status::Idle });
                            }
                            if let Some(text) = runtime.pop_pending_prompt() {
                                let prompt_result = match runtime.session.as_mut() {
                                    Some(session) => session.prompt(text).map_err(|error| error.0),
                                    None => Err(format!("stream `{key}` has no running session")),
                                };
                                match prompt_result {
                                    Ok(()) => {
                                        if runtime.set_status(Status::Working) {
                                            out.push(SupervisorEvent::StatusChanged {
                                                key: key.clone(),
                                                status: Status::Working,
                                            });
                                        }
                                    }
                                    Err(message) => {
                                        let failed = runtime.record(AgentEvent::Failed {
                                            message: format!(
                                                "could not send the queued prompt on stream `{key}`: {message}"
                                            ),
                                        });
                                        out.push(SupervisorEvent::Agent {
                                            key: key.clone(),
                                            seq: failed.seq,
                                            event: failed.event,
                                        });
                                    }
                                }
                            }
                            if !is_chief && !is_assistant && runtime.status == Status::Idle {
                                wake = Some(format!("{name} finished its turn and is idle."));
                            }
                        }
                    }
                    AgentEvent::Usage(usage) => {
                        runtime.usage.apply(&usage);
                    }
                    AgentEvent::ThinkingLevelChanged { level } => {
                        runtime.thinking_level = Some(level);
                    }
                    AgentEvent::Started { .. }
                    | AgentEvent::Message { .. }
                    | AgentEvent::Prompt { .. }
                    | AgentEvent::Reasoning { .. }
                    | AgentEvent::ToolCall { .. }
                    | AgentEvent::ToolResult { .. }
                    | AgentEvent::Image { .. }
                    | AgentEvent::Command { .. }
                    | AgentEvent::CommandOutput { .. }
                    | AgentEvent::CommandFinished { .. }
                    | AgentEvent::Failed { .. } => {}
                }
            }
        }
        if let Some(logged) = &logged_for_disk {
            self.persist_event(key, logged);
            self.persist_record(key);
        }
        let reasoning_only = logged_for_disk.is_none();
        for event in out {
            broadcast(&mut self.subscribers, event);
        }
        if reasoning_only {
            return;
        }
        if let Some(text) = wake {
            self.wake_chief(text);
        }
        self.flush_pending_wakes();
    }

    /// Tells the chief stream what happened elsewhere; the chief acts through its tools and ends
    /// its turn, so it costs nothing while no stream needs attention. While the chief is busy the
    /// events are held and go out as one prompt when its turn ends.
    fn wake_chief(&mut self, event: String) {
        let Some(chief) = self.chief.clone() else {
            return;
        };
        let status = match self.streams.get(&chief) {
            Some(runtime) => runtime.status,
            None => return,
        };
        if status == Status::Idle {
            self.send_wake(&chief, vec![event]);
            return;
        }
        const MAX_PENDING_WAKES: usize = 16;
        if self.pending_wakes.len() < MAX_PENDING_WAKES {
            self.pending_wakes.push(event);
        } else if let Some(last) = self.pending_wakes.last_mut()
            && !last.ends_with("More events arrived; inspect the board.")
        {
            last.push_str(" More events arrived; inspect the board.");
        }
    }

    /// Sends the chief one prompt for every wake event held while its turn was running.
    fn flush_pending_wakes(&mut self) {
        let Some(chief) = self.chief.clone() else {
            return;
        };
        if self.pending_wakes.is_empty() {
            return;
        }
        let idle = self.streams.get(&chief).is_some_and(|runtime| runtime.status == Status::Idle);
        if !idle {
            return;
        }
        let events = std::mem::take(&mut self.pending_wakes);
        self.send_wake(&chief, events);
    }

    fn send_wake(&mut self, chief: &StreamKey, events: Vec<String>) {
        let joined = events.join(" ");
        let prompt = format!(
            "[supervisor] {joined} Use your orch tools to inspect it, then act or call notify_owner as your role requires; if nothing needs your attention, end your turn."
        );
        let _ = self.send_to_stream(chief, "supervisor", SendCommand::Prompt(prompt));
    }

    fn shutdown_sessions(&mut self) {
        for runtime in self.streams.values_mut() {
            if let Some(session) = runtime.session.as_mut() {
                let _ = session.shutdown();
            }
            runtime.session = None;
        }
        self.subscribers.clear();
    }
}

fn is_busy_status(status: Status) -> bool {
    matches!(status, Status::Working | Status::WaitingForPermission | Status::Resuming)
}

fn effective_chief_rules(builtin: &PermissionRules, overrides: &PermissionRules) -> Vec<ChiefAccessRule> {
    let mut rules = Vec::new();
    for (kind, builtin_allow, builtin_deny, override_allow, override_deny) in [
        ("path", &builtin.allow_paths, &builtin.deny_paths, &overrides.allow_paths, &overrides.deny_paths),
        (
            "command",
            &builtin.allow_commands,
            &builtin.deny_commands,
            &overrides.allow_commands,
            &overrides.deny_commands,
        ),
    ] {
        for (action, patterns, source) in [
            ("allow", builtin_allow, "built-in"),
            ("deny", builtin_deny, "built-in"),
            ("allow", override_allow, "orch.json"),
            ("deny", override_deny, "orch.json"),
        ] {
            for pattern in patterns {
                rules.push(ChiefAccessRule {
                    kind: kind.to_owned(),
                    action: action.to_owned(),
                    pattern: pattern.clone(),
                    source: source.to_owned(),
                    shadowed: false,
                });
            }
        }
    }
    let denied: Vec<(String, String)> = rules
        .iter()
        .filter(|rule| rule.action == "deny")
        .map(|rule| (rule.kind.clone(), rule.pattern.clone()))
        .collect();
    for rule in &mut rules {
        if rule.action == "allow" && denied.iter().any(|(kind, pattern)| kind == &rule.kind && pattern == &rule.pattern)
        {
            rule.shadowed = true;
        }
    }
    rules
}

fn update_tool_server_policy(tool_server: &mut Option<ToolServer>, policy: ChiefPermissionPolicy) {
    let Some(server) = tool_server.as_mut() else {
        return;
    };
    let word = policy.word().to_owned();
    if let Some(index) = server.args.iter().position(|arg| arg == "--permission-policy") {
        if let Some(next) = server.args.get_mut(index.saturating_add(1)) {
            *next = word;
        } else {
            server.args.push(word);
        }
    } else {
        server.args.push("--permission-policy".to_owned());
        server.args.push(word);
    }
}

/// How many prompts may wait behind one running turn before the supervisor refuses another.
const MAX_QUEUED_PROMPTS: usize = 64;

struct SupervisorSink {
    key: StreamKey,
    generation: u64,
    tx: Mutex<Sender<Message>>,
}

impl EventSink for SupervisorSink {
    fn emit(&self, event: AgentEvent) {
        let sender = self.tx.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = sender.send(Message::BackendEvent { key: self.key.clone(), generation: self.generation, event });
    }
}

struct LaunchOptions {
    tool_server: Option<ToolServer>,
    instructions: Option<String>,
    permissions: PermissionRules,
    permission_profile: PermissionProfile,
    generation: u64,
}

fn launch_session(
    backends: &HashMap<String, Box<dyn AgentBackend>>,
    tx: &Sender<Message>,
    spec: &StreamSpec,
    resume: Option<String>,
    options: LaunchOptions,
) -> Result<Box<dyn AgentSession>, SupervisorError> {
    let backend = backends
        .get(&spec.backend)
        .ok_or_else(|| SupervisorError::new(format!("unknown backend `{}` for stream `{}`", spec.backend, spec.key)))?;
    let launch_spec = LaunchSpec {
        key: spec.key.clone(),
        workdir: spec.workdir.clone(),
        model: spec.model.clone(),
        resume,
        tool_server: options.tool_server,
        instructions: options.instructions,
        permissions: options.permissions,
        permission_profile: options.permission_profile,
    };
    let sink =
        Arc::new(SupervisorSink { key: spec.key.clone(), generation: options.generation, tx: Mutex::new(tx.clone()) });
    backend.launch(launch_spec, sink).map_err(|error| {
        SupervisorError::new(format!("could not start backend `{}` for stream `{}`: {error}", spec.backend, spec.key))
    })
}

fn describe_stream(key: &StreamKey, label: Option<&str>) -> String {
    match label.map(str::trim).filter(|label| !label.is_empty()) {
        Some(label) => format!("stream `{key}` ({label})"),
        None => format!("stream `{key}`"),
    }
}

fn unknown_stream(key: &StreamKey) -> SupervisorError {
    SupervisorError::new(format!("stream `{key}` is not registered in the supervisor"))
}

fn no_session(key: &StreamKey) -> SupervisorError {
    SupervisorError::new(format!("stream `{key}` has no running session"))
}

fn no_open_permission(runtime: &StreamRuntime, key: &StreamKey, request_id: &str) -> SupervisorError {
    match runtime.closed_reason(request_id) {
        Some(reason) => SupervisorError::new(format!(
            "stream `{key}` has no open permission request `{request_id}`; it is stale: {reason}"
        )),
        None => SupervisorError::new(format!("stream `{key}` has no open permission request `{request_id}`")),
    }
}

fn default_poweroff_commands() -> Vec<Vec<String>> {
    vec![
        vec!["systemctl".to_owned(), "poweroff".to_owned()],
        vec!["shutdown".to_owned(), "-h".to_owned(), "now".to_owned()],
    ]
}

fn run_poweroff(attempts: &[Vec<String>]) -> Result<(), SupervisorError> {
    let mut failures = Vec::new();
    for argv in attempts {
        let Some(program) = argv.first() else {
            continue;
        };
        let rendered = argv.join(" ");
        match std::process::Command::new(program).args(&argv[1..]).status() {
            Ok(status) if status.success() => return Ok(()),
            Ok(status) => failures.push(format!("`{rendered}` exited with {status}")),
            Err(error) => failures.push(format!("`{rendered}` could not run: {error}")),
        }
    }
    let detail =
        if failures.is_empty() { "no poweroff command was configured".to_owned() } else { failures.join("; ") };
    Err(SupervisorError::new(format!("could not power off the host: {detail}")))
}

fn broadcast(subscribers: &mut Vec<Sender<SupervisorEvent>>, event: SupervisorEvent) {
    subscribers.retain(|sender| sender.send(event.clone()).is_ok());
}
