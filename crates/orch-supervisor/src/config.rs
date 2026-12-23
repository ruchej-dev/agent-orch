//! The stream's config row and the small workspace config that holds them.
//!
//! A stream is exactly what its config entry says — key, working directory, optional label, backend
//! and model profile (ADR 0005). Unknown fields are refused instead of being ignored, so a
//! project-specific field cannot slip in.

use std::fmt;
use std::path::{Path, PathBuf};

use orch_backend::PermissionRules;
use orch_core::json::Json;
use orch_core::{ModelChoice, StreamKey};

/// A config file could not be read or did not match the stream schema.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigError(pub String);

impl ConfigError {
    /// Wraps a sentence describing what is wrong.
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigError {}

/// How the chief agent may answer permission requests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChiefPermissionPolicy {
    /// Ask the owner: the chief may not answer permission requests itself.
    #[default]
    Ask,
    /// Let the chief answer permission requests itself following its rules.
    Auto,
}

impl ChiefPermissionPolicy {
    /// The config word for this policy.
    pub fn word(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Auto => "auto",
        }
    }

    /// Parses the config word.
    pub fn parse(word: &str) -> Result<Self, ConfigError> {
        match word {
            "ask" => Ok(Self::Ask),
            "auto" => Ok(Self::Auto),
            other => {
                Err(ConfigError::new(format!("`chief.permission_policy` must be `ask` or `auto`, found `{other}`")))
            }
        }
    }
}

/// One stream's config row: everything the supervisor needs to own a stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamSpec {
    /// The stream's stable key.
    pub key: StreamKey,
    /// The directory the stream's agent works in.
    pub workdir: PathBuf,
    /// Optional free text the console shows beside the key.
    pub label: Option<String>,
    /// Optional group name the console uses to fold streams into collapsible lists.
    pub group: Option<String>,
    /// The registered backend that runs this stream's agent.
    pub backend: String,
    /// The provider and model profile the stream starts with.
    pub model: ModelChoice,
}

impl StreamSpec {
    /// Builds a stream row without a label.
    pub fn new(key: StreamKey, workdir: impl Into<PathBuf>, backend: impl Into<String>, model: ModelChoice) -> Self {
        Self { key, workdir: workdir.into(), label: None, group: None, backend: backend.into(), model }
    }

    /// Attaches the optional free-text label.
    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Attaches the optional group name.
    pub fn with_group(mut self, group: impl Into<String>) -> Self {
        self.group = Some(group.into());
        self
    }

    /// Returns an actionable sentence when the stream's working directory is missing.
    pub fn missing_workdir_message(&self) -> Option<String> {
        if self.workdir.is_dir() {
            return None;
        }
        Some(format!(
            "stream `{}` cannot start: working directory `{}` no longer exists; restore it or update `workdir` in orch.json",
            self.key,
            self.workdir.display()
        ))
    }
}

/// The workspace config: the list of streams the supervisor owns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceConfig {
    /// Every stream in config order.
    pub streams: Vec<StreamSpec>,
    /// The stream that acts as the chief agent and receives the supervisor tools, when configured.
    pub chief: Option<StreamKey>,
    /// The stream that acts as the scratch assistant, when configured.
    pub assistant: Option<StreamKey>,
    /// Project-supplied extra instructions appended to the chief's system prompt.
    pub chief_instructions: Option<String>,
    /// Whether the chief may answer permission requests itself or must ask the owner.
    pub chief_permission_policy: ChiefPermissionPolicy,
    /// Project-supplied guidance lines for the chief's permission decisions.
    pub chief_permission_rules: Vec<String>,
    /// Extra path and command rules merged with the backend's built-in chief permissions.
    pub chief_permissions: PermissionRules,
    /// Seconds an idle non-chief stream keeps its process before sleeping; `None` means the default
    /// 30 minutes and `Some(0)` disables idle sleeping.
    pub idle_sleep_seconds: Option<u64>,
}

