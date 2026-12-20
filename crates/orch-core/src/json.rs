//! A small JSON value, parser and serializer with no dependencies.
//!
//! The orchestrator's config files, socket records and backend wires are JSON. This module owns the
//! syntax only: it parses strictly (no trailing text, no duplicate object keys, nesting bounded) and
//! serializes one value into compact single-line JSON. I/O and schema validation stay outside
//! `orch-core`.

use std::fmt;

/// JSON text did not match the grammar, in a sentence a reader can act on with line and column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsonError(pub String);

impl JsonError {
    /// Wraps a sentence describing the syntax error.
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for JsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for JsonError {}

/// The deepest nesting the parser accepts, so malformed input cannot exhaust the stack.
const MAX_DEPTH: usize = 64;

/// One JSON value; object fields stay in source order and duplicate keys are refused by the parser.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Json {
    /// `null`.
    Null,
    /// `true` or `false`.
    Bool(bool),
    /// A number kept in its exact JSON spelling; helpers parse it to `i64` when asked.
    Number(String),
    /// A JSON string with escapes decoded.
    String(String),
    /// A JSON array in source order.
    Array(Vec<Json>),
    /// A JSON object's fields in source order.
    Object(Vec<(String, Json)>),
}

impl Json {
    /// Parses one complete JSON document, refusing trailing text and duplicate object keys.
    pub fn parse(text: &str) -> Result<Self, JsonError> {
        let mut parser = Parser::new(text)?;
        parser.skip_ws();
        let value = parser.parse_value(0)?;
        parser.skip_ws();
        if parser.pos().is_some() {
            return Err(parser.error("trailing characters after the JSON value"));
        }
        Ok(value)
    }

    /// One compact JSON line value without the trailing newline.
    pub fn to_json_string(&self) -> String {
        let mut out = String::new();
        self.write_to(&mut out);
        out
    }

    /// The word for what kind of value this is, for error messages.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Null => "null",
            Self::Bool(_) => "a boolean",
            Self::Number(_) => "a number",
            Self::String(_) => "a string",
            Self::Array(_) => "an array",
            Self::Object(_) => "an object",
        }
    }

    /// The first value of an object field with this name.
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Self::Object(fields) => fields.iter().find(|(name, _)| name == key).map(|(_, value)| value),
            _ => None,
        }
    }

    /// The string inside a `Json::String`.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(text) => Some(text),
            _ => None,
        }
    }

    /// The boolean inside a `Json::Bool`.
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(*value),
            _ => None,
        }
    }

    /// The integer inside a number written without fraction or exponent.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Number(text) if !text.contains(['.', 'e', 'E']) => text.parse().ok(),
            _ => None,
        }
    }

    /// The items inside a `Json::Array`.
    pub fn as_array(&self) -> Option<&[Json]> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }

    /// The fields inside a `Json::Object`.
    pub fn as_object(&self) -> Option<&[(String, Json)]> {
        match self {
            Self::Object(fields) => Some(fields),
            _ => None,
        }
    }

    /// Builds a JSON string value.
    pub fn string(text: impl Into<String>) -> Self {
        Self::String(text.into())
    }

    /// Builds a JSON integer value.
    pub fn integer(value: i64) -> Self {
        Self::Number(value.to_string())
    }

    /// Builds a JSON array from its items.
    pub fn array(items: Vec<Json>) -> Self {
        Self::Array(items)
    }

    /// Builds a JSON object from ordered field pairs.
    pub fn object(fields: Vec<(&str, Json)>) -> Self {
        Self::Object(fields.into_iter().map(|(name, value)| (name.to_owned(), value)).collect())
    }

    fn write_to(&self, out: &mut String) {
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(true) => out.push_str("true"),
            Self::Bool(false) => out.push_str("false"),
            Self::Number(text) => out.push_str(text),
            Self::String(text) => write_json_string(text, out),
            Self::Array(items) => {
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    item.write_to(out);
                }
                out.push(']');
            }
            Self::Object(fields) => {
                out.push('{');
                for (index, (name, value)) in fields.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    write_json_string(name, out);
                    out.push(':');
                    value.write_to(out);
                }
                out.push('}');
            }
        }
    }
}

fn write_json_string(text: &str, out: &mut String) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if (ch as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", ch as u32));
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
}

impl Parser {
    fn new(text: &str) -> Result<Self, JsonError> {
        // Reject a UTF-8 BOM instead of treating it as whitespace; JSON documents start with their value.
        Ok(Self { chars: text.chars().collect(), pos: 0 })
    }

