//! A controllable fake backend for the supervisor's tests and for later tests above it.
//!
//! It records every launch and session command and never advances a turn on its own: a test emits
//! `Permission`, `TurnEnded`, `Exited` and the other events through [`FakeControl::emit`], so every
//! state transition is explicit.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use orch_core::{AgentEvent, ModelChoice, PermissionAnswer, StreamKey};

use crate::backend::{AgentBackend, AgentSession, BackendError, EventSink, LaunchSpec};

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
        Ok(Box::new(FakeSession { key: spec.key, shared: Arc::clone(&self.shared) }))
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
}

struct FakeSession {
    key: StreamKey,
    shared: Arc<Mutex<FakeShared>>,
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
        Ok(())
    }

    fn answer_permission(&mut self, answer: PermissionAnswer) -> Result<(), BackendError> {
        self.record(FakeCall::Answer(answer));
        Ok(())
    }

    fn shutdown(&mut self) -> Result<(), BackendError> {
        self.record(FakeCall::Shutdown);
        Ok(())
    }
}