impl WorkspaceConfig {
    /// Reads and validates `orch.json` from `path`.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| ConfigError::new(format!("cannot read config `{}`: {error}", path.display())))?;
        Self::parse(&text)
    }

    /// Validates `orch.json` text against the stream schema.
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let json = Json::parse(text).map_err(|error| ConfigError::new(error.0))?;
        let root = match json {
            Json::Object(fields) => fields,
            other => {
                return Err(ConfigError::new(format!("the config must be a JSON object, found {}", other.kind())));
            }
        };
        let mut streams_value = None;
        let mut chief_value = None;
        let mut assistant_value = None;
        let mut idle_sleep_value = None;
        for (name, value) in root {
            match name.as_str() {
                "streams" => streams_value = Some(value),
                "chief" => chief_value = Some(value),
                "assistant" => assistant_value = Some(value),
                "idle_sleep_seconds" => match value {
                    Json::Null => idle_sleep_value = Some(None),
                    Json::Number(_) => {
                        let seconds = value
                            .as_i64()
                            .and_then(|raw| u64::try_from(raw).ok())
                            .ok_or_else(|| ConfigError::new("`idle_sleep_seconds` must be a non-negative integer"))?;
                        idle_sleep_value = Some(Some(seconds));
                    }
                    other => {
                        return Err(ConfigError::new(format!(
                            "`idle_sleep_seconds` must be a non-negative integer or null, found {}",
                            other.kind()
                        )));
                    }
                },
                other => {
                    return Err(ConfigError::new(format!(
                        "unknown field `{other}` in the config (allowed: assistant, chief, idle_sleep_seconds, streams)"
                    )));
                }
            }
        }
        let items = match streams_value {
            Some(Json::Array(items)) => items,
            Some(other) => {
                return Err(ConfigError::new(format!("`streams` must be an array, found {}", other.kind())));
            }
            None => return Err(ConfigError::new("the config is missing the `streams` array")),
        };
        let mut streams = Vec::with_capacity(items.len());
        let mut seen: Vec<StreamKey> = Vec::with_capacity(items.len());
        for item in items {
            let spec = parse_stream(item)?;
            if seen.contains(&spec.key) {
                return Err(ConfigError::new(format!("stream `{}` appears twice in the config", spec.key)));
            }
            seen.push(spec.key.clone());
            streams.push(spec);
        }
        let mut chief = None;
        let mut chief_instructions = None;
        let mut chief_permission_policy = ChiefPermissionPolicy::Ask;
        let mut chief_permission_rules = Vec::new();
        let mut chief_permissions = PermissionRules::default();
        match chief_value {
            None | Some(Json::Null) => {}
            Some(Json::String(text)) => {
                chief = Some(
                    StreamKey::new(&text)
                        .map_err(|error| ConfigError::new(format!("config `chief` is invalid: {error}")))?,
                );
            }
            Some(Json::Object(fields)) => {
                let mut stream_value = None;
                let mut instructions_value = None;
                let mut policy_value = None;
                let mut rules_value = None;
                let mut permission_value = None;
                for (name, value) in fields {
                    match name.as_str() {
                        "stream" => match value {
                            Json::Null => stream_value = Some(None),
                            Json::String(text) => stream_value = Some(Some(text)),
                            other => {
                                return Err(ConfigError::new(format!(
                                    "`chief.stream` must be a string or null, found {}",
                                    other.kind()
                                )));
                            }
                        },
                        "instructions" => match value {
                            Json::Null => instructions_value = Some(None),
                            Json::String(text) => instructions_value = Some(Some(text)),
                            other => {
                                return Err(ConfigError::new(format!(
                                    "`chief.instructions` must be a string or null, found {}",
                                    other.kind()
                                )));
                            }
                        },
                        "permission_policy" => match value {
                            Json::String(text) => policy_value = Some(ChiefPermissionPolicy::parse(&text)?),
                            other => {
                                return Err(ConfigError::new(format!(
                                    "`chief.permission_policy` must be a string, found {}",
                                    other.kind()
                                )));
                            }
                        },
                        "permission_rules" => match value {
                            Json::Array(items) => {
                                let mut rules = Vec::with_capacity(items.len());
                                for item in items {
                                    let rule = item.as_str().ok_or_else(|| {
                                        ConfigError::new("every `chief.permission_rules` entry must be a string")
                                    })?;
                                    rules.push(rule.to_owned());
                                }
                                rules_value = Some(rules);
                            }
                            other => {
                                return Err(ConfigError::new(format!(
                                    "`chief.permission_rules` must be an array of strings, found {}",
                                    other.kind()
                                )));
                            }
                        },
                        "permission" => {
                            permission_value = Some(parse_permission_overrides(value)?);
                        }
                        other => {
                            return Err(ConfigError::new(format!(
                                "unknown field `{other}` in `chief` (allowed: instructions, permission, permission_policy, permission_rules, stream)"
                            )));
                        }
                    }
                }
                let stream_text = match stream_value {
                    Some(Some(text)) => Some(text),
                    Some(None) => None,
                    None => Some("chief".to_owned()),
                };
                chief = match stream_text {
                    Some(text) => Some(
                        StreamKey::new(&text)
                            .map_err(|error| ConfigError::new(format!("`chief.stream` is invalid: {error}")))?,
                    ),
                    None => None,
                };
                chief_instructions = instructions_value.flatten();
                if let Some(policy) = policy_value {
                    chief_permission_policy = policy;
                }
                if let Some(rules) = rules_value {
                    chief_permission_rules = rules;
                }
                if let Some(rules) = permission_value {
                    chief_permissions = rules;
                }
            }
            Some(other) => {
                return Err(ConfigError::new(format!(
                    "`chief` must be a stream key string, an object or null, found {}",
                    other.kind()
                )));
            }
        }
        if let Some(key) = &chief
            && key.as_str() != "chief"
            && !streams.iter().any(|spec| &spec.key == key)
        {
            return Err(ConfigError::new(format!(
                "config `chief` names stream `{key}`, which is not in the `streams` list"
            )));
        }
        let assistant = match assistant_value {
            None | Some(Json::Null) => None,
            Some(Json::String(text)) => Some(
                StreamKey::new(&text)
                    .map_err(|error| ConfigError::new(format!("config `assistant` is invalid: {error}")))?,
            ),
            Some(Json::Object(fields)) => {
                let mut stream_value = None;
                for (name, value) in fields {
                    match name.as_str() {
                        "stream" => match value {
                            Json::Null => stream_value = Some(None),
                            Json::String(text) => stream_value = Some(Some(text)),
                            other => {
                                return Err(ConfigError::new(format!(
                                    "`assistant.stream` must be a string or null, found {}",
                                    other.kind()
                                )));
                            }
                        },
                        other => {
                            return Err(ConfigError::new(format!(
                                "unknown field `{other}` in `assistant` (allowed: stream)"
                            )));
                        }
                    }
                }
                match stream_value {
                    Some(Some(text)) => Some(
                        StreamKey::new(&text)
                            .map_err(|error| ConfigError::new(format!("`assistant.stream` is invalid: {error}")))?,
                    ),
                    Some(None) | None => Some(StreamKey::new("assistant").map_err(|error| ConfigError::new(error.0))?),
                }
            }
            Some(other) => {
                return Err(ConfigError::new(format!(
                    "`assistant` must be a stream key string, an object or null, found {}",
                    other.kind()
                )));
            }
        };
        if let Some(key) = &assistant
            && key.as_str() != "assistant"
            && !streams.iter().any(|spec| &spec.key == key)
        {
            return Err(ConfigError::new(format!(
                "config `assistant` names stream `{key}`, which is not in the `streams` list"
            )));
        }
        Ok(Self {
            streams,
            chief,
            assistant,
            chief_instructions,
            chief_permission_policy,
            chief_permission_rules,
            chief_permissions,
            idle_sleep_seconds: idle_sleep_value.flatten(),
        })
    }

    /// The workspace config as a JSON text that [`WorkspaceConfig::parse`] reads back unchanged.
    pub fn to_json_string(&self) -> String {
        let streams = self.streams.iter().map(stream_spec_to_json).collect();
        let mut fields = vec![("streams", Json::array(streams))];
        if let Some(seconds) = self.idle_sleep_seconds {
            let raw = i64::try_from(seconds).unwrap_or(i64::MAX);
            fields.push(("idle_sleep_seconds", Json::integer(raw)));
        }
        if let Some(assistant) = &self.assistant {
            fields.push(("assistant", Json::object(vec![("stream", Json::string(assistant.as_str()))])));
        }
        if self.chief.is_some()
            || self.chief_instructions.is_some()
            || self.chief_permission_policy != ChiefPermissionPolicy::Ask
            || !self.chief_permission_rules.is_empty()
            || !self.chief_permissions.is_empty()
        {
            let mut chief_fields = Vec::new();
            match &self.chief {
                Some(chief) => chief_fields.push(("stream", Json::string(chief.as_str()))),
                None => chief_fields.push(("stream", Json::Null)),
            }
            if let Some(instructions) = &self.chief_instructions {
                chief_fields.push(("instructions", Json::string(instructions.clone())));
            }
            chief_fields.push(("permission_policy", Json::string(self.chief_permission_policy.word())));
            if !self.chief_permission_rules.is_empty() {
                let rules = self.chief_permission_rules.iter().cloned().map(Json::string).collect();
                chief_fields.push(("permission_rules", Json::array(rules)));
            }
            if !self.chief_permissions.is_empty() {
                chief_fields.push(("permission", permission_overrides_to_json(&self.chief_permissions)));
            }
            fields.push(("chief", Json::object(chief_fields)));
        }
        Json::object(fields).to_json_string()
    }

    /// Writes the config to `path` atomically through a temporary file in the same directory.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|error| {
                ConfigError::new(format!("cannot create config directory `{}`: {error}", parent.display()))
            })?;
        }
        let name = path.file_name().and_then(|name| name.to_str()).unwrap_or("orch.json");
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        let temp = parent.join(format!(".{name}.tmp"));
        let text = format!("{}\n", self.to_json_string());
        std::fs::write(&temp, text).map_err(|error| {
            ConfigError::new(format!("cannot write temporary config `{}`: {error}", temp.display()))
        })?;
        std::fs::rename(&temp, path).map_err(|error| {
            let _ = std::fs::remove_file(&temp);
            ConfigError::new(format!("cannot replace config `{}`: {error}", path.display()))
        })?;
        Ok(())
    }
}

