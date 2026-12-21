//! The vocabulary the rest of the orchestrator speaks: a stream, an agent event, a permission
//! question.
//!
//! The crate is data and rules only: no process, no socket, no terminal, no clock. The supervisor
//! owns the running agents; a backend owns the wire to one agent program; a client renders what the
//! supervisor reports. Nothing in this crate names a particular agent, model or provider.

#![forbid(unsafe_code)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable
)]

use std::fmt;

pub mod json;
pub mod jsonl;

/// The error a rule of this crate returns, in a sentence a reader can act on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleError(pub String);

impl fmt::Display for RuleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RuleError {}

/// The key that names one stream: lowercase letters, digits and `-`, starting with a letter.
///
/// It names the stream's config entry, its log file and its session note, so it is validated once
/// at the edge and carried as a type after that.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StreamKey(String);

impl StreamKey {
    /// Validates and wraps a key; a key that could escape a path or confuse a row is refused.
    pub fn new(text: &str) -> Result<Self, RuleError> {
        let mut chars = text.chars();
        let starts_right = chars.next().is_some_and(|ch| ch.is_ascii_lowercase());
        let rest_right = chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-');
        if starts_right && rest_right {
            Ok(Self(text.to_owned()))
        } else {
            Err(RuleError(format!("`{text}` is not a stream key: lowercase letters, digits and `-`")))
        }
    }

    /// The key as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for StreamKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What a stream is doing right now, as the supervisor sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// No turn is running; the agent process may be alive and waiting for a prompt.
    Idle,
    /// The agent is working a turn.
    Working,
    /// The agent asked a question and the run cannot continue until the person answers it.
    WaitingForPermission,
    /// The agent process is gone, by its own exit or the supervisor's failure to start it.
    Crashed,
    /// The supervisor restored the stream from disk and is waiting for the relaunched agent's first event.
    Resuming,
    /// The stream has no agent process; its next prompt or command starts one (and resumes the session).
    Sleeping,
}

impl Status {
    /// The word the interface shows for this status.
    pub fn word(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::WaitingForPermission => "waiting",
            Self::Crashed => "crashed",
            Self::Resuming => "resuming",
            Self::Sleeping => "sleeping",
        }
    }
}

/// Which agent program and model a stream runs, with the provider left open so a second provider
/// costs a config row and no code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelChoice {
    /// The provider the model is reached through, when the backend needs it named.
    pub provider: Option<String>,
    /// The model the agent answers with.
    pub model: String,
}

/// One question an agent asks the person before it continues.
///
/// It is the supervisor's record, not the backend's: every agent program that can ask for a
/// permission or an answer produces one of these, and an answer always names the request it answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionRequest {
    /// Identifies the request within its stream; an answer repeats it.
    pub id: String,
    /// One line: what is being asked.
    pub title: String,
    /// What the agent wants to do, in its own words.
    pub detail: String,
    /// The choices offered, in the order the agent gave them.
    pub options: Vec<String>,
}

/// What the person answered to a [`PermissionRequest`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionAnswer {
    /// The request this answers.
    pub request_id: String,
    /// The chosen option, verbatim from the request.
    pub choice: String,
}

impl PermissionRequest {
    /// Refuses an answer that names another request or an option the request did not offer.
    pub fn accepts(&self, answer: &PermissionAnswer) -> Result<(), RuleError> {
        if answer.request_id != self.id {
            return Err(RuleError(format!(
                "the answer names request `{}`, the open request is `{}`",
                answer.request_id, self.id
            )));
        }
        if !self.options.iter().any(|option| option == &answer.choice) {
            return Err(RuleError(format!(
                "`{}` is not one of the offered options: {}",
                answer.choice,
                self.options.join(", ")
            )));
        }
        Ok(())
    }
}

