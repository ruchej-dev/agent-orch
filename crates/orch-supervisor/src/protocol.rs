//! The JSONL wire protocol served on the supervisor's local Unix socket (ADR 0001).
//!
//! Records:
//! - request: `{"id":"c1","command":"list_streams", ...fields}`
//! - response: `{"type":"response","id":"c1","ok":true,"result":{...}}` or `"ok":false,"error":"..."`
//! - pushed event: `{"type":"event","kind":"agent","stream":"dev","seq":3,"event":{...}}`
//!
//! The protocol is deliberately shaped like a network protocol (`id` correlation, stream keys and
//! sequence numbers) so a later client on another transport is the same protocol, not a rewrite.

use std::fmt;
use std::path::PathBuf;

use orch_backend::{ModelCatalog, PermissionRules};
use orch_core::json::Json;
use orch_core::{
    AgentEvent, AgentUsage, ModelChoice, PermissionAnswer, PermissionRequest, ResourceUsage, Status, StreamKey,
    UsageSummary,
};

use crate::config::ChiefPermissionPolicy;
use crate::runtime::{LoggedEvent, StreamView};
use crate::supervisor::{ChiefAccess, ChiefAccessRule, ChiefAccessUpdate, OpenPermission, SupervisorEvent};
use crate::tasks::{Task, TaskStatus};

/// A protocol record did not match the schema, in a sentence a reader can act on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProtocolError(pub String);

impl ProtocolError {
    /// Wraps a sentence describing the wrong field or record.
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ProtocolError {}

/// Builds a successful response carrying `result`.
pub fn ok_response(id: Option<&str>, result: Json) -> Json {
    Json::object(vec![
        ("type", Json::string("response")),
        ("id", id.map(Json::string).unwrap_or(Json::Null)),
        ("ok", Json::Bool(true)),
        ("result", result),
    ])
}

/// Builds a failed response carrying a readable `error`.
pub fn error_response(id: Option<&str>, error: &str) -> Json {
    Json::object(vec![
        ("type", Json::string("response")),
        ("id", id.map(Json::string).unwrap_or(Json::Null)),
        ("ok", Json::Bool(false)),
        ("error", Json::string(error)),
    ])
}

/// Serializes a provider/model profile.
pub fn model_to_json(model: &ModelChoice) -> Json {
    Json::object(vec![
        ("provider", model.provider.as_deref().map(Json::string).unwrap_or(Json::Null)),
        ("model", Json::string(model.model.clone())),
    ])
}

/// Parses a provider/model profile.
pub fn model_from_json(json: &Json) -> Result<ModelChoice, ProtocolError> {
    let Some(fields) = json.as_object() else {
        return Err(ProtocolError::new(format!("`model` must be an object, found {}", json.kind())));
    };
    let mut provider = None;
    let mut model = None;
    for (name, value) in fields {
        match name.as_str() {
            "provider" => match value {
                Json::Null => provider = None,
                Json::String(text) => provider = Some(text.clone()),
                other => {
                    return Err(ProtocolError::new(format!(
                        "`model.provider` must be a string or null, found {}",
                        other.kind()
                    )));
                }
            },
            "model" => match value {
                Json::String(text) => model = Some(text.clone()),
                other => {
                    return Err(ProtocolError::new(format!("`model.model` must be a string, found {}", other.kind())));
                }
            },
            other => {
                return Err(ProtocolError::new(format!(
                    "unknown field `{other}` in `model` (allowed: model, provider)"
                )));
            }
        }
    }
    let model = model.ok_or_else(|| ProtocolError::new("`model` is missing `model`"))?;
    Ok(ModelChoice { provider, model })
}

/// Serializes a backend's model catalog: its providers and its provider/model models.
pub fn model_catalog_to_json(catalog: &ModelCatalog) -> Json {
    Json::object(vec![
        ("providers", Json::array(catalog.providers.iter().cloned().map(Json::string).collect())),
        ("models", Json::array(catalog.models.iter().map(model_to_json).collect())),
    ])
}

/// Parses a backend's model catalog from a `list_models` response.
pub fn model_catalog_from_json(json: &Json) -> Result<ModelCatalog, ProtocolError> {
    let providers = match json.get("providers") {
        Some(Json::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| ProtocolError::new("every model catalog provider must be a string"))
            })
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err(ProtocolError::new("`providers` must be an array of strings")),
        None => return Err(ProtocolError::new("model catalog is missing `providers`")),
    };
    let models = match json.get("models") {
        Some(Json::Array(items)) => items.iter().map(model_from_json).collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err(ProtocolError::new("`models` must be an array of model objects")),
        None => return Err(ProtocolError::new("model catalog is missing `models`")),
    };
    Ok(ModelCatalog { providers, models })
}

/// Serializes an accelerated/backend usage report.
pub fn agent_usage_to_json(usage: &AgentUsage) -> Json {
    Json::object(vec![
        ("input", Json::integer(i64::try_from(usage.input).unwrap_or(i64::MAX))),
        ("output", Json::integer(i64::try_from(usage.output).unwrap_or(i64::MAX))),
        ("cache_read", Json::integer(i64::try_from(usage.cache_read).unwrap_or(i64::MAX))),
        ("cache_write", Json::integer(i64::try_from(usage.cache_write).unwrap_or(i64::MAX))),
        ("total_tokens", Json::integer(i64::try_from(usage.total_tokens).unwrap_or(i64::MAX))),
        ("cost_micros", Json::integer(i64::try_from(usage.cost_micros).unwrap_or(i64::MAX))),
        (
            "context_window",
            usage
                .context_window
                .map(|value| Json::integer(i64::try_from(value).unwrap_or(i64::MAX)))
                .unwrap_or(Json::Null),
        ),
        ("auto_compact", usage.auto_compact.map(Json::Bool).unwrap_or(Json::Null)),
    ])
}