    fn pos(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn peek(&self) -> Option<char> {
        self.pos()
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

    fn error(&self, message: &str) -> JsonError {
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
        JsonError::new(format!("{message} at line {line}, column {column}"))
    }

    fn parse_value(&mut self, depth: usize) -> Result<Json, JsonError> {
        if depth > MAX_DEPTH {
            return Err(self.error("the JSON is nested too deeply"));
        }
        self.skip_ws();
        match self.peek() {
            Some('{') => self.parse_object(depth),
            Some('[') => self.parse_array(depth),
            Some('"') => self.parse_string().map(Json::String),
            Some('t') => self.expect_literal("true", Json::Bool(true)),
            Some('f') => self.expect_literal("false", Json::Bool(false)),
            Some('n') => self.expect_literal("null", Json::Null),
            Some('-' | '0'..='9') => self.parse_number(),
            Some(other) => Err(self.error(&format!("unexpected character `{other}`"))),
            None => Err(self.error("unexpected end of JSON input")),
        }
    }

    fn expect_literal(&mut self, literal: &str, value: Json) -> Result<Json, JsonError> {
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

    fn parse_object(&mut self, depth: usize) -> Result<Json, JsonError> {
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

    fn parse_array(&mut self, depth: usize) -> Result<Json, JsonError> {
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

    fn parse_string(&mut self) -> Result<String, JsonError> {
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

    fn parse_hex4(&mut self) -> Result<u32, JsonError> {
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

    fn decode_unicode(&mut self, unit: u32) -> Result<char, JsonError> {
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

    fn parse_number(&mut self) -> Result<Json, JsonError> {
        let mut raw = String::new();
        if self.peek() == Some('-')
            && let Some(ch) = self.bump()
        {
            raw.push(ch);
        }
        match self.bump() {
            Some('0') => raw.push('0'),
            Some(first @ '1'..='9') => {
                raw.push(first);
                while let Some(ch @ '0'..='9') = self.peek() {
                    self.pos += 1;
                    raw.push(ch);
                }
            }
            Some(other) => return Err(self.error(&format!("unexpected `{other}` in a number"))),
            None => return Err(self.error("unexpected end of input in a number")),
        }
        if self.peek() == Some('.') {
            self.pos += 1;
            raw.push('.');
            let mut digits = 0usize;
            while let Some(ch @ '0'..='9') = self.peek() {
                self.pos += 1;
                raw.push(ch);
                digits += 1;
            }
            if digits == 0 {
                return Err(self.error("a number needs digits after the decimal point"));
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            if let Some(ch) = self.bump() {
                raw.push(ch);
            }
            if matches!(self.peek(), Some('+' | '-'))
                && let Some(ch) = self.bump()
            {
                raw.push(ch);
            }
            let mut digits = 0usize;
            while let Some(ch @ '0'..='9') = self.peek() {
                self.pos += 1;
                raw.push(ch);
                digits += 1;
            }
            if digits == 0 {
                return Err(self.error("a number needs digits in its exponent"));
            }
        }
        Ok(Json::Number(raw))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_serializes_nested_values() -> Result<(), JsonError> {
        let json = Json::parse(r#"{ "b": [1, -2.5e3, true, null], "a": "x\ny" }"#)?;
        assert_eq!(json.get("a").and_then(Json::as_str), Some("x\ny"));
        assert_eq!(json.get("b").and_then(Json::as_array).map(<[Json]>::len), Some(4));
        assert_eq!(
            json.get("b").and_then(|value| value.as_array()).and_then(|items| items.first()).and_then(Json::as_i64),
            Some(1)
        );
        let text = json.to_json_string();
        assert_eq!(Json::parse(&text)?, json);
        Ok(())
    }

    #[test]
    fn refuses_duplicate_keys_and_trailing_text() {
        let duplicate = Json::parse(r#"{ "a": 1, "a": 2 }"#).err().map(|error| error.0).unwrap_or_default();
        assert!(duplicate.contains("duplicate key"), "got `{duplicate}`");
        let trailing = Json::parse("{ } x").err().map(|error| error.0).unwrap_or_default();
        assert!(trailing.contains("trailing characters"), "got `{trailing}`");
    }

    #[test]
    fn refuses_deep_nesting_and_lone_surrogates() {
        let deep = format!("{}1{}", "[".repeat(80), "]".repeat(80));
        let error = Json::parse(&deep).err().map(|error| error.0).unwrap_or_default();
        assert!(error.contains("nested too deeply"), "got `{error}`");
        let lone = Json::parse(r#""\ud800x""#).err().map(|error| error.0).unwrap_or_default();
        assert!(lone.contains("low surrogate"), "got `{lone}`");
    }

    #[test]
    fn writes_control_characters_as_escapes() -> Result<(), JsonError> {
        let json = Json::string("a\"b\\c\n\u{0001}");
        assert_eq!(json.to_json_string(), r#""a\"b\\c\n\u0001""#);
        assert_eq!(Json::parse(&json.to_json_string())?, json);
        Ok(())
    }
}