/// One usage report from a backend: token counts, cost and optional context metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentUsage {
    /// Prompt tokens sent (uncached).
    pub input: u64,
    /// Completion tokens produced.
    pub output: u64,
    /// Prompt tokens served from the prompt cache.
    pub cache_read: u64,
    /// Prompt tokens written to the prompt cache.
    pub cache_write: u64,
    /// Tokens in the request's context after this response.
    pub total_tokens: u64,
    /// Cost in millionths of a dollar.
    pub cost_micros: u64,
    /// The model's context window, when the backend reports it.
    pub context_window: Option<u64>,
    /// Whether automatic compaction is enabled, when the backend reports it.
    pub auto_compact: Option<bool>,
}

/// The CPU and memory a stream's agent process tree is using right now.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ResourceUsage {
    /// Resident memory of the process tree in bytes.
    pub memory_bytes: u64,
    /// CPU usage of the process tree in tenths of a percent (125 = 12.5%), after a second sample.
    pub cpu_tenths: Option<u32>,
}

/// Maximum characters carried by one ephemeral reasoning event.
pub const REASONING_EVENT_CHAR_LIMIT: usize = 4_096;
/// Maximum characters kept in a stream's latest-reasoning buffer.
pub const REASONING_BUFFER_CHAR_LIMIT: usize = 8_192;

/// Keeps at most the last `max_chars` characters of `text` (the newest reasoning).
pub fn tail_chars(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_owned();
    }
    let skip = count.saturating_sub(max_chars);
    text.chars().skip(skip).collect()
}

/// The accumulated session metrics of one stream, as the console shows them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UsageSummary {
    /// Sum of uncached prompt tokens across the session.
    pub input: u64,
    /// Sum of completion tokens across the session.
    pub output: u64,
    /// Sum of prompt-cache read tokens across the session.
    pub cache_read: u64,
    /// Sum of prompt-cache write tokens across the session.
    pub cache_write: u64,
    /// Sum of cost in millionths of a dollar.
    pub cost_micros: u64,
    /// Context tokens of the latest response.
    pub context_tokens: u64,
    /// The model's context window, when reported.
    pub context_window: Option<u64>,
    /// Whether automatic compaction is enabled.
    pub auto_compact: bool,
    /// Latest cache-hit rate in tenths of a percent (0..=1000).
    pub cache_hit_tenths: Option<u16>,
}

impl UsageSummary {
    /// Folds one usage report into the session totals and latest context figures.
    pub fn apply(&mut self, usage: &AgentUsage) {
        self.input = self.input.saturating_add(usage.input);
        self.output = self.output.saturating_add(usage.output);
        self.cache_read = self.cache_read.saturating_add(usage.cache_read);
        self.cache_write = self.cache_write.saturating_add(usage.cache_write);
        self.cost_micros = self.cost_micros.saturating_add(usage.cost_micros);
        let prompt = usage.input.saturating_add(usage.cache_read).saturating_add(usage.cache_write);
        match usage.cache_read.saturating_mul(1000).checked_div(prompt) {
            Some(tenths) => self.cache_hit_tenths = Some(u16::try_from(tenths.min(1000)).unwrap_or(1000)),
            None => self.cache_hit_tenths = Some(0),
        }
        if usage.total_tokens > 0 {
            self.context_tokens = usage.total_tokens;
        }
        if usage.context_window.is_some() {
            self.context_window = usage.context_window;
        }
        if let Some(auto) = usage.auto_compact {
            self.auto_compact = auto;
        }
    }
}

