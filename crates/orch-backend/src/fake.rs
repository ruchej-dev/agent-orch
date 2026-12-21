//! A controllable fake backend for the supervisor's tests and for later tests above it.
//!
//! It records every launch and session command and never advances a turn on its own: a test emits
//! `Permission`, `TurnEnded`, `Exited` and the other events through [`FakeControl::emit`], so every
//! state transition is explicit.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use orch_core::{AgentEvent, ModelChoice, PermissionAnswer, StreamKey};

use crate::backend::{
    AgentBackend, AgentSession, BackendError, ChiefPermissionDefaults, EventSink, LaunchSpec, ModelCatalog,
    PermissionRules,
};

/// One command the supervisor sent to a fake session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FakeCall {
    /// `prompt` with the prompt text.
    Prompt(String),
    /// `steer` with the steering text.
    Steer(String),
    /// `abort`.
    Abort,
    /// `set_model` with the requested model.
    SetModel(ModelChoice),
    /// `set_thinking_level` with the requested level.
    SetThinkingLevel(String),
    /// `new_session` requested.
    NewSession,
    /// `run_command` with the shell command and whether its output stays out of the model context.
    RunCommand { command: String, exclude_from_context: bool },
    /// `answer_permission` with the validated answer.
    Answer(PermissionAnswer),
    /// `shutdown` when the supervisor stopped.
    Shutdown,
}

#[derive(Default)]
struct FakeShared {
    launches: HashMap<StreamKey, Vec<LaunchSpec>>,
    calls: HashMap<StreamKey, Vec<FakeCall>>,
    sinks: HashMap<StreamKey, Arc<dyn EventSink>>,
    fail_next_launch: bool,
    process_ids: HashMap<StreamKey, u32>,
    catalog: Option<ModelCatalog>,
    set_model_error: Option<String>,
    supports_resume: bool,
    chief_permission_defaults: ChiefPermissionDefaults,
}

fn lock(shared: &Mutex<FakeShared>) -> MutexGuard<'_, FakeShared> {
    shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The test-side end of a [`FakeBackend`].
pub struct FakeControl {
    shared: Arc<Mutex<FakeShared>>,
}

/// A backend that does nothing by itself and lets a test drive every event.
pub struct FakeBackend {
    shared: Arc<Mutex<FakeShared>>,
}

impl FakeBackend {
    /// Creates a fake backend and the control handle that observes and drives it.
    pub fn new() -> (Self, FakeControl) {
        let shared = Arc::new(Mutex::new(FakeShared::default()));
        (Self { shared: Arc::clone(&shared) }, FakeControl { shared })
    }
}

impl AgentBackend for FakeBackend {
    fn name(&self) -> &'static str {
        "fake"
    }

    fn available_models(&self, _workdir: &Path) -> Result<ModelCatalog, BackendError> {
        Ok(lock(&self.shared).catalog.clone().unwrap_or_default())
    }

    fn supports_resume(&self) -> bool {
        lock(&self.shared).supports_resume
    }

    fn chief_permission_defaults(&self) -> ChiefPermissionDefaults {
        lock(&self.shared).chief_permission_defaults.clone()
    }

    fn launch(&self, spec: LaunchSpec, events: Arc<dyn EventSink>) -> Result<Box<dyn AgentSession>, BackendError> {
        {
            let mut guard = lock(&self.shared);
            if guard.fail_next_launch {
                guard.fail_next_launch = false;
                return Err(BackendError::new(format!("fake backend could not start stream `{}`", spec.key)));
            }
            guard.launches.entry(spec.key.clone()).or_default().push(spec.clone());
            guard.sinks.insert(spec.key.clone(), events.clone());
        }
        events.emit(AgentEvent::Started { detail: format!("fake session for `{}`", spec.key) });
        let resume_token = if lock(&self.shared).supports_resume {
            Some(spec.resume.clone().unwrap_or_else(|| format!("fake:{}", spec.key)))
        } else {
            None
        };
        let pid = lock(&self.shared).process_ids.get(&spec.key).copied();
        Ok(Box::new(FakeSession { key: spec.key, shared: Arc::clone(&self.shared), resume_token, pid }))
    }
}

impl FakeControl {
    /// Every launch spec the backend received for `key`, in launch order.
    pub fn launches(&self, key: &StreamKey) -> Vec<LaunchSpec> {
        lock(&self.shared).launches.get(key).cloned().unwrap_or_default()
    }