/// Serializes one stream's config row, omitting optional fields that are absent.
pub(crate) fn stream_spec_to_json(spec: &StreamSpec) -> Json {
    let mut fields = vec![
        ("key", Json::string(spec.key.as_str())),
        ("workdir", Json::string(spec.workdir.to_string_lossy().into_owned())),
    ];
    if let Some(label) = &spec.label {
        fields.push(("label", Json::string(label.clone())));
    }
    if let Some(group) = &spec.group {
        fields.push(("group", Json::string(group.clone())));
    }
    fields.push(("backend", Json::string(spec.backend.clone())));
    fields.push(("model", model_to_json(&spec.model)));
    Json::object(fields)
}

/// Parses one stream config row, refusing unknown fields and naming the stream in errors.
pub(crate) fn stream_spec_from_json(json: &Json) -> Result<StreamSpec, ConfigError> {
    parse_stream(json.clone())
}

/// Serializes a stream's provider/model profile.
pub(crate) fn model_to_json(model: &ModelChoice) -> Json {
    let mut fields = Vec::new();
    if let Some(provider) = &model.provider {
        fields.push(("provider", Json::string(provider.clone())));
    }
    fields.push(("model", Json::string(model.model.clone())));
    Json::object(fields)
}

fn parse_stream(json: Json) -> Result<StreamSpec, ConfigError> {
    let fields = match json {
        Json::Object(fields) => fields,
        other => {
            return Err(ConfigError::new(format!("each stream must be a JSON object, found {}", other.kind())));
        }
    };
    let mut key = None;
    let mut workdir = None;
    let mut label = None;
    let mut group = None;
    let mut backend = None;
    let mut model = None;
    for (name, value) in fields {
        match name.as_str() {
            "key" => key = Some(expect_string(value, "a stream `key`")?),
            "workdir" => workdir = Some(expect_string(value, "a stream `workdir`")?),
            "label" => label = Some(expect_string(value, "a stream `label`")?),
            "group" => group = Some(expect_string(value, "a stream `group`")?),
            "backend" => backend = Some(expect_string(value, "a stream `backend`")?),
            "model" => model = Some(parse_model(value)?),
            other => {
                return Err(ConfigError::new(format!(
                    "unknown field `{other}` in a stream entry (allowed: backend, group, key, label, model, workdir)"
                )));
            }
        }
    }
    let key_text = key.ok_or_else(|| ConfigError::new("a stream entry is missing `key`"))?;
    let key = StreamKey::new(&key_text)
        .map_err(|error| ConfigError::new(format!("stream `{key_text}` has an invalid key: {error}")))?;
    let workdir_text = workdir.ok_or_else(|| ConfigError::new(format!("stream `{key}` is missing `workdir`")))?;
    if workdir_text.is_empty() {
        return Err(ConfigError::new(format!("stream `{key}` has an empty `workdir`")));
    }
    if let Some(group_text) = &group
        && group_text.trim().is_empty()
    {
        return Err(ConfigError::new(format!("stream `{key}` has an empty `group`")));
    }
    let backend_text = backend.ok_or_else(|| ConfigError::new(format!("stream `{key}` is missing `backend`")))?;
    if backend_text.is_empty() {
        return Err(ConfigError::new(format!("stream `{key}` has an empty `backend`")));
    }
    let model = model.ok_or_else(|| ConfigError::new(format!("stream `{key}` is missing `model`")))?;
    Ok(StreamSpec { key, workdir: PathBuf::from(workdir_text), label, group, backend: backend_text, model })
}