/// Parses a backend usage report.
pub fn agent_usage_from_json(json: &Json) -> Result<AgentUsage, ProtocolError> {
    let optional_bool = |field: &str| -> Result<Option<bool>, ProtocolError> {
        match json.get(field) {
            None | Some(Json::Null) => Ok(None),
            Some(Json::Bool(value)) => Ok(Some(*value)),
            Some(other) => {
                Err(ProtocolError::new(format!("`{field}` must be a boolean or null, found {}", other.kind())))
            }
        }
    };
    let optional_u64 = |field: &str| -> Result<Option<u64>, ProtocolError> {
        match json.get(field) {
            None | Some(Json::Null) => Ok(None),
            Some(value) => {
                let raw = value
                    .as_i64()
                    .ok_or_else(|| ProtocolError::new(format!("`{field}` must be a non-negative integer")))?;
                Ok(Some(
                    u64::try_from(raw)
                        .map_err(|_| ProtocolError::new(format!("`{field}` must be a non-negative integer")))?,
                ))
            }
        }
    };
    let required_u64 = |field: &str| -> Result<u64, ProtocolError> {
        optional_u64(field)?.ok_or_else(|| ProtocolError::new(format!("usage is missing `{field}`")))
    };
    Ok(AgentUsage {
        input: required_u64("input")?,
        output: required_u64("output")?,
        cache_read: required_u64("cache_read")?,
        cache_write: required_u64("cache_write")?,
        total_tokens: required_u64("total_tokens")?,
        cost_micros: required_u64("cost_micros")?,
        context_window: optional_u64("context_window")?,
        auto_compact: optional_bool("auto_compact")?,
    })
}

/// Serializes a stream's accumulated usage summary.
pub fn usage_summary_to_json(summary: &UsageSummary) -> Json {
    Json::object(vec![
        ("input", Json::integer(i64::try_from(summary.input).unwrap_or(i64::MAX))),
        ("output", Json::integer(i64::try_from(summary.output).unwrap_or(i64::MAX))),
        ("cache_read", Json::integer(i64::try_from(summary.cache_read).unwrap_or(i64::MAX))),
        ("cache_write", Json::integer(i64::try_from(summary.cache_write).unwrap_or(i64::MAX))),
        ("cost_micros", Json::integer(i64::try_from(summary.cost_micros).unwrap_or(i64::MAX))),
        ("context_tokens", Json::integer(i64::try_from(summary.context_tokens).unwrap_or(i64::MAX))),
        (
            "context_window",
            summary
                .context_window
                .map(|value| Json::integer(i64::try_from(value).unwrap_or(i64::MAX)))
                .unwrap_or(Json::Null),
        ),
        ("auto_compact", Json::Bool(summary.auto_compact)),
        (
            "cache_hit_tenths",
            summary.cache_hit_tenths.map(|value| Json::integer(i64::from(value))).unwrap_or(Json::Null),
        ),
    ])
}

/// Parses a stream's accumulated usage summary; an old snapshot without one is all zeroes.
pub fn usage_summary_from_json(json: &Json) -> Result<UsageSummary, ProtocolError> {
    let optional_u64 = |field: &str| -> Result<Option<u64>, ProtocolError> {
        match json.get(field) {
            None | Some(Json::Null) => Ok(None),
            Some(value) => {
                let raw = value
                    .as_i64()
                    .ok_or_else(|| ProtocolError::new(format!("`{field}` must be a non-negative integer")))?;
                Ok(Some(
                    u64::try_from(raw)
                        .map_err(|_| ProtocolError::new(format!("`{field}` must be a non-negative integer")))?,
                ))
            }
        }
    };
    let cache_hit_tenths = match json.get("cache_hit_tenths") {
        None | Some(Json::Null) => None,
        Some(value) => {
            let raw = value
                .as_i64()
                .ok_or_else(|| ProtocolError::new("`cache_hit_tenths` must be a non-negative integer or null"))?;
            let tenths =
                u16::try_from(raw).map_err(|_| ProtocolError::new("`cache_hit_tenths` is out of range for u16"))?;
            Some(tenths)
        }
    };
    Ok(UsageSummary {
        input: optional_u64("input")?.unwrap_or(0),
        output: optional_u64("output")?.unwrap_or(0),
        cache_read: optional_u64("cache_read")?.unwrap_or(0),
        cache_write: optional_u64("cache_write")?.unwrap_or(0),
        cost_micros: optional_u64("cost_micros")?.unwrap_or(0),
        context_tokens: optional_u64("context_tokens")?.unwrap_or(0),
        context_window: optional_u64("context_window")?,
        auto_compact: json.get("auto_compact").and_then(Json::as_bool).unwrap_or(false),
        cache_hit_tenths,
    })
}

/// Serializes one stream record for `list_streams` responses.
pub fn stream_view_to_json(view: &StreamView) -> Json {
    Json::object(vec![
        ("key", Json::string(view.key.as_str())),
        ("workdir", Json::string(view.workdir.to_string_lossy().into_owned())),
        ("label", view.label.as_deref().map(Json::string).unwrap_or(Json::Null)),
        ("group", view.group.as_deref().map(Json::string).unwrap_or(Json::Null)),
        ("backend", Json::string(view.backend.clone())),
        ("model", model_to_json(&view.model)),
        ("status", Json::string(view.status.word())),
        ("exit_code", view.exit_code.map(|code| Json::integer(i64::from(code))).unwrap_or(Json::Null)),
        ("pending_prompts", Json::integer(i64::try_from(view.pending_prompts).unwrap_or(i64::MAX))),
        ("open_permissions", Json::array(view.open_permissions.iter().map(permission_request_to_json).collect())),
        ("usage", usage_summary_to_json(&view.usage)),
        ("thinking_level", view.thinking_level.as_deref().map(Json::string).unwrap_or(Json::Null)),
        ("resources", view.resources.map(|usage| resource_usage_to_json(&usage)).unwrap_or(Json::Null)),
        ("reasoning", view.reasoning.as_deref().map(Json::string).unwrap_or(Json::Null)),
        ("reasoning_finished", Json::Bool(view.reasoning_finished)),
    ])
}