    /// Every session command the supervisor sent for `key`, in order.
    pub fn calls(&self, key: &StreamKey) -> Vec<FakeCall> {
        lock(&self.shared).calls.get(key).cloned().unwrap_or_default()
    }

    /// Emits one event into the supervisor on behalf of `key`'s latest session.
    ///
    /// Returns `false` when no session was ever launched for the stream.
    pub fn emit(&self, key: &StreamKey, event: AgentEvent) -> bool {
        let sink = lock(&self.shared).sinks.get(key).cloned();
        match sink {
            Some(sink) => {
                sink.emit(event);
                true
            }
            None => false,
        }
    }

    /// Makes the next launch fail with a backend error, once.
    pub fn fail_next_launch(&self) {
        lock(&self.shared).fail_next_launch = true;
    }

    /// Sets the catalog the fake backend reports for config validation and model listing.
    pub fn set_catalog(&self, catalog: ModelCatalog) {
        lock(&self.shared).catalog = Some(catalog);
    }

    /// Makes every `set_model` call fail with `reason`, mimicking a backend refusal.
    pub fn fail_set_model(&self, reason: impl Into<String>) {
        lock(&self.shared).set_model_error = Some(reason.into());
    }

    /// Marks the fake backend as resume-capable; it then hands out a `fake:<key>` session token.
    pub fn enable_resume(&self) {
        lock(&self.shared).supports_resume = true;
    }

    /// Makes the stream's fake session report `pid` as its agent process.
    pub fn set_process_id(&self, key: &StreamKey, pid: u32) {
        lock(&self.shared).process_ids.insert(key.clone(), pid);
    }

    /// Sets the built-in chief permission summary the fake backend reports.
    pub fn set_chief_permission_defaults(&self, defaults: impl Into<ChiefPermissionDefaults>) {
        lock(&self.shared).chief_permission_defaults = defaults.into();
    }

    /// Convenience setter taking the same four lists as `orch.json` overrides.
    pub fn set_chief_permission_rules(&self, rules: PermissionRules) {
        self.set_chief_permission_defaults(rules);
    }
}

struct FakeSession {
    key: StreamKey,
    shared: Arc<Mutex<FakeShared>>,
    resume_token: Option<String>,
    pid: Option<u32>,
}

impl FakeSession {
    fn record(&self, call: FakeCall) {
        lock(&self.shared).calls.entry(self.key.clone()).or_default().push(call);
    }
}

impl AgentSession for FakeSession {
    fn prompt(&mut self, text: String) -> Result<(), BackendError> {
        self.record(FakeCall::Prompt(text));
        Ok(())
    }

    fn steer(&mut self, text: String) -> Result<(), BackendError> {
        self.record(FakeCall::Steer(text));
        Ok(())
    }

    fn abort(&mut self) -> Result<(), BackendError> {
        self.record(FakeCall::Abort);
        Ok(())
    }

    fn set_model(&mut self, model: ModelChoice) -> Result<(), BackendError> {
        self.record(FakeCall::SetModel(model));
        if let Some(reason) = lock(&self.shared).set_model_error.clone() {
            return Err(BackendError::new(reason));
        }
        Ok(())
    }

    fn set_thinking_level(&mut self, level: String) -> Result<(), BackendError> {
        self.record(FakeCall::SetThinkingLevel(level));
        Ok(())
    }

    fn new_session(&mut self) -> Result<(), BackendError> {
        self.record(FakeCall::NewSession);
        if self.resume_token.is_some() {
            self.resume_token = Some(format!("fake-new:{}", self.key));
        }
        Ok(())
    }

    fn answer_permission(&mut self, answer: PermissionAnswer) -> Result<(), BackendError> {
        self.record(FakeCall::Answer(answer));
        Ok(())
    }

    fn run_command(&mut self, command: String, exclude_from_context: bool) -> Result<(), BackendError> {
        self.record(FakeCall::RunCommand { command, exclude_from_context });
        Ok(())
    }

    fn session_token(&self) -> Option<String> {
        self.resume_token.clone()
    }

    fn process_id(&self) -> Option<u32> {
        self.pid
    }

    fn shutdown(&mut self) -> Result<(), BackendError> {
        self.record(FakeCall::Shutdown);
        Ok(())
    }
}