fn parse_model(json: Json) -> Result<ModelChoice, ConfigError> {
    let fields = match json {
        Json::Object(fields) => fields,
        other => {
            return Err(ConfigError::new(format!("a stream `model` must be a JSON object, found {}", other.kind())));
        }
    };
    let mut provider = None;
    let mut model = None;
    for (name, value) in fields {
        match name.as_str() {
            "provider" => provider = Some(expect_string(value, "`model.provider`")?),
            "model" => model = Some(expect_string(value, "`model.model`")?),
            other => {
                return Err(ConfigError::new(format!("unknown field `{other}` in `model` (allowed: model, provider)")));
            }
        }
    }
    let model = model.ok_or_else(|| ConfigError::new("a stream `model` is missing `model`"))?;
    if model.is_empty() {
        return Err(ConfigError::new("a stream `model.model` is empty"));
    }
    if provider.as_deref().is_some_and(str::is_empty) {
        return Err(ConfigError::new("a stream `model.provider` is empty; omit it when the backend has no provider"));
    }
    Ok(ModelChoice { provider, model })
}

fn parse_permission_overrides(json: Json) -> Result<PermissionRules, ConfigError> {
    let fields = match json {
        Json::Object(fields) => fields,
        other => {
            return Err(ConfigError::new(format!("`chief.permission` must be a JSON object, found {}", other.kind())));
        }
    };
    let mut rules = PermissionRules::default();
    for (name, value) in fields {
        match name.as_str() {
            "allow" => parse_permission_side(value, &mut rules, true)?,
            "deny" => parse_permission_side(value, &mut rules, false)?,
            other => {
                return Err(ConfigError::new(format!(
                    "unknown field `{other}` in `chief.permission` (allowed: allow, deny)"
                )));
            }
        }
    }
    Ok(rules)
}

