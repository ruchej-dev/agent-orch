//! The stream's config row and the small workspace config that holds them.
//!
//! A stream is exactly what its config entry says — key, working directory, optional label, backend
//! and model profile (ADR 0005). Unknown fields are refused instead of being ignored, so a
//! project-specific field cannot slip in.

use std::fmt;
use std::path::{Path, PathBuf};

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

/// One stream's config row: everything the supervisor needs to own a stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamSpec {
    /// The stream's stable key.
    pub key: StreamKey,
    /// The directory the stream's agent works in.
    pub workdir: PathBuf,
    /// Optional free text the console shows beside the key.
    pub label: Option<String>,
    /// The registered backend that runs this stream's agent.
    pub backend: String,
    /// The provider and model profile the stream starts with.
    pub model: ModelChoice,
}

impl StreamSpec {
    /// Builds a stream row without a label.
    pub fn new(key: StreamKey, workdir: impl Into<PathBuf>, backend: impl Into<String>, model: ModelChoice) -> Self {
        Self { key, workdir: workdir.into(), label: None, backend: backend.into(), model }
    }

    /// Attaches the optional free-text label.
    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }
}

/// The workspace config: the list of streams the supervisor owns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceConfig {
    /// Every stream in config order.
    pub streams: Vec<StreamSpec>,
    /// The stream that acts as the chief agent and receives the supervisor tools, when configured.
    pub chief: Option<StreamKey>,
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
        for (name, value) in root {
            match name.as_str() {
                "streams" => streams_value = Some(value),
                "chief" => chief_value = Some(value),
                other => {
                    return Err(ConfigError::new(format!(
                        "unknown field `{other}` in the config (allowed: chief, streams)"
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
        let chief = match chief_value {
            None | Some(Json::Null) => None,
            Some(Json::String(text)) => Some(
                StreamKey::new(&text)
                    .map_err(|error| ConfigError::new(format!("config `chief` is invalid: {error}")))?,
            ),
            Some(other) => {
                return Err(ConfigError::new(format!(
                    "`chief` must be a stream key string or null, found {}",
                    other.kind()
                )));
            }
        };
        if let Some(key) = &chief
            && !streams.iter().any(|spec| &spec.key == key)
        {
            return Err(ConfigError::new(format!(
                "config `chief` names stream `{key}`, which is not in the `streams` list"
            )));
        }
        Ok(Self { streams, chief })
    }

    /// The workspace config as a JSON text that [`WorkspaceConfig::parse`] reads back unchanged.
    pub fn to_json_string(&self) -> String {
        let streams = self.streams.iter().map(stream_spec_to_json).collect();
        let mut fields = vec![("streams", Json::array(streams))];
        if let Some(chief) = &self.chief {
            fields.push(("chief", Json::string(chief.as_str())));
        }
        Json::object(fields).to_json_string()
    }

    /// Writes the config to `path`, creating its parent directory when needed.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|error| {
                ConfigError::new(format!("cannot create config directory `{}`: {error}", parent.display()))
            })?;
        }
        std::fs::write(path, format!("{}\n", self.to_json_string()))
            .map_err(|error| ConfigError::new(format!("cannot write config `{}`: {error}", path.display())))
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
    let mut backend = None;
    let mut model = None;
    for (name, value) in fields {
        match name.as_str() {
            "key" => key = Some(expect_string(value, "a stream `key`")?),
            "workdir" => workdir = Some(expect_string(value, "a stream `workdir`")?),
            "label" => label = Some(expect_string(value, "a stream `label`")?),
            "backend" => backend = Some(expect_string(value, "a stream `backend`")?),
            "model" => model = Some(parse_model(value)?),
            other => {
                return Err(ConfigError::new(format!(
                    "unknown field `{other}` in a stream entry (allowed: backend, key, label, model, workdir)"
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
    let backend_text = backend.ok_or_else(|| ConfigError::new(format!("stream `{key}` is missing `backend`")))?;
    if backend_text.is_empty() {
        return Err(ConfigError::new(format!("stream `{key}` has an empty `backend`")));
    }
    let model = model.ok_or_else(|| ConfigError::new(format!("stream `{key}` is missing `model`")))?;
    Ok(StreamSpec { key, workdir: PathBuf::from(workdir_text), label, backend: backend_text, model })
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

fn expect_string(json: Json, what: &str) -> Result<String, ConfigError> {
    match json {
        Json::String(text) => Ok(text),
        other => Err(ConfigError::new(format!("{what} must be a string, found {}", other.kind()))),
    }
}
