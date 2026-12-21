//! The stream runtime: the one place a stream's status, session handle and event ring live.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::Instant;

use orch_core::{
    AgentEvent, ModelChoice, PermissionRequest, REASONING_BUFFER_CHAR_LIMIT, ResourceUsage, Status, StreamKey,
    UsageSummary, tail_chars,
};

use crate::config::StreamSpec;
use crate::resources::ResourceSampler;
use orch_backend::AgentSession;

/// One agent event as the supervisor logged it, with the stream's sequence number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoggedEvent {
    /// Monotonic per-stream sequence number, starting at 1.
    pub seq: u64,
    /// The normalised event the backend reported.
    pub event: AgentEvent,
}

/// The bounded recent-event ring of one stream; the newest event is at the back.
pub(crate) struct EventRing {
    capacity: usize,
    items: VecDeque<LoggedEvent>,
}

impl EventRing {
    pub(crate) fn new(capacity: usize) -> Self {
        Self { capacity: capacity.max(1), items: VecDeque::new() }
    }

    pub(crate) fn push(&mut self, event: LoggedEvent) {
        if self.items.len() >= self.capacity {
            self.items.pop_front();
        }
        self.items.push_back(event);
    }

    pub(crate) fn clear(&mut self) {
        self.items.clear();
    }

    pub(crate) fn recent(&self, limit: Option<usize>) -> Vec<LoggedEvent> {
        let keep = limit.unwrap_or(self.items.len());
        let skip = self.items.len().saturating_sub(keep);
        self.items.iter().skip(skip).cloned().collect()
    }
}

/// The record a client sees for one stream: its config row, what it is doing and what waits on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamView {
    /// The stream's stable key.
    pub key: StreamKey,
    /// The directory the stream's agent works in.
    pub workdir: PathBuf,
    /// Optional free-text label.
    pub label: Option<String>,
    /// Optional group name for collapsible lists in the console.
    pub group: Option<String>,
    /// The backend that runs the stream's agent.
    pub backend: String,
    /// The provider and model the stream currently uses.
    pub model: ModelChoice,
    /// What the stream is doing right now.
    pub status: Status,
    /// The exit code of the crashed session, when the backend reported one.
    pub exit_code: Option<i32>,
    /// How many prompts wait for the running turn to end.
    pub pending_prompts: usize,
    /// The permission requests this stream waits on, in arrival order.
    pub open_permissions: Vec<PermissionRequest>,
    /// Accumulated token/cache/cost/context usage of the stream's session.
    pub usage: UsageSummary,
    /// The thinking level the agent reported, when it reports one.
    pub thinking_level: Option<String>,
    /// Latest CPU and memory sample of the stream's process tree, when the backend reports a pid.
    pub resources: Option<ResourceUsage>,
    /// Bounded latest live reasoning text of the stream; ephemeral, never persisted.
    pub reasoning: Option<String>,
    /// Whether the latest reasoning block has been marked finished (turn ended or session reset).
    pub reasoning_finished: bool,
}

/// The live state of one stream owned by the supervisor.
pub(crate) struct StreamRuntime {
    pub(crate) spec: StreamSpec,
    pub(crate) status: Status,
    pub(crate) exit_code: Option<i32>,
    pub(crate) resume_token: Option<String>,
    pub(crate) session: Option<Box<dyn AgentSession>>,
    pub(crate) generation: u64,
    pub(crate) usage: UsageSummary,
    pub(crate) thinking_level: Option<String>,
    pub(crate) resources: Option<ResourceUsage>,
    pub(crate) reasoning: Option<String>,
    pub(crate) reasoning_finished: bool,
    pub(crate) sampler: ResourceSampler,
    pub(crate) last_active: Instant,
    pub(crate) events: EventRing,
    next_seq: u64,
    pending_prompts: VecDeque<String>,
    open_permissions: Vec<PermissionRequest>,
    closed_permissions: VecDeque<(String, String)>,
    status_before_wait: Option<Status>,
}

impl StreamRuntime {
    pub(crate) fn new(spec: StreamSpec, ring_capacity: usize) -> Self {
        Self {
            spec,
            status: Status::Idle,
            exit_code: None,
            resume_token: None,
            session: None,
            generation: 0,
            usage: UsageSummary::default(),
            thinking_level: None,
            resources: None,
            reasoning: None,
            reasoning_finished: false,
            sampler: ResourceSampler::default(),
            last_active: Instant::now(),
            events: EventRing::new(ring_capacity),
            next_seq: 0,
            pending_prompts: VecDeque::new(),
            open_permissions: Vec::new(),
            closed_permissions: VecDeque::new(),
            status_before_wait: None,
        }
    }

    /// Rebuilds a stream from a snapshot and its bounded log, marked `resuming` until its first event.
    pub(crate) fn restore(
        spec: StreamSpec,
        ring_capacity: usize,
        exit_code: Option<i32>,
        resume_token: Option<String>,
        usage: UsageSummary,
        events: Vec<LoggedEvent>,
    ) -> Self {
        let mut runtime = Self::new(spec, ring_capacity);
        runtime.status = Status::Resuming;
        runtime.exit_code = exit_code;
        runtime.resume_token = resume_token;
        runtime.usage = usage;
        for logged in events {
            runtime.next_seq = runtime.next_seq.max(logged.seq);
            runtime.events.push(logged);
        }
        runtime
    }

    pub(crate) fn resume_token(&self) -> Option<String> {
        self.resume_token.clone()
    }

    pub(crate) fn set_resume_token(&mut self, token: Option<String>) {
        self.resume_token = token;
    }