fn parse_permission_side(json: Json, rules: &mut PermissionRules, allow: bool) -> Result<(), ConfigError> {
    let fields = match json {
        Json::Object(fields) => fields,
        other => {
            return Err(ConfigError::new(format!(
                "`chief.permission.{}` must be a JSON object, found {}",
                if allow { "allow" } else { "deny" },
                other.kind()
            )));
        }
    };
    for (name, value) in fields {
        let target = match name.as_str() {
            "paths" => {
                if allow {
                    &mut rules.allow_paths
                } else {
                    &mut rules.deny_paths
                }
            }
            "commands" => {
                if allow {
                    &mut rules.allow_commands
                } else {
                    &mut rules.deny_commands
                }
            }
            other => {
                return Err(ConfigError::new(format!(
                    "unknown field `{other}` in `chief.permission.{}` (allowed: commands, paths)",
                    if allow { "allow" } else { "deny" }
                )));
            }
        };
        let items = match value {
            Json::Array(items) => items,
            other => {
                return Err(ConfigError::new(format!(
                    "`chief.permission.{}.{name}` must be an array of strings, found {}",
                    if allow { "allow" } else { "deny" },
                    other.kind()
                )));
            }
        };
        for item in items {
            let pattern = item.as_str().ok_or_else(|| {
                ConfigError::new(format!(
                    "every `chief.permission.{}.{name}` entry must be a non-empty string",
                    if allow { "allow" } else { "deny" }
                ))
            })?;
            if pattern.trim().is_empty() {
                return Err(ConfigError::new(format!(
                    "every `chief.permission.{}.{name}` entry must be a non-empty string",
                    if allow { "allow" } else { "deny" }
                )));
            }
            target.push(pattern.to_owned());
        }
    }
    Ok(())
}

fn permission_overrides_to_json(rules: &PermissionRules) -> Json {
    let mut fields = Vec::new();
    let allow = permission_side_to_json(&rules.allow_paths, &rules.allow_commands);
    if let Json::Object(items) = allow
        && !items.is_empty()
    {
        fields.push(("allow", Json::Object(items)));
    }
    let deny = permission_side_to_json(&rules.deny_paths, &rules.deny_commands);
    if let Json::Object(items) = deny
        && !items.is_empty()
    {
        fields.push(("deny", Json::Object(items)));
    }
    Json::object(fields)
}

fn permission_side_to_json(paths: &[String], commands: &[String]) -> Json {
    let mut fields = Vec::new();
    if !paths.is_empty() {
        fields.push(("paths", Json::array(paths.iter().cloned().map(Json::string).collect())));
    }
    if !commands.is_empty() {
        fields.push(("commands", Json::array(commands.iter().cloned().map(Json::string).collect())));
    }
    Json::object(fields)
}

fn expect_string(json: Json, what: &str) -> Result<String, ConfigError> {
    match json {
        Json::String(text) => Ok(text),
        other => Err(ConfigError::new(format!("{what} must be a string, found {}", other.kind()))),
    }
}