/// Serializes one stream's CPU and memory sample.
pub fn resource_usage_to_json(usage: &ResourceUsage) -> Json {
    Json::object(vec![
        ("memory_bytes", Json::integer(i64::try_from(usage.memory_bytes).unwrap_or(i64::MAX))),
        ("cpu_tenths", usage.cpu_tenths.map(|value| Json::integer(i64::from(value))).unwrap_or(Json::Null)),
    ])
}

/// Parses one stream's CPU and memory sample.
pub fn resource_usage_from_json(json: &Json) -> Result<ResourceUsage, ProtocolError> {
    let memory_bytes = json
        .get("memory_bytes")
        .and_then(Json::as_i64)
        .and_then(|value| u64::try_from(value).ok())
        .ok_or_else(|| ProtocolError::new("`resources.memory_bytes` must be a non-negative integer"))?;
    let cpu_tenths = match json.get("cpu_tenths") {
        None | Some(Json::Null) => None,
        Some(value) => {
            let raw = value
                .as_i64()
                .ok_or_else(|| ProtocolError::new("`resources.cpu_tenths` must be a non-negative integer or null"))?;
            Some(
                u32::try_from(raw)
                    .map_err(|_| ProtocolError::new("`resources.cpu_tenths` must be a non-negative integer"))?,
            )
        }
    };
    Ok(ResourceUsage { memory_bytes, cpu_tenths })
}

/// Parses a stream record from a `list_streams` response.
pub fn stream_view_from_json(json: &Json) -> Result<StreamView, ProtocolError> {
    let key_text = required_str(json, "key")?;
    let key = StreamKey::new(key_text)
        .map_err(|error| ProtocolError::new(format!("stream record has an invalid `key`: {error}")))?;
    let workdir = PathBuf::from(required_str(json, "workdir")?);
    let label = optional_str(json, "label")?;
    let group = optional_str(json, "group")?;
    let backend = required_str(json, "backend")?.to_owned();
    let model_json = json.get("model").ok_or_else(|| ProtocolError::new("stream record is missing `model`"))?;
    let model = model_from_json(model_json)?;
    let status_word = required_str(json, "status")?;
    let status = status_from_word(status_word)
        .ok_or_else(|| ProtocolError::new(format!("unknown stream status `{status_word}`")))?;
    let exit_code = match json.get("exit_code") {
        Some(Json::Null) | None => None,
        Some(value) => {
            let code = value.as_i64().ok_or_else(|| ProtocolError::new("`exit_code` must be an integer or null"))?;
            Some(i32::try_from(code).map_err(|_| ProtocolError::new("`exit_code` is out of range for i32"))?)
        }
    };
    let pending_prompts = match json.get("pending_prompts") {
        Some(value) => {
            usize::try_from(value.as_i64().ok_or_else(|| ProtocolError::new("`pending_prompts` must be an integer"))?)
                .map_err(|_| ProtocolError::new("`pending_prompts` must not be negative"))?
        }
        None => 0,
    };
    let open_permissions = match json.get("open_permissions") {
        Some(Json::Array(items)) => items.iter().map(permission_request_from_json).collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err(ProtocolError::new("`open_permissions` must be an array")),
        None => Vec::new(),
    };
    let usage = match json.get("usage") {
        Some(value) => usage_summary_from_json(value)?,
        None => UsageSummary::default(),
    };
    let thinking_level = optional_str(json, "thinking_level")?;
    let resources = match json.get("resources") {
        None | Some(Json::Null) => None,
        Some(value) => Some(resource_usage_from_json(value)?),
    };
    let reasoning = optional_str(json, "reasoning")?;
    let reasoning_finished = match json.get("reasoning_finished") {
        None | Some(Json::Null) => false,
        Some(Json::Bool(value)) => *value,
        Some(other) => {
            return Err(ProtocolError::new(format!("`reasoning_finished` must be a boolean, found {}", other.kind())));
        }
    };
    Ok(StreamView {
        key,
        workdir,
        label,
        group,
        backend,
        model,
        status,
        exit_code,
        pending_prompts,
        open_permissions,
        usage,
        thinking_level,
        resources,
        reasoning,
        reasoning_finished,
    })
}

/// Serializes a logged agent event with its stream sequence number.
pub fn logged_event_to_json(logged: &LoggedEvent) -> Json {
    Json::object(vec![
        ("seq", Json::integer(i64::try_from(logged.seq).unwrap_or(i64::MAX))),
        ("event", agent_event_to_json(&logged.event)),
    ])
}

/// Parses a logged agent event.
pub fn logged_event_from_json(json: &Json) -> Result<LoggedEvent, ProtocolError> {
    let seq = json
        .get("seq")
        .and_then(Json::as_i64)
        .and_then(|value| u64::try_from(value).ok())
        .ok_or_else(|| ProtocolError::new("logged event needs a non-negative integer `seq`"))?;
    let event_json = json.get("event").ok_or_else(|| ProtocolError::new("logged event is missing `event`"))?;
    Ok(LoggedEvent { seq, event: agent_event_from_json(event_json)? })
}

/// Serializes one permission request.
pub fn permission_request_to_json(request: &PermissionRequest) -> Json {
    Json::object(vec![
        ("id", Json::string(request.id.clone())),
        ("title", Json::string(request.title.clone())),
        ("detail", Json::string(request.detail.clone())),
        ("options", Json::array(request.options.iter().cloned().map(Json::string).collect())),
    ])
}

