//! The stream's config row and the small workspace config that holds them.
//!
//! A stream is exactly what its config entry says — key, working directory, optional label, backend
//! and model profile (ADR 0005). Unknown fields are refused instead of being ignored, so a
//! project-specific field cannot slip in.

use std::fmt;
use std::path::{Path, PathBuf};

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
        let json = Parser::new(text).parse_document()?;
        let root = match json {
            Json::Object(fields) => fields,
            other => {
                return Err(ConfigError::new(format!("the config must be a JSON object, found {}", other.kind())));
            }
        };
        let mut streams_value = None;
        for (name, value) in root {
            match name.as_str() {
                "streams" => streams_value = Some(value),
                other => {
                    return Err(ConfigError::new(format!("unknown field `{other}` in the config (allowed: streams)")));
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
        Ok(Self { streams })
    }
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

/// A parsed JSON value; the config only reads strings, arrays and objects, but the parser understands
/// the whole grammar so a wrong value gives a type error instead of a syntax error.
#[derive(Debug)]
enum Json {
    Null,
    Bool,
    Number,
    String(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    fn kind(&self) -> &'static str {
        match self {
            Self::Null => "null",
            Self::Bool => "a boolean",
            Self::Number => "a number",
            Self::String(_) => "a string",
            Self::Array(_) => "an array",
            Self::Object(_) => "an object",
        }
    }
}

/// The deepest nesting the parser accepts, so malformed input cannot exhaust the stack.
const MAX_DEPTH: usize = 64;

struct Parser {
    chars: Vec<char>,
    pos: usize,
}

impl Parser {
    fn new(text: &str) -> Self {
        Self { chars: text.chars().collect(), pos: 0 }
    }

    fn parse_document(mut self) -> Result<Json, ConfigError> {
        self.skip_ws();
        let value = self.parse_value(0)?;
        self.skip_ws();
        if self.peek().is_some() {
            return Err(self.error("trailing characters after the JSON value"));
        }
        Ok(value)
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let next = self.peek()?;
        self.pos += 1;
        Some(next)
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(' ' | '\n' | '\r' | '\t')) {
            self.pos += 1;
        }
    }

    fn error(&self, message: &str) -> ConfigError {
        let mut line = 1usize;
        let mut column = 1usize;
        for ch in self.chars.iter().take(self.pos) {
            if *ch == '\n' {
                line += 1;
                column = 1;
            } else {
                column += 1;
            }
        }
        ConfigError::new(format!("{message} at line {line}, column {column}"))
    }

    fn parse_value(&mut self, depth: usize) -> Result<Json, ConfigError> {
        if depth > MAX_DEPTH {
            return Err(self.error("the JSON is nested too deeply"));
        }
        self.skip_ws();
        match self.peek() {
            Some('{') => self.parse_object(depth),
            Some('[') => self.parse_array(depth),
            Some('"') => self.parse_string().map(Json::String),
            Some('t') => self.expect_literal("true", Json::Bool),
            Some('f') => self.expect_literal("false", Json::Bool),
            Some('n') => self.expect_literal("null", Json::Null),
            Some('-' | '0'..='9') => self.parse_number(),
            Some(other) => Err(self.error(&format!("unexpected character `{other}`"))),
            None => Err(self.error("unexpected end of JSON input")),
        }
    }

    fn expect_literal(&mut self, literal: &str, value: Json) -> Result<Json, ConfigError> {
        for expected in literal.chars() {
            match self.bump() {
                Some(actual) if actual == expected => {}
                Some(actual) => {
                    return Err(self.error(&format!("expected `{literal}`, found `{actual}`")));
                }
                None => return Err(self.error(&format!("expected `{literal}`, found end of input"))),
            }
        }
        Ok(value)
    }

    fn parse_object(&mut self, depth: usize) -> Result<Json, ConfigError> {
        self.bump();
        let mut entries: Vec<(String, Json)> = Vec::new();
        self.skip_ws();
        if self.peek() == Some('}') {
            self.pos += 1;
            return Ok(Json::Object(entries));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some('"') {
                return Err(self.error("expected a string key in the object"));
            }
            let key_at = self.pos;
            let key = self.parse_string()?;
            if entries.iter().any(|(existing, _)| existing == &key) {
                self.pos = key_at;
                return Err(self.error(&format!("duplicate key `{key}` in the object")));
            }
            self.skip_ws();
            match self.bump() {
                Some(':') => {}
                Some(other) => return Err(self.error(&format!("expected `:` after `{key}`, found `{other}`"))),
                None => return Err(self.error("unexpected end of input after an object key")),
            }
            let value = self.parse_value(depth + 1)?;
            entries.push((key, value));
            self.skip_ws();
            match self.bump() {
                Some(',') => continue,
                Some('}') => return Ok(Json::Object(entries)),
                Some(other) => return Err(self.error(&format!("expected `,` or `}}`, found `{other}`"))),
                None => return Err(self.error("unexpected end of input inside an object")),
            }
        }
    }

    fn parse_array(&mut self, depth: usize) -> Result<Json, ConfigError> {
        self.bump();
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(']') {
            self.pos += 1;
            return Ok(Json::Array(items));
        }
        loop {
            let value = self.parse_value(depth + 1)?;
            items.push(value);
            self.skip_ws();
            match self.bump() {
                Some(',') => continue,
                Some(']') => return Ok(Json::Array(items)),
                Some(other) => return Err(self.error(&format!("expected `,` or `]`, found `{other}`"))),
                None => return Err(self.error("unexpected end of input inside an array")),
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, ConfigError> {
        if self.bump() != Some('"') {
            return Err(self.error("expected a string"));
        }
        let mut text = String::new();
        loop {
            let Some(ch) = self.bump() else {
                return Err(self.error("unterminated string"));
            };
            match ch {
                '"' => return Ok(text),
                '\\' => {
                    let Some(escaped) = self.bump() else {
                        return Err(self.error("unterminated escape in a string"));
                    };
                    match escaped {
                        '"' => text.push('"'),
                        '\\' => text.push('\\'),
                        '/' => text.push('/'),
                        'b' => text.push('\u{0008}'),
                        'f' => text.push('\u{000c}'),
                        'n' => text.push('\n'),
                        'r' => text.push('\r'),
                        't' => text.push('\t'),
                        'u' => {
                            let unit = self.parse_hex4()?;
                            text.push(self.decode_unicode(unit)?);
                        }
                        other => {
                            return Err(self.error(&format!("unknown escape `\\{other}` in a string")));
                        }
                    }
                }
                ch if (ch as u32) < 0x20 => {
                    return Err(self.error(&format!("unescaped control character U+{:04X} in a string", ch as u32)));
                }
                ch => text.push(ch),
            }
        }
    }

    fn parse_hex4(&mut self) -> Result<u32, ConfigError> {
        let mut value = 0u32;
        for _ in 0..4 {
            let Some(ch) = self.bump() else {
                return Err(self.error("unterminated `\\u` escape in a string"));
            };
            let Some(digit) = ch.to_digit(16) else {
                return Err(self.error(&format!("`{ch}` is not a hex digit in a `\\u` escape")));
            };
            value = value * 16 + digit;
        }
        Ok(value)
    }

    fn decode_unicode(&mut self, unit: u32) -> Result<char, ConfigError> {
        if (0xD800..=0xDBFF).contains(&unit) {
            if self.bump() != Some('\\') || self.bump() != Some('u') {
                return Err(self.error("an escaped surrogate must be followed by its low surrogate"));
            }
            let low = self.parse_hex4()?;
            if !(0xDC00..=0xDFFF).contains(&low) {
                return Err(self.error(&format!("`\\u{low:04X}` is not a low surrogate")));
            }
            let scalar = 0x10000 + ((unit - 0xD800) << 10) + (low - 0xDC00);
            char::from_u32(scalar).ok_or_else(|| self.error("the escaped code point is not a Unicode scalar"))
        } else if (0xDC00..=0xDFFF).contains(&unit) {
            Err(self.error(&format!("`\\u{unit:04X}` is a lone low surrogate")))
        } else {
            char::from_u32(unit).ok_or_else(|| self.error("the escaped code point is not a Unicode scalar"))
        }
    }

    fn parse_number(&mut self) -> Result<Json, ConfigError> {
        if self.peek() == Some('-') {
            self.pos += 1;
        }
        match self.bump() {
            Some('0') => {}
            Some('1'..='9') => {
                while matches!(self.peek(), Some('0'..='9')) {
                    self.pos += 1;
                }
            }
            Some(other) => return Err(self.error(&format!("unexpected `{other}` in a number"))),
            None => return Err(self.error("unexpected end of input in a number")),
        }
        if self.peek() == Some('.') {
            self.pos += 1;
            let mut digits = 0usize;
            while matches!(self.peek(), Some('0'..='9')) {
                self.pos += 1;
                digits += 1;
            }
            if digits == 0 {
                return Err(self.error("a number needs digits after the decimal point"));
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            self.pos += 1;
            if matches!(self.peek(), Some('+' | '-')) {
                self.pos += 1;
            }
            let mut digits = 0usize;
            while matches!(self.peek(), Some('0'..='9')) {
                self.pos += 1;
                digits += 1;
            }
            if digits == 0 {
                return Err(self.error("a number needs digits in its exponent"));
            }
        }
        Ok(Json::Number)
    }
}