/// What one agent does, normalised across agent programs.
///
/// A backend turns its wire's records into these; the supervisor logs and forwards them, and a
/// client draws them. Nothing above the backend names a wire format.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentEvent {
    /// The agent process started; `detail` names the session or process identity the backend knows.
    Started { detail: String },
    /// The agent said something to the person or the conversation.
    Message { text: String },
    /// A client (the person, the chief or the supervisor) sent the stream a prompt or steering message.
    Prompt { sent_by: String, text: String },
    /// The agent called one tool.
    ToolCall { name: String, summary: String },
    /// A tool call finished.
    ToolResult { name: String, ok: bool, summary: String },
    /// The agent asked a question and waits for an answer.
    Permission(PermissionRequest),
    /// One turn finished; the agent is ready for the next prompt.
    TurnEnded,
    /// The agent reported token/cache/cost usage for a response.
    Usage(AgentUsage),
    /// The agent switched its thinking level, like pi emits on a model switch.
    ThinkingLevelChanged { level: String },
    /// The agent read or attached an image at `path` (raw bytes stay in the backend).
    Image { path: String },
    /// The person ran a terminal command in the stream's work directory.
    Command { command: String, exclude_from_context: bool },
    /// Output of the person's terminal command.
    CommandOutput { text: String },
    /// The person's terminal command finished.
    CommandFinished { exit_code: Option<i32>, cancelled: bool },
    /// Ephemeral live reasoning text from the model; not kept in the durable log.
    Reasoning { text: String },
    /// The agent reported a failure.
    Failed { message: String },
    /// The agent process exited.
    Exited { code: Option<i32> },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_names_a_stream_and_cannot_escape_a_path() {
        assert_eq!(StreamKey::new("dev").map(|key| key.as_str().to_owned()).ok().as_deref(), Some("dev"));
        assert_eq!(StreamKey::new("agent-2").map(|key| key.as_str().to_owned()).ok().as_deref(), Some("agent-2"));
        for bad in ["", "Dev", "../dev", "2dev", "dev/x"] {
            assert!(StreamKey::new(bad).is_err(), "`{bad}` must be refused");
        }
    }

    #[test]
    fn usage_summary_accumulates_totals_and_latest_cache_context() {
        let mut summary = UsageSummary::default();
        summary.apply(&AgentUsage {
            input: 1_000,
            output: 2_000,
            cache_read: 9_000,
            cache_write: 0,
            total_tokens: 500_000,
            cost_micros: 389_000,
            context_window: Some(1_000_000),
            auto_compact: Some(true),
        });
        assert_eq!((summary.input, summary.output, summary.cache_read), (1_000, 2_000, 9_000));
        assert_eq!(summary.cache_hit_tenths, Some(900));
        assert_eq!(summary.context_tokens, 500_000);
        assert_eq!(summary.context_window, Some(1_000_000));
        assert!(summary.auto_compact);
        assert_eq!(summary.cost_micros, 389_000);
        summary.apply(&AgentUsage {
            input: 100,
            output: 50,
            cache_read: 0,
            cache_write: 0,
            total_tokens: 150,
            cost_micros: 1_000,
            context_window: None,
            auto_compact: None,
        });
        assert_eq!((summary.input, summary.output, summary.cost_micros), (1_100, 2_050, 390_000));
        assert_eq!(summary.cache_hit_tenths, Some(0));
        assert_eq!(summary.context_tokens, 150);
        assert_eq!(summary.context_window, Some(1_000_000));
    }

    #[test]
    fn tail_chars_keeps_the_newest_bounded_text() {
        assert_eq!(tail_chars("abcdef", 4), "cdef");
        assert_eq!(tail_chars("abc", 4), "abc");
        assert_eq!(tail_chars("", 0), "");
        assert_eq!(tail_chars("абвг", 2), "вг");
    }

    #[test]
    fn an_answer_must_name_its_own_request_and_an_offered_option() {
        let request = PermissionRequest {
            id: "r1".to_owned(),
            title: "Run a command?".to_owned(),
            detail: "cargo xtask ci".to_owned(),
            options: vec!["Allow once".to_owned(), "Deny".to_owned()],
        };
        let ok = PermissionAnswer { request_id: "r1".to_owned(), choice: "Allow once".to_owned() };
        assert!(request.accepts(&ok).is_ok());
        let wrong_request = PermissionAnswer { request_id: "r2".to_owned(), choice: "Deny".to_owned() };
        assert!(request.accepts(&wrong_request).is_err());
        let invented = PermissionAnswer { request_id: "r1".to_owned(), choice: "Always".to_owned() };
        assert!(request.accepts(&invented).is_err());
    }
}