/// Parses one permission request.
pub fn permission_request_from_json(json: &Json) -> Result<PermissionRequest, ProtocolError> {
    let id = required_str(json, "id")?.to_owned();
    let title = required_str(json, "title")?.to_owned();
    let detail = required_str(json, "detail")?.to_owned();
    let options = match json.get("options") {
        Some(Json::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| ProtocolError::new("every permission option must be a string"))
            })
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err(ProtocolError::new("`options` must be an array of strings")),
        None => return Err(ProtocolError::new("permission request is missing `options`")),
    };
    Ok(PermissionRequest { id, title, detail, options })
}

/// Serializes one open permission request across the queue with its stream key.
pub fn open_permission_to_json(open: &OpenPermission) -> Json {
    let mut fields = vec![("stream".to_owned(), Json::string(open.stream.as_str()))];
    if let Json::Object(inner) = permission_request_to_json(&open.request) {
        fields.extend(inner);
    }
    Json::Object(fields)
}

/// Parses one entry of the supervisor's permission queue.
pub fn open_permission_from_json(json: &Json) -> Result<OpenPermission, ProtocolError> {
    let stream_text = required_str(json, "stream")?;
    let stream = StreamKey::new(stream_text)
        .map_err(|error| ProtocolError::new(format!("permission entry has an invalid `stream`: {error}")))?;
    let request = permission_request_from_json(json)?;
    Ok(OpenPermission { stream, request })
}

/// Serializes a normalised agent event for agent pushes and `get_log`.
pub fn agent_event_to_json(event: &AgentEvent) -> Json {
    match event {
        AgentEvent::Started { detail } => {
            Json::object(vec![("type", Json::string("started")), ("detail", Json::string(detail.clone()))])
        }
        AgentEvent::Message { text } => {
            Json::object(vec![("type", Json::string("message")), ("text", Json::string(text.clone()))])
        }
        AgentEvent::Prompt { sent_by, text } => Json::object(vec![
            ("type", Json::string("prompt")),
            ("sent_by", Json::string(sent_by.clone())),
            ("text", Json::string(text.clone())),
        ]),
        AgentEvent::ToolCall { name, summary } => Json::object(vec![
            ("type", Json::string("tool_call")),
            ("name", Json::string(name.clone())),
            ("summary", Json::string(summary.clone())),
        ]),
        AgentEvent::ToolResult { name, ok, summary } => Json::object(vec![
            ("type", Json::string("tool_result")),
            ("name", Json::string(name.clone())),
            ("ok", Json::Bool(*ok)),
            ("summary", Json::string(summary.clone())),
        ]),
        AgentEvent::Permission(request) => {
            let mut fields = vec![("type".to_owned(), Json::string("permission"))];
            if let Json::Object(inner) = permission_request_to_json(request) {
                fields.extend(inner);
            }
            Json::Object(fields)
        }
        AgentEvent::TurnEnded => Json::object(vec![("type", Json::string("turn_ended"))]),
        AgentEvent::Usage(usage) => {
            let mut fields = vec![("type".to_owned(), Json::string("usage"))];
            if let Json::Object(inner) = agent_usage_to_json(usage) {
                fields.extend(inner);
            }
            Json::Object(fields)
        }
        AgentEvent::ThinkingLevelChanged { level } => {
            Json::object(vec![("type", Json::string("thinking_level_changed")), ("level", Json::string(level.clone()))])
        }
        AgentEvent::Image { path } => {
            Json::object(vec![("type", Json::string("image")), ("path", Json::string(path.clone()))])
        }
        AgentEvent::Command { command, exclude_from_context } => Json::object(vec![
            ("type", Json::string("command")),
            ("command", Json::string(command.clone())),
            ("exclude_from_context", Json::Bool(*exclude_from_context)),
        ]),
        AgentEvent::CommandOutput { text } => {
            Json::object(vec![("type", Json::string("command_output")), ("text", Json::string(text.clone()))])
        }
        AgentEvent::CommandFinished { exit_code, cancelled } => Json::object(vec![
            ("type", Json::string("command_finished")),
            ("exit_code", exit_code.map(|code| Json::integer(i64::from(code))).unwrap_or(Json::Null)),
            ("cancelled", Json::Bool(*cancelled)),
        ]),
        AgentEvent::Reasoning { text } => {
            Json::object(vec![("type", Json::string("reasoning")), ("text", Json::string(text.clone()))])
        }
        AgentEvent::Failed { message } => {
            Json::object(vec![("type", Json::string("failed")), ("message", Json::string(message.clone()))])
        }
        AgentEvent::Exited { code } => Json::object(vec![
            ("type", Json::string("exited")),
            ("code", code.map(|value| Json::integer(i64::from(value))).unwrap_or(Json::Null)),
        ]),
    }
}