    /// Resets the stream for a fresh agent session, keeping its config and identity.
    pub(crate) fn begin_new_session(&mut self, token: Option<String>) {
        self.events.clear();
        self.next_seq = 0;
        self.usage = UsageSummary::default();
        self.pending_prompts.clear();
        self.clear_waiting("the stream started a new session");
        if self.status != Status::Sleeping {
            self.status = Status::Idle;
        }
        self.exit_code = None;
        self.resume_token = token;
        self.reasoning = None;
        self.reasoning_finished = false;
    }

    /// Appends one ephemeral reasoning delta into the bounded latest-thinking buffer.
    pub(crate) fn note_reasoning(&mut self, delta: &str) {
        if self.reasoning_finished {
            self.reasoning = None;
            self.reasoning_finished = false;
        }
        let mut buffer = self.reasoning.take().unwrap_or_default();
        buffer.push_str(delta);
        self.reasoning = Some(tail_chars(&buffer, REASONING_BUFFER_CHAR_LIMIT));
    }

    /// Marks the current reasoning buffer finished; returns whether it changed.
    pub(crate) fn finish_reasoning(&mut self) -> bool {
        if self.reasoning.is_some() && !self.reasoning_finished {
            self.reasoning_finished = true;
            return true;
        }
        false
    }

    /// Clears the ephemeral reasoning state; returns whether anything was cleared.
    pub(crate) fn clear_reasoning(&mut self) -> bool {
        let had = self.reasoning.is_some() || self.reasoning_finished;
        self.reasoning = None;
        self.reasoning_finished = false;
        had
    }

    /// Logs one event in the bounded ring and returns it with its sequence number.
    pub(crate) fn record(&mut self, event: AgentEvent) -> LoggedEvent {
        self.next_seq = self.next_seq.saturating_add(1);
        let logged = LoggedEvent { seq: self.next_seq, event };
        self.events.push(logged.clone());
        logged
    }

    /// Changes the status and says whether it actually moved.
    pub(crate) fn set_status(&mut self, status: Status) -> bool {
        if self.status == status {
            return false;
        }
        self.status = status;
        true
    }

    pub(crate) fn pending_prompt(&mut self, text: String) {
        self.pending_prompts.push_back(text);
    }

    pub(crate) fn pending_prompt_count(&self) -> usize {
        self.pending_prompts.len()
    }

    pub(crate) fn pop_pending_prompt(&mut self) -> Option<String> {
        self.pending_prompts.pop_front()
    }

    pub(crate) fn push_permission(&mut self, request: PermissionRequest) {
        self.closed_permissions.retain(|(id, _)| id != &request.id);
        if self.open_permissions.is_empty() {
            self.status_before_wait = Some(self.status);
        }
        self.open_permissions.push(request);
    }

    pub(crate) fn open_permissions(&self) -> &[PermissionRequest] {
        &self.open_permissions
    }

    pub(crate) fn find_permission(&self, request_id: &str) -> Option<usize> {
        self.open_permissions.iter().position(|request| request.id == request_id)
    }

    pub(crate) fn take_permission(&mut self, index: usize, reason: &str) -> Option<PermissionRequest> {
        if index >= self.open_permissions.len() {
            return None;
        }
        let request = self.open_permissions.remove(index);
        self.remember_closed(request.id.clone(), reason);
        Some(request)
    }

    pub(crate) fn closed_reason(&self, request_id: &str) -> Option<&str> {
        self.closed_permissions.iter().find(|(id, _)| id == request_id).map(|(_, reason)| reason.as_str())
    }

    fn remember_closed(&mut self, request_id: String, reason: &str) {
        const MAX_CLOSED_PERMISSIONS: usize = 64;
        self.closed_permissions.push_back((request_id, reason.to_owned()));
        while self.closed_permissions.len() > MAX_CLOSED_PERMISSIONS {
            self.closed_permissions.pop_front();
        }
    }

    /// Clears every open request, remembering why each one is no longer answerable.
    pub(crate) fn clear_open_permissions(&mut self, reason: &str) -> Vec<PermissionRequest> {
        let removed = std::mem::take(&mut self.open_permissions);
        for request in &removed {
            self.remember_closed(request.id.clone(), reason);
        }
        removed
    }

    /// Restores the status the stream had before its first open permission, when the last closes.
    pub(crate) fn restore_after_permissions(&mut self) -> Status {
        let restored = self.status_before_wait.take().unwrap_or(Status::Working);
        self.status = restored;
        restored
    }

    pub(crate) fn clear_waiting(&mut self, reason: &str) {
        self.clear_open_permissions(reason);
        self.status_before_wait = None;
    }

    pub(crate) fn clear_pending_prompts(&mut self) {
        self.pending_prompts.clear();
    }

    pub(crate) fn view(&self) -> StreamView {
        StreamView {
            key: self.spec.key.clone(),
            workdir: self.spec.workdir.clone(),
            label: self.spec.label.clone(),
            group: self.spec.group.clone(),
            backend: self.spec.backend.clone(),
            model: self.spec.model.clone(),
            status: self.status,
            exit_code: self.exit_code,
            pending_prompts: self.pending_prompts.len(),
            open_permissions: self.open_permissions.clone(),
            usage: self.usage.clone(),
            thinking_level: self.thinking_level.clone(),
            resources: self.resources,
            reasoning: self.reasoning.clone(),
            reasoning_finished: self.reasoning_finished,
        }
    }

    pub(crate) fn sample_resources(&mut self, now: Instant) -> Option<ResourceUsage> {
        let pid = self.session.as_ref().and_then(|session| session.process_id());
        let usage = self.sampler.sample(pid, now);
        self.resources = usage;
        usage
    }

    pub(crate) fn touch(&mut self, now: Instant) {
        self.last_active = now;
    }

    pub(crate) fn clear_resources(&mut self) {
        self.resources = None;
        self.sampler = ResourceSampler::default();
    }
}