/// Parses a normalised agent event.
pub fn agent_event_from_json(json: &Json) -> Result<AgentEvent, ProtocolError> {
    let kind = required_str(json, "type")?;
    match kind {
        "started" => Ok(AgentEvent::Started { detail: required_str(json, "detail")?.to_owned() }),
        "message" => Ok(AgentEvent::Message { text: required_str(json, "text")?.to_owned() }),
        "prompt" => Ok(AgentEvent::Prompt {
            sent_by: required_str(json, "sent_by")?.to_owned(),
            text: required_str(json, "text")?.to_owned(),
        }),
        "tool_call" => Ok(AgentEvent::ToolCall {
            name: required_str(json, "name")?.to_owned(),
            summary: required_str(json, "summary")?.to_owned(),
        }),
        "tool_result" => Ok(AgentEvent::ToolResult {
            name: required_str(json, "name")?.to_owned(),
            ok: json
                .get("ok")
                .and_then(Json::as_bool)
                .ok_or_else(|| ProtocolError::new("`tool_result` needs a boolean `ok`"))?,
            summary: required_str(json, "summary")?.to_owned(),
        }),
        "permission" => Ok(AgentEvent::Permission(permission_request_from_json(json)?)),
        "reasoning" => Ok(AgentEvent::Reasoning { text: required_str(json, "text")?.to_owned() }),
        "turn_ended" => Ok(AgentEvent::TurnEnded),
        "usage" => Ok(AgentEvent::Usage(agent_usage_from_json(json)?)),
        "thinking_level_changed" => {
            Ok(AgentEvent::ThinkingLevelChanged { level: required_str(json, "level")?.to_owned() })
        }
        "image" => Ok(AgentEvent::Image { path: required_str(json, "path")?.to_owned() }),
        "command" => Ok(AgentEvent::Command {
            command: required_str(json, "command")?.to_owned(),
            exclude_from_context: json
                .get("exclude_from_context")
                .and_then(Json::as_bool)
                .ok_or_else(|| ProtocolError::new("`command` needs a boolean `exclude_from_context`"))?,
        }),
        "command_output" => Ok(AgentEvent::CommandOutput { text: required_str(json, "text")?.to_owned() }),
        "command_finished" => {
            let exit_code = match json.get("exit_code") {
                Some(Json::Null) | None => None,
                Some(value) => {
                    let raw = value
                        .as_i64()
                        .ok_or_else(|| ProtocolError::new("`command_finished.exit_code` must be an integer or null"))?;
                    Some(
                        i32::try_from(raw)
                            .map_err(|_| ProtocolError::new("`command_finished.exit_code` is out of range for i32"))?,
                    )
                }
            };
            let cancelled = json
                .get("cancelled")
                .and_then(Json::as_bool)
                .ok_or_else(|| ProtocolError::new("`command_finished` needs a boolean `cancelled`"))?;
            Ok(AgentEvent::CommandFinished { exit_code, cancelled })
        }
        "failed" => Ok(AgentEvent::Failed { message: required_str(json, "message")?.to_owned() }),
        "exited" => {
            let code = match json.get("code") {
                Some(Json::Null) | None => None,
                Some(value) => {
                    let raw =
                        value.as_i64().ok_or_else(|| ProtocolError::new("`exited.code` must be an integer or null"))?;
                    Some(i32::try_from(raw).map_err(|_| ProtocolError::new("`exited.code` is out of range for i32"))?)
                }
            };
            Ok(AgentEvent::Exited { code })
        }
        other => Err(ProtocolError::new(format!("unknown agent event type `{other}`"))),
    }
}

/// Serializes permission rules (built-in defaults or `orch.json` overrides).
pub fn permission_rules_to_json(rules: &PermissionRules) -> Json {
    let side = |allow: bool| {
        let (paths, commands) =
            if allow { (&rules.allow_paths, &rules.allow_commands) } else { (&rules.deny_paths, &rules.deny_commands) };
        Json::object(vec![
            ("paths", Json::array(paths.iter().cloned().map(Json::string).collect())),
            ("commands", Json::array(commands.iter().cloned().map(Json::string).collect())),
        ])
    };
    Json::object(vec![("allow", side(true)), ("deny", side(false))])
}

/// Parses permission rules from protocol JSON.
pub fn permission_rules_from_json(json: &Json) -> Result<PermissionRules, ProtocolError> {
    let side = |name: &str| -> Result<(Vec<String>, Vec<String>), ProtocolError> {
        let value =
            json.get(name).ok_or_else(|| ProtocolError::new(format!("permission rules are missing `{name}`")))?;
        let list = |field: &str| -> Result<Vec<String>, ProtocolError> {
            match value.get(field) {
                Some(Json::Array(items)) => items
                    .iter()
                    .map(|item| {
                        item.as_str().map(str::to_owned).ok_or_else(|| {
                            ProtocolError::new(format!("every permission `{name}.{field}` entry must be a string"))
                        })
                    })
                    .collect(),
                Some(other) => {
                    Err(ProtocolError::new(format!("`{name}.{field}` must be an array, found {}", other.kind())))
                }
                None => Err(ProtocolError::new(format!("permission `{name}` is missing `{field}`"))),
            }
        };
        let paths = list("paths")?;
        let commands = list("commands")?;
        Ok((paths, commands))
    };
    let (allow_paths, allow_commands) = side("allow")?;
    let (deny_paths, deny_commands) = side("deny")?;
    Ok(PermissionRules { allow_paths, deny_paths, allow_commands, deny_commands })
}

/// Serializes the chief access summary response.
pub fn chief_access_to_json(access: &ChiefAccess) -> Json {
    let rules: Vec<Json> = access
        .effective
        .iter()
        .map(|rule| {
            Json::object(vec![
                ("kind", Json::string(rule.kind.clone())),
                ("action", Json::string(rule.action.clone())),
                ("pattern", Json::string(rule.pattern.clone())),
                ("source", Json::string(rule.source.clone())),
                ("shadowed", Json::Bool(rule.shadowed)),
            ])
        })
        .collect();
    Json::object(vec![
        ("chief", access.chief.as_deref().map(Json::string).unwrap_or(Json::Null)),
        ("policy", Json::string(access.policy.clone())),
        ("rules", Json::array(access.rules.iter().cloned().map(Json::string).collect())),
        ("overrides", permission_rules_to_json(&access.overrides)),
        ("builtin", permission_rules_to_json(&access.builtin)),
        ("effective", Json::array(rules)),
        ("config_path", access.config_path.as_deref().map(Json::string).unwrap_or(Json::Null)),
    ])
}

/// Parses the chief access summary response.
pub fn chief_access_from_json(json: &Json) -> Result<ChiefAccess, ProtocolError> {
    let chief = optional_str(json, "chief")?;
    let policy = required_str(json, "policy")?.to_owned();
    let rules = match json.get("rules") {
        Some(Json::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| ProtocolError::new("every chief access rule guidance entry must be a string"))
            })
            .collect::<Result<Vec<_>, _>>()?,
        Some(other) => {
            return Err(ProtocolError::new(format!("`rules` must be an array, found {}", other.kind())));
        }
        None => return Err(ProtocolError::new("chief access is missing `rules`")),
    };
    let overrides_json =
        json.get("overrides").ok_or_else(|| ProtocolError::new("chief access is missing `overrides`"))?;
    let builtin_json = json.get("builtin").ok_or_else(|| ProtocolError::new("chief access is missing `builtin`"))?;
    let overrides = permission_rules_from_json(overrides_json)?;
    let builtin = permission_rules_from_json(builtin_json)?;
    let effective = match json.get("effective") {
        Some(Json::Array(items)) => items
            .iter()
            .map(|item| {
                Ok(ChiefAccessRule {
                    kind: required_str(item, "kind")?.to_owned(),
                    action: required_str(item, "action")?.to_owned(),
                    pattern: required_str(item, "pattern")?.to_owned(),
                    source: required_str(item, "source")?.to_owned(),
                    shadowed: item.get("shadowed").and_then(Json::as_bool).unwrap_or(false),
                })
            })
            .collect::<Result<Vec<ChiefAccessRule>, ProtocolError>>()?,
        Some(other) => {
            return Err(ProtocolError::new(format!("`effective` must be an array, found {}", other.kind())));
        }
        None => return Err(ProtocolError::new("chief access is missing `effective`")),
    };
    let config_path = optional_str(json, "config_path")?;
    Ok(ChiefAccess { chief, policy, rules, overrides, builtin, effective, config_path })
}

/// Serializes a chief access update request payload.
pub fn chief_access_update_to_json(update: &ChiefAccessUpdate) -> Json {
    let mut fields = Vec::new();
    if let Some(policy) = update.policy {
        fields.push(("policy", Json::string(policy.word())));
    }
    if let Some(rules) = &update.permission_rules {
        fields.push(("permission_rules", Json::array(rules.iter().cloned().map(Json::string).collect())));
    }
    if let Some(overrides) = &update.overrides {
        fields.push(("overrides", permission_rules_to_json(overrides)));
    }
    Json::object(fields)
}

/// Parses the edit fields of an `update_chief_access` request.
pub fn chief_access_update_from_json(json: &Json) -> Result<ChiefAccessUpdate, ProtocolError> {
    let policy = match json.get("policy") {
        None | Some(Json::Null) => None,
        Some(Json::String(text)) => {
            Some(ChiefPermissionPolicy::parse(text).map_err(|error| ProtocolError::new(error.0))?)
        }
        Some(other) => {
            return Err(ProtocolError::new(format!("`policy` must be a string, found {}", other.kind())));
        }
    };
    let permission_rules = match json.get("permission_rules") {
        None | Some(Json::Null) => None,
        Some(Json::Array(items)) => {
            let mut rules = Vec::with_capacity(items.len());
            for item in items {
                let rule = item
                    .as_str()
                    .ok_or_else(|| ProtocolError::new("every `permission_rules` entry must be a string"))?;
                if rule.trim().is_empty() {
                    return Err(ProtocolError::new("every `permission_rules` entry must be non-empty"));
                }
                rules.push(rule.to_owned());
            }
            Some(rules)
        }
        Some(other) => {
            return Err(ProtocolError::new(format!(
                "`permission_rules` must be an array of strings, found {}",
                other.kind()
            )));
        }
    };
    let overrides = match json.get("overrides") {
        None | Some(Json::Null) => None,
        Some(value) => Some(permission_rules_from_json(value)?),
    };
    Ok(ChiefAccessUpdate { policy, permission_rules, overrides })
}

/// Serializes one ordered-list task.
pub fn task_to_json(task: &Task) -> Json {
    Json::object(vec![
        ("id", Json::string(task.id.clone())),
        ("title", Json::string(task.title.clone())),
        ("status", Json::string(task.status.word())),
        ("stream", task.stream.as_deref().map(Json::string).unwrap_or(Json::Null)),
    ])
}

/// Parses one ordered-list task, refusing unknown fields and malformed values.
pub fn task_from_json(json: &Json) -> Result<Task, ProtocolError> {
    let Some(fields) = json.as_object() else {
        return Err(ProtocolError::new(format!("a task must be an object, found {}", json.kind())));
    };
    let mut id = None;
    let mut title = None;
    let mut status = None;
    let mut stream = None;
    for (name, value) in fields {
        match name.as_str() {
            "id" => match value {
                Json::String(text) if !text.trim().is_empty() => id = Some(text.clone()),
                Json::String(_) => return Err(ProtocolError::new("`task.id` must not be empty")),
                other => {
                    return Err(ProtocolError::new(format!("`task.id` must be a string, found {}", other.kind())));
                }
            },
            "title" => match value {
                Json::String(text) if !text.trim().is_empty() => title = Some(text.clone()),
                Json::String(_) => return Err(ProtocolError::new("`task.title` must not be empty")),
                other => {
                    return Err(ProtocolError::new(format!("`task.title` must be a string, found {}", other.kind())));
                }
            },
            "status" => match value {
                Json::String(text) => {
                    let parsed = TaskStatus::from_word(text).ok_or_else(|| {
                        ProtocolError::new(format!(
                            "unknown task status `{text}` (expected queued, active, done or cancelled)"
                        ))
                    })?;
                    status = Some(parsed);
                }
                other => {
                    return Err(ProtocolError::new(format!("`task.status` must be a string, found {}", other.kind())));
                }
            },
            "stream" => match value {
                Json::Null => stream = None,
                Json::String(text) if !text.trim().is_empty() => stream = Some(text.clone()),
                Json::String(_) => {
                    return Err(ProtocolError::new("`task.stream` must not be empty; send null to clear it"));
                }
                other => {
                    return Err(ProtocolError::new(format!(
                        "`task.stream` must be a string or null, found {}",
                        other.kind()
                    )));
                }
            },
            other => {
                return Err(ProtocolError::new(format!(
                    "unknown field `{other}` in a task (allowed: id, title, status, stream)"
                )));
            }
        }
    }
    Ok(Task {
        id: id.ok_or_else(|| ProtocolError::new("task is missing `id`"))?,
        title: title.ok_or_else(|| ProtocolError::new("task is missing `title`"))?,
        status: status.ok_or_else(|| ProtocolError::new("task is missing `status`"))?,
        stream,
    })
}

/// Serializes the ordered task list as the `{"tasks": [...]}` reply payload.
pub fn tasks_to_json(tasks: &[Task]) -> Json {
    Json::object(vec![("tasks", Json::array(tasks.iter().map(task_to_json).collect()))])
}

/// Parses the `tasks` array of a list reply or `tasks` push event.
pub fn tasks_from_json(json: &Json) -> Result<Vec<Task>, ProtocolError> {
    let Some(items) = json.get("tasks").and_then(Json::as_array) else {
        return Err(ProtocolError::new("the task reply is missing a `tasks` array"));
    };
    items.iter().map(task_from_json).collect()
}

/// Serializes a supervisor report as a pushed event record.
pub fn supervisor_event_to_json(event: &SupervisorEvent) -> Json {
    match event {
        SupervisorEvent::StreamAdded { key } => Json::object(vec![
            ("type", Json::string("event")),
            ("kind", Json::string("stream_added")),
            ("stream", Json::string(key.as_str())),
        ]),
        SupervisorEvent::StreamUpdated { key } => Json::object(vec![
            ("type", Json::string("event")),
            ("kind", Json::string("stream_updated")),
            ("stream", Json::string(key.as_str())),
        ]),
        SupervisorEvent::StreamRemoved { key } => Json::object(vec![
            ("type", Json::string("event")),
            ("kind", Json::string("stream_removed")),
            ("stream", Json::string(key.as_str())),
        ]),
        SupervisorEvent::StatusChanged { key, status } => Json::object(vec![
            ("type", Json::string("event")),
            ("kind", Json::string("status")),
            ("stream", Json::string(key.as_str())),
            ("status", Json::string(status.word())),
        ]),
        SupervisorEvent::Agent { key, seq, event } => Json::object(vec![
            ("type", Json::string("event")),
            ("kind", Json::string("agent")),
            ("stream", Json::string(key.as_str())),
            ("seq", Json::integer(i64::try_from(*seq).unwrap_or(i64::MAX))),
            ("event", agent_event_to_json(event)),
        ]),
        SupervisorEvent::ModelChanged { key, model } => Json::object(vec![
            ("type", Json::string("event")),
            ("kind", Json::string("model")),
            ("stream", Json::string(key.as_str())),
            ("model", model_to_json(model)),
        ]),
        SupervisorEvent::PermissionAnswered { key, answer, answered_by } => Json::object(vec![
            ("type", Json::string("event")),
            ("kind", Json::string("permission_answered")),
            ("stream", Json::string(key.as_str())),
            ("request_id", Json::string(answer.request_id.clone())),
            ("choice", Json::string(answer.choice.clone())),
            ("answered_by", Json::string(answered_by.clone())),
        ]),
        SupervisorEvent::Restarted { key } => Json::object(vec![
            ("type", Json::string("event")),
            ("kind", Json::string("restarted")),
            ("stream", Json::string(key.as_str())),
        ]),
        SupervisorEvent::SessionReset { key } => Json::object(vec![
            ("type", Json::string("event")),
            ("kind", Json::string("session_reset")),
            ("stream", Json::string(key.as_str())),
        ]),
        SupervisorEvent::Notice { from, message } => Json::object(vec![
            ("type", Json::string("event")),
            ("kind", Json::string("notice")),
            ("from", Json::string(from.clone())),
            ("message", Json::string(message.clone())),
        ]),
        SupervisorEvent::ResourcesChanged { key, resources } => Json::object(vec![
            ("type", Json::string("event")),
            ("kind", Json::string("resources")),
            ("stream", Json::string(key.as_str())),
            ("resources", resources.as_ref().map(resource_usage_to_json).unwrap_or(Json::Null)),
        ]),
        SupervisorEvent::Reasoning { key, reasoning, finished } => Json::object(vec![
            ("type", Json::string("event")),
            ("kind", Json::string("reasoning")),
            ("stream", Json::string(key.as_str())),
            ("reasoning", reasoning.as_deref().map(Json::string).unwrap_or(Json::Null)),
            ("finished", Json::Bool(*finished)),
        ]),
        SupervisorEvent::Tasks { tasks } => Json::object(vec![
            ("type", Json::string("event")),
            ("kind", Json::string("tasks")),
            ("tasks", Json::array(tasks.iter().map(task_to_json).collect())),
        ]),
    }
}

/// Parses a permission answer from an `answer_permission` request.
pub fn permission_answer_from_json(json: &Json) -> Result<PermissionAnswer, ProtocolError> {
    Ok(PermissionAnswer {
        request_id: required_str(json, "request_id")?.to_owned(),
        choice: required_str(json, "choice")?.to_owned(),
    })
}

fn required_str<'a>(json: &'a Json, field: &str) -> Result<&'a str, ProtocolError> {
    json.get(field).and_then(Json::as_str).ok_or_else(|| ProtocolError::new(format!("missing string `{field}`")))
}

fn optional_str(json: &Json, field: &str) -> Result<Option<String>, ProtocolError> {
    match json.get(field) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::String(text)) => Ok(Some(text.clone())),
        Some(other) => Err(ProtocolError::new(format!("`{field}` must be a string or null, found {}", other.kind()))),
    }
}

fn status_from_word(word: &str) -> Option<Status> {
    match word {
        "idle" => Some(Status::Idle),
        "working" => Some(Status::Working),
        "waiting" => Some(Status::WaitingForPermission),
        "crashed" => Some(Status::Crashed),
        "resuming" => Some(Status::Resuming),
        "sleeping" => Some(Status::Sleeping),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_events_round_trip_through_json() -> Result<(), ProtocolError> {
        let events = vec![
            AgentEvent::Started { detail: "pid 1".to_owned() },
            AgentEvent::Message { text: "hi\n".to_owned() },
            AgentEvent::Prompt { sent_by: "person".to_owned(), text: "do it".to_owned() },
            AgentEvent::ToolCall { name: "read".to_owned(), summary: "a.rs".to_owned() },
            AgentEvent::ToolResult { name: "read".to_owned(), ok: false, summary: "denied".to_owned() },
            AgentEvent::Permission(PermissionRequest {
                id: "r1".to_owned(),
                title: "Run?".to_owned(),
                detail: "ls".to_owned(),
                options: vec!["Allow".to_owned(), "Deny".to_owned()],
            }),
            AgentEvent::TurnEnded,
            AgentEvent::Usage(AgentUsage {
                input: 1_000,
                output: 2_000,
                cache_read: 9_000,
                cache_write: 500,
                total_tokens: 500_000,
                cost_micros: 389_000,
                context_window: Some(1_000_000),
                auto_compact: Some(true),
            }),
            AgentEvent::Image { path: "/tmp/shot.png".to_owned() },
            AgentEvent::Command { command: "ls".to_owned(), exclude_from_context: false },
            AgentEvent::CommandOutput { text: "a b".to_owned() },
            AgentEvent::CommandFinished { exit_code: Some(2), cancelled: false },
            AgentEvent::ThinkingLevelChanged { level: "high".to_owned() },
            AgentEvent::Reasoning { text: "step one".to_owned() },
            AgentEvent::Failed { message: "boom".to_owned() },
            AgentEvent::Exited { code: Some(7) },
            AgentEvent::Exited { code: None },
        ];
        for event in events {
            let json = agent_event_to_json(&event);
            let text = json.to_json_string();
            let reparsed = Json::parse(&text).map_err(|error| ProtocolError::new(error.0))?;
            assert_eq!(agent_event_from_json(&reparsed)?, event);
        }
        Ok(())
    }

    #[test]
    fn chief_access_round_trips_with_effective_sources_and_shadows() -> Result<(), ProtocolError> {
        let builtin = PermissionRules {
            allow_paths: vec!["*".to_owned(), "**/.env.example".to_owned()],
            deny_paths: vec!["**/.ssh/**".to_owned()],
            allow_commands: vec!["*".to_owned()],
            deny_commands: vec!["sudo *".to_owned()],
        };
        let overrides = PermissionRules {
            allow_paths: vec!["/var/tmp/*".to_owned(), "**/.ssh/**".to_owned()],
            deny_paths: vec!["**/custom-secret/**".to_owned()],
            allow_commands: vec!["cargo *".to_owned(), "sudo *".to_owned()],
            deny_commands: vec!["curl *".to_owned()],
        };
        let access = ChiefAccess {
            chief: Some("chief".to_owned()),
            policy: "auto".to_owned(),
            rules: vec!["never read secrets".to_owned()],
            overrides: overrides.clone(),
            builtin: builtin.clone(),
            effective: vec![
                ChiefAccessRule {
                    kind: "path".to_owned(),
                    action: "allow".to_owned(),
                    pattern: "*".to_owned(),
                    source: "built-in".to_owned(),
                    shadowed: false,
                },
                ChiefAccessRule {
                    kind: "path".to_owned(),
                    action: "allow".to_owned(),
                    pattern: "**/.ssh/**".to_owned(),
                    source: "orch.json".to_owned(),
                    shadowed: true,
                },
                ChiefAccessRule {
                    kind: "command".to_owned(),
                    action: "deny".to_owned(),
                    pattern: "sudo *".to_owned(),
                    source: "orch.json".to_owned(),
                    shadowed: false,
                },
            ],
            config_path: Some("/tmp/orch.json".to_owned()),
        };
        let json = chief_access_to_json(&access);
        let reparsed = Json::parse(&json.to_json_string()).map_err(|error| ProtocolError::new(error.0))?;
        assert_eq!(chief_access_from_json(&reparsed)?, access);
        Ok(())
    }

    #[test]
    fn a_stream_record_round_trips_through_json() -> Result<(), ProtocolError> {
        let view = StreamView {
            key: StreamKey::new("dev").map_err(|error| ProtocolError::new(error.0))?,
            workdir: PathBuf::from("/tmp/dev"),
            label: Some("development".to_owned()),
            group: Some("core".to_owned()),
            backend: "fake".to_owned(),
            model: ModelChoice { provider: Some("p".to_owned()), model: "m".to_owned() },
            status: Status::Crashed,
            exit_code: Some(17),
            pending_prompts: 2,
            open_permissions: vec![PermissionRequest {
                id: "r1".to_owned(),
                title: "Run?".to_owned(),
                detail: "ls".to_owned(),
                options: vec!["Allow".to_owned()],
            }],
            usage: UsageSummary {
                input: 1_000,
                output: 2_000,
                cache_read: 9_000,
                cache_write: 500,
                cost_micros: 389_000,
                context_tokens: 500_000,
                context_window: Some(1_000_000),
                auto_compact: true,
                cache_hit_tenths: Some(900),
            },
            thinking_level: Some("high".to_owned()),
            resources: Some(ResourceUsage { memory_bytes: 128 * 1024 * 1024, cpu_tenths: Some(125) }),
            reasoning: Some("checking the diff".to_owned()),
            reasoning_finished: true,
        };
        let json = stream_view_to_json(&view);
        let text = json.to_json_string();
        let reparsed = Json::parse(&text).map_err(|error| ProtocolError::new(error.0))?;
        assert_eq!(stream_view_from_json(&reparsed)?, view);
        Ok(())
    }
}
