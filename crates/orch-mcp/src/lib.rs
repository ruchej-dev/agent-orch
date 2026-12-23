//! The chief agent's MCP surface over the supervisor socket client.
//!
//! Every tool maps one-to-one to a supervisor socket command; the chief agent has no path into a
//! stream except this JSON-RPC stdio server and that socket. The read-only tools (`list_streams`,
//! `list_permissions`, `get_stream_status`, `get_stream_log`) run freely, while `send_prompt`,
//! `new_session`, `answer_permission`, `start_stream`, `stop_stream` and `shutdown_host` are
//! refused until the caller passes `confirmed: true`. Actions sent are journaled under the chief
//! agent's name.

#![forbid(unsafe_code)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable
)]

use std::io::{BufRead, Write};
use std::path::PathBuf;

use orch_core::json::Json;
use orch_supervisor::SocketClient;

/// The MCP server defaults to this actor name in the supervisor's journal.
pub const DEFAULT_ACTOR: &str = "chief-agent";

/// The MCP stdio server: one connection to the supervisor socket, plus the actor it acts as.
pub struct McpServer {
    socket: PathBuf,
    actor: String,
    allow_answers: bool,
    client: Option<SocketClient>,
}

impl McpServer {
    /// Creates a server for the supervisor socket at `socket`, acting as `actor`.
    pub fn new(socket: impl Into<PathBuf>, actor: impl Into<String>) -> Self {
        Self { socket: socket.into(), actor: actor.into(), allow_answers: true, client: None }
    }

    /// Sets whether the chief may answer permission requests itself (false when the project asks the owner).
    pub fn with_allow_answers(mut self, allow_answers: bool) -> Self {
        self.allow_answers = allow_answers;
        self
    }

    /// Handles one JSON-RPC line and returns the response line, or `None` for a notification.
    pub fn handle_line(&mut self, line: &str) -> Option<String> {
        let request = match Json::parse(line) {
            Ok(request) => request,
            Err(error) => {
                return Some(error_response(Json::Null, -32700, &format!("malformed JSON: {error}")).to_json_string());
            }
        };
        self.handle_request(&request).map(|response| response.to_json_string())
    }

    fn handle_request(&mut self, request: &Json) -> Option<Json> {
        if request.as_object().is_none() {
            return Some(error_response(Json::Null, -32600, "a JSON-RPC request must be an object"));
        }
        let id = request.get("id").cloned();
        let Some(method) = request.get("method").and_then(Json::as_str) else {
            return id.map(|id| error_response(id, -32600, "the request is missing a string `method`"));
        };
        if method.starts_with("notifications/") {
            return None;
        }
        let params = request.get("params").cloned().unwrap_or(Json::Null);
        let response = match method {
            "initialize" => {
                let protocol = params.get("protocolVersion").and_then(Json::as_str).unwrap_or("2024-11-05").to_owned();
                let result = Json::object(vec![
                    ("protocolVersion", Json::string(protocol)),
                    ("capabilities", Json::object(vec![("tools", Json::object(Vec::new()))])),
                    (
                        "serverInfo",
                        Json::object(vec![
                            ("name", Json::string("orch")),
                            ("version", Json::string(env!("CARGO_PKG_VERSION"))),
                        ]),
                    ),
                ]);
                Ok(result)
            }
            "ping" => Ok(Json::object(Vec::new())),
            "tools/list" => Ok(tool_list()),
            "tools/call" => self.call_tool(&params),
            other => Err((-32601, format!("unknown method `{other}`"))),
        };
        let id = id.unwrap_or(Json::Null);
        Some(match response {
            Ok(result) => success_response(id, result),
            Err((code, message)) => error_response(id, code, &message),
        })
    }

    fn call_tool(&mut self, params: &Json) -> Result<Json, (i64, String)> {
        let Some(name) = params.get("name").and_then(Json::as_str) else {
            return Err((-32602, "tools/call is missing a string `name`".to_owned()));
        };
        let arguments = params.get("arguments").cloned().unwrap_or(Json::object(Vec::new()));
        if arguments.as_object().is_none() {
            return Ok(tool_error("tool arguments must be a JSON object".to_owned()));
        }
        let outcome = match name {
            "list_streams" => self
                .call_socket(Json::object(vec![("command", Json::string("list_streams"))]))
                .map(|result| result.to_json_string()),
            "list_permissions" => self
                .call_socket(Json::object(vec![("command", Json::string("list_permissions"))]))
                .map(|result| result.to_json_string()),
            "get_stream_status" => self.tool_stream_command("get_stream_status", &arguments, Vec::new()),
            "get_stream_log" => self.tool_stream_command("get_stream_log", &arguments, vec!["limit"]),
            "get_last_message" => self.tool_last_message(&arguments),
            "list_tasks" => self
                .call_socket(Json::object(vec![("command", Json::string("list_tasks"))]))
                .map(|result| result.to_json_string()),
            "add_task" => self.tool_add_task(&arguments),
            "update_task" => self.tool_update_task(&arguments),
            "remove_task" => self.tool_remove_task(&arguments),
            "send_prompt" => self.tool_send_prompt(&arguments),
            "new_session" => self.tool_new_session(&arguments),
            "start_stream" => self.tool_stream_control("start_stream", &arguments),
            "stop_stream" => self.tool_stream_control("stop_stream", &arguments),
            "answer_permission" => self.tool_answer_permission(&arguments),
            "notify_owner" => self.tool_notify_owner(&arguments),
            "shutdown_host" => self.tool_shutdown_host(&arguments),
            other => Err(format!("unknown tool `{other}`")),
        };
        Ok(match outcome {
            Ok(text) => tool_result(text, false),
            Err(message) => tool_error(message),
        })
    }

    fn tool_stream_command(&mut self, command: &str, arguments: &Json, optional: Vec<&str>) -> Result<String, String> {
        let stream = required_string(arguments, "stream")?;
        let mut fields =
            vec![("command".to_owned(), Json::string(command)), ("stream".to_owned(), Json::string(stream))];
        for name in optional {
            if let Some(value) = arguments.get(name) {
                if name == "limit" {
                    let raw = value.as_i64().ok_or_else(|| "`limit` must be a non-negative integer".to_owned())?;
                    if raw < 0 {
                        return Err("`limit` must be a non-negative integer".to_owned());
                    }
                    fields.push((name.to_owned(), Json::integer(raw)));
                } else {
                    fields.push((name.to_owned(), value.clone()));
                }
            }
        }
        let result = self.call_socket(Json::Object(fields))?;
        Ok(result.to_json_string())
    }

    fn tool_new_session(&mut self, arguments: &Json) -> Result<String, String> {
        let stream = required_string(arguments, "stream")?;
        let confirmed = arguments.get("confirmed").and_then(Json::as_bool).unwrap_or(false);
        if !confirmed {
            return Err(format!(
                "new_session for stream `{stream}` is refused without confirmation; pass `confirmed: true` to reset its session"
            ));
        }
        let result = self.call_socket(Json::object(vec![
            ("command", Json::string("new_session")),
            ("stream", Json::string(stream)),
            ("sent_by", Json::string(self.actor.clone())),
        ]))?;
        Ok(result.to_json_string())
    }

    fn tool_stream_control(&mut self, command: &str, arguments: &Json) -> Result<String, String> {
        let stream = required_string(arguments, "stream")?;
        let confirmed = arguments.get("confirmed").and_then(Json::as_bool).unwrap_or(false);
        if !confirmed {
            return Err(format!(
                "{command} for stream `{stream}` is refused without confirmation; pass `confirmed: true`"
            ));
        }
        let result = self.call_socket(Json::object(vec![
            ("command", Json::string(command)),
            ("stream", Json::string(stream)),
            ("sent_by", Json::string(self.actor.clone())),
        ]))?;
        Ok(result.to_json_string())
    }

    fn tool_add_task(&mut self, arguments: &Json) -> Result<String, String> {
        let id = required_string(arguments, "id")?;
        let title = required_string(arguments, "title")?;
        let confirmed = arguments.get("confirmed").and_then(Json::as_bool).unwrap_or(false);
        if !confirmed {
            return Err(format!(
                "add_task for `{id}` is refused without confirmation; pass `confirmed: true` to add it to the task list"
            ));
        }
        let mut fields = vec![
            ("command".to_owned(), Json::string("add_task")),
            ("actor".to_owned(), Json::string(self.actor.clone())),
            ("task_id".to_owned(), Json::string(id)),
            ("title".to_owned(), Json::string(title)),
        ];
        if let Some(value) = arguments.get("stream") {
            fields.push(("stream".to_owned(), task_stream_json(value)?));
        }
        if let Some(value) = arguments.get("status") {
            fields.push(("status".to_owned(), task_status_json(value)?));
        }
        if let Some(value) = arguments.get("position") {
            fields.push(("position".to_owned(), task_position_json(value)?));
        }
        let result = self.call_socket(Json::Object(fields))?;
        Ok(result.to_json_string())
    }

    fn tool_update_task(&mut self, arguments: &Json) -> Result<String, String> {
        let id = required_string(arguments, "id")?;
        let confirmed = arguments.get("confirmed").and_then(Json::as_bool).unwrap_or(false);
        if !confirmed {
            return Err(format!(
                "update_task for `{id}` is refused without confirmation; pass `confirmed: true` to change the task list"
            ));
        }
        let mut fields = vec![
            ("command".to_owned(), Json::string("update_task")),
            ("actor".to_owned(), Json::string(self.actor.clone())),
            ("task_id".to_owned(), Json::string(id)),
        ];
        let mut changed = false;
        if let Some(value) = arguments.get("title") {
            let Some(text) = value.as_str() else {
                return Err(format!("`title` must be a string, found {}", value.kind()));
            };
            fields.push(("title".to_owned(), Json::string(text)));
            changed = true;
        }
        if let Some(value) = arguments.get("stream") {
            fields.push(("stream".to_owned(), task_stream_json(value)?));
            changed = true;
        }
        if let Some(value) = arguments.get("status") {
            fields.push(("status".to_owned(), task_status_json(value)?));
            changed = true;
        }
        if let Some(value) = arguments.get("position") {
            fields.push(("position".to_owned(), task_position_json(value)?));
            changed = true;
        }
        if !changed {
            return Err("update_task needs at least one of `title`, `stream`, `status` or `position`".to_owned());
        }
        let result = self.call_socket(Json::Object(fields))?;
        Ok(result.to_json_string())
    }

    fn tool_remove_task(&mut self, arguments: &Json) -> Result<String, String> {
        let id = required_string(arguments, "id")?;
        let confirmed = arguments.get("confirmed").and_then(Json::as_bool).unwrap_or(false);
        if !confirmed {
            return Err(format!(
                "remove_task for `{id}` is refused without confirmation; pass `confirmed: true` to remove it from the task list"
            ));
        }
        let result = self.call_socket(Json::object(vec![
            ("command", Json::string("remove_task")),
            ("actor", Json::string(self.actor.clone())),
            ("task_id", Json::string(id)),
        ]))?;
        Ok(result.to_json_string())
    }

    fn tool_send_prompt(&mut self, arguments: &Json) -> Result<String, String> {
        let stream = required_string(arguments, "stream")?;
        let text = required_string(arguments, "text")?;
        let confirmed = arguments.get("confirmed").and_then(Json::as_bool).unwrap_or(false);
        if !confirmed {
            return Err(format!(
                "send_prompt to stream `{stream}` is refused without confirmation; pass `confirmed: true` to send it"
            ));
        }
        let result = self.call_socket(Json::object(vec![
            ("command", Json::string("send_prompt")),
            ("stream", Json::string(stream)),
            ("text", Json::string(text)),
            ("sent_by", Json::string(self.actor.clone())),
        ]))?;
        Ok(result.to_json_string())
    }

    fn tool_last_message(&mut self, arguments: &Json) -> Result<String, String> {
        let stream = required_string(arguments, "stream")?;
        let result = self.call_socket(Json::object(vec![
            ("command", Json::string("get_stream_log")),
            ("stream", Json::string(stream)),
        ]))?;
        let events = result.get("events").and_then(Json::as_array).map(<[Json]>::to_vec).unwrap_or_default();
        for logged in events.iter().rev() {
            let event = logged.get("event").cloned().unwrap_or(Json::Null);
            if event.get("type").and_then(Json::as_str) == Some("message")
                && let Some(text) = event.get("text").and_then(Json::as_str)
            {
                return Ok(text.to_owned());
            }
        }
        Ok("(no assistant message yet)".to_owned())
    }

    fn tool_answer_permission(&mut self, arguments: &Json) -> Result<String, String> {
        if !self.allow_answers {
            return Err(
                "answer_permission is refused because this project's permission_policy is `ask`; call notify_owner with the question and wait for the owner".to_owned(),
            );
        }
        let stream = required_string(arguments, "stream")?;
        let request_id = required_string(arguments, "request_id")?;
        let choice = required_string(arguments, "choice")?;
        let confirmed = arguments.get("confirmed").and_then(Json::as_bool).unwrap_or(false);
        if !confirmed {
            return Err(format!(
                "answer_permission for stream `{stream}` request `{request_id}` is refused without confirmation; pass `confirmed: true` to answer it"
            ));
        }
        let result = self.call_socket(Json::object(vec![
            ("command", Json::string("answer_permission")),
            ("stream", Json::string(stream)),
            ("request_id", Json::string(request_id)),
            ("choice", Json::string(choice)),
            ("answered_by", Json::string(self.actor.clone())),
        ]))?;
        Ok(result.to_json_string())
    }

    fn tool_shutdown_host(&mut self, arguments: &Json) -> Result<String, String> {
        let confirmed = arguments.get("confirmed").and_then(Json::as_bool).unwrap_or(false);
        if !confirmed {
            return Err("shutdown_host is refused without confirmation; pass `confirmed: true` to power off the host"
                .to_owned());
        }
        let result = self.call_socket(Json::object(vec![
            ("command", Json::string("shutdown_host")),
            ("actor", Json::string(self.actor.clone())),
            ("confirmed", Json::Bool(true)),
        ]))?;
        Ok(result.to_json_string())
    }

    fn tool_notify_owner(&mut self, arguments: &Json) -> Result<String, String> {
        let message = required_string(arguments, "message")?;
        let result = self.call_socket(Json::object(vec![
            ("command", Json::string("notify")),
            ("from", Json::string(self.actor.clone())),
            ("text", Json::string(message)),
        ]))?;
        Ok(result.to_json_string())
    }

    fn call_socket(&mut self, command: Json) -> Result<Json, String> {
        if self.client.is_none() {
            self.client = Some(SocketClient::connect(&self.socket).map_err(|error| error.0)?);
        }
        let first = match self.client.as_mut() {
            Some(client) => client.request(command.clone()),
            None => return Err(format!("no connection to `{}`", self.socket.display())),
        };
        match first {
            Ok(result) => Ok(result),
            Err(_) => {
                self.client = None;
                let mut client = SocketClient::connect(&self.socket).map_err(|error| error.0)?;
                let result = client.request(command).map_err(|error| error.0)?;
                self.client = Some(client);
                Ok(result)
            }
        }
    }
}

/// The assistant agent's restricted MCP surface: one confirmed tool that hands an idea to the chief.
///
/// The assistant has no tools to inspect or act on other streams; `send_to_chief` resolves the chief
/// stream server-side and journals the prompt under the assistant's actor.
pub struct AssistantServer {
    socket: PathBuf,
    chief: String,
    actor: String,
    client: Option<SocketClient>,
}

impl AssistantServer {
    /// Creates a restricted server for the supervisor socket, sending to `chief` as `actor`.
    pub fn new(socket: impl Into<PathBuf>, chief: impl Into<String>, actor: impl Into<String>) -> Self {
        Self { socket: socket.into(), chief: chief.into(), actor: actor.into(), client: None }
    }

    /// Handles one JSON-RPC line and returns the response line, or `None` for a notification.
    pub fn handle_line(&mut self, line: &str) -> Option<String> {
        let request = match Json::parse(line) {
            Ok(request) => request,
            Err(error) => {
                return Some(error_response(Json::Null, -32700, &format!("malformed JSON: {error}")).to_json_string());
            }
        };
        if request.as_object().is_none() {
            return Some(error_response(Json::Null, -32600, "a JSON-RPC request must be an object").to_json_string());
        }
        let id = request.get("id").cloned();
        let Some(method) = request.get("method").and_then(Json::as_str) else {
            return id
                .map(|id| error_response(id, -32600, "the request is missing a string `method`").to_json_string());
        };
        if method.starts_with("notifications/") {
            return None;
        }
        let params = request.get("params").cloned().unwrap_or(Json::Null);
        let response = match method {
            "initialize" => {
                let protocol = params.get("protocolVersion").and_then(Json::as_str).unwrap_or("2024-11-05").to_owned();
                Ok(Json::object(vec![
                    ("protocolVersion", Json::string(protocol)),
                    ("capabilities", Json::object(vec![("tools", Json::object(Vec::new()))])),
                    (
                        "serverInfo",
                        Json::object(vec![
                            ("name", Json::string("orch-assistant")),
                            ("version", Json::string(env!("CARGO_PKG_VERSION"))),
                        ]),
                    ),
                ]))
            }
            "ping" => Ok(Json::object(Vec::new())),
            "tools/list" => Ok(assistant_tool_list()),
            "tools/call" => self.call_tool(&params),
            other => Err((-32601, format!("unknown method `{other}`"))),
        };
        let id = id.unwrap_or(Json::Null);
        Some(
            match response {
                Ok(result) => success_response(id, result),
                Err((code, message)) => error_response(id, code, &message),
            }
            .to_json_string(),
        )
    }

    fn call_tool(&mut self, params: &Json) -> Result<Json, (i64, String)> {
        let Some(name) = params.get("name").and_then(Json::as_str) else {
            return Err((-32602, "tools/call is missing a string `name`".to_owned()));
        };
        let arguments = params.get("arguments").cloned().unwrap_or(Json::object(Vec::new()));
        if arguments.as_object().is_none() {
            return Ok(tool_error("tool arguments must be a JSON object".to_owned()));
        }
        let outcome = match name {
            "send_to_chief" => self.tool_send_to_chief(&arguments),
            other => Err(format!("unknown tool `{other}`")),
        };
        Ok(match outcome {
            Ok(text) => tool_result(text, false),
            Err(message) => tool_error(message),
        })
    }

    fn tool_send_to_chief(&mut self, arguments: &Json) -> Result<String, String> {
        let text = required_string(arguments, "text")?;
        let confirmed = arguments.get("confirmed").and_then(Json::as_bool).unwrap_or(false);
        if !confirmed {
            return Err(
                "send_to_chief is refused without confirmation; pass `confirmed: true` to send the brief to the chief"
                    .to_owned(),
            );
        }
        let result = self.call_socket(Json::object(vec![
            ("command", Json::string("send_prompt")),
            ("stream", Json::string(self.chief.clone())),
            ("text", Json::string(text)),
            ("sent_by", Json::string(self.actor.clone())),
        ]))?;
        Ok(result.to_json_string())
    }

    fn call_socket(&mut self, command: Json) -> Result<Json, String> {
        if self.client.is_none() {
            self.client = Some(SocketClient::connect(&self.socket).map_err(|error| error.0)?);
        }
        let first = match self.client.as_mut() {
            Some(client) => client.request(command.clone()),
            None => return Err(format!("no connection to `{}`", self.socket.display())),
        };
        match first {
            Ok(result) => Ok(result),
            Err(_) => {
                self.client = None;
                let mut client = SocketClient::connect(&self.socket).map_err(|error| error.0)?;
                let result = client.request(command).map_err(|error| error.0)?;
                self.client = Some(client);
                Ok(result)
            }
        }
    }
}

fn assistant_tool_list() -> Json {
    let tools = vec![Json::object(vec![
        ("name", Json::string("send_to_chief")),
        (
            "description",
            Json::string(
                "Send a concise, self-contained idea or brief to the chief agent so it can turn it into a task. Requires confirmed: true; the prompt is journaled under your actor.",
            ),
        ),
        (
            "inputSchema",
            schema(
                vec![("text", string_property()), ("confirmed", Json::object(vec![("type", Json::string("boolean"))]))],
                &["text", "confirmed"],
                false,
            ),
        ),
    ])];
    Json::object(vec![("tools", Json::array(tools))])
}

/// Runs the restricted assistant MCP server on stdin/stdout until stdin closes.
pub fn run_assistant_stdio(socket: PathBuf, chief: String, actor: String) -> Result<(), String> {
    let mut server = AssistantServer::new(socket, chief, actor);
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let line = line.map_err(|error| format!("cannot read an MCP request from stdin: {error}"))?;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(response) = server.handle_line(&line) {
            out.write_all(response.as_bytes())
                .and_then(|()| out.write_all(b"\n"))
                .and_then(|()| out.flush())
                .map_err(|error| format!("cannot write an MCP response: {error}"))?;
        }
    }
    Ok(())
}

/// Runs the MCP server on stdin/stdout until stdin closes.
pub fn run_stdio(socket: PathBuf, actor: String, allow_answers: bool) -> Result<(), String> {
    let mut server = McpServer::new(socket, actor).with_allow_answers(allow_answers);
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let line = line.map_err(|error| format!("cannot read an MCP request from stdin: {error}"))?;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(response) = server.handle_line(&line) {
            out.write_all(response.as_bytes())
                .and_then(|()| out.write_all(b"\n"))
                .and_then(|()| out.flush())
                .map_err(|error| format!("cannot write an MCP response: {error}"))?;
        }
    }
    Ok(())
}

fn required_string(arguments: &Json, field: &str) -> Result<String, String> {
    arguments
        .get(field)
        .and_then(Json::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("missing string argument `{field}`"))
}

fn task_stream_json(value: &Json) -> Result<Json, String> {
    match value {
        Json::Null => Ok(Json::Null),
        Json::String(text) => Ok(Json::string(text.clone())),
        other => Err(format!("`stream` must be a string or null, found {}", other.kind())),
    }
}

fn task_status_json(value: &Json) -> Result<Json, String> {
    match value.as_str() {
        Some(word @ ("queued" | "active" | "done" | "cancelled")) => Ok(Json::string(word)),
        Some(other) => Err(format!("unknown task status `{other}` (expected queued, active, done or cancelled)")),
        None => Err(format!("`status` must be a string, found {}", value.kind())),
    }
}

fn task_position_json(value: &Json) -> Result<Json, String> {
    let Some(raw) = value.as_i64() else {
        return Err(format!("`position` must be a non-negative integer, found {}", value.kind()));
    };
    if raw < 0 {
        return Err("`position` must be a non-negative integer".to_owned());
    }
    Ok(Json::integer(raw))
}

fn success_response(id: Json, result: Json) -> Json {
    Json::object(vec![("jsonrpc", Json::string("2.0")), ("id", id), ("result", result)])
}

fn error_response(id: Json, code: i64, message: &str) -> Json {
    Json::object(vec![
        ("jsonrpc", Json::string("2.0")),
        ("id", id),
        ("error", Json::object(vec![("code", Json::integer(code)), ("message", Json::string(message))])),
    ])
}

fn tool_result(text: String, is_error: bool) -> Json {
    Json::object(vec![
        (
            "content",
            Json::array(vec![Json::object(vec![("type", Json::string("text")), ("text", Json::string(text))])]),
        ),
        ("isError", Json::Bool(is_error)),
    ])
}

fn tool_error(message: String) -> Json {
    tool_result(message, true)
}

fn schema(properties: Vec<(&str, Json)>, required: &[&str], additional: bool) -> Json {
    let mut fields = vec![("type", Json::string("object"))];
    fields.push(("properties", Json::object(properties)));
    if !required.is_empty() {
        fields.push(("required", Json::array(required.iter().map(|name| Json::string(*name)).collect())));
    }
    fields.push(("additionalProperties", Json::Bool(additional)));
    Json::object(fields)
}

fn string_property() -> Json {
    Json::object(vec![("type", Json::string("string"))])
}

fn tool_list() -> Json {
    let tools = vec![
        Json::object(vec![
            ("name", Json::string("list_tasks")),
            (
                "description",
                Json::string(
                    "List the chief's ordered task list top to bottom; each task has id, title, stream group and status (queued, active, done or cancelled). Read-only.",
                ),
            ),
            ("inputSchema", schema(Vec::new(), &[], false)),
        ]),
        Json::object(vec![
            ("name", Json::string("add_task")),
            (
                "description",
                Json::string(
                    "Add a task to the chief's ordered task list at the end or at a zero-based position. The id is any short label (for example U234 or ADR), title is a short description written in the owner's language, stream optionally groups it under a stream key, status defaults to queued. Requires confirmed: true and is journaled under the caller's name.",
                ),
            ),
            (
                "inputSchema",
                schema(
                    vec![
                        ("id", string_property()),
                        ("title", string_property()),
                        (
                            "stream",
                            Json::object(vec![(
                                "type",
                                Json::array(vec![Json::string("string"), Json::string("null")]),
                            )]),
                        ),
                        (
                            "status",
                            Json::object(vec![
                                ("type", Json::string("string")),
                                (
                                    "enum",
                                    Json::array(vec![
                                        Json::string("queued"),
                                        Json::string("active"),
                                        Json::string("done"),
                                        Json::string("cancelled"),
                                    ]),
                                ),
                            ]),
                        ),
                        (
                            "position",
                            Json::object(vec![("type", Json::string("integer")), ("minimum", Json::integer(0))]),
                        ),
                        ("confirmed", Json::object(vec![("type", Json::string("boolean"))])),
                    ],
                    &["id", "title", "confirmed"],
                    false,
                ),
            ),
        ]),
        Json::object(vec![
            ("name", Json::string("update_task")),
            (
                "description",
                Json::string(
                    "Change a task's title, stream group (null clears it), status (queued, active, done or cancelled) or zero-based position in the ordered list; omitted fields stay unchanged. Requires confirmed: true and is journaled under the caller's name.",
                ),
            ),
            (
                "inputSchema",
                schema(
                    vec![
                        ("id", string_property()),
                        ("title", string_property()),
                        (
                            "stream",
                            Json::object(vec![(
                                "type",
                                Json::array(vec![Json::string("string"), Json::string("null")]),
                            )]),
                        ),
                        (
                            "status",
                            Json::object(vec![
                                ("type", Json::string("string")),
                                (
                                    "enum",
                                    Json::array(vec![
                                        Json::string("queued"),
                                        Json::string("active"),
                                        Json::string("done"),
                                        Json::string("cancelled"),
                                    ]),
                                ),
                            ]),
                        ),
                        (
                            "position",
                            Json::object(vec![("type", Json::string("integer")), ("minimum", Json::integer(0))]),
                        ),
                        ("confirmed", Json::object(vec![("type", Json::string("boolean"))])),
                    ],
                    &["id", "confirmed"],
                    false,
                ),
            ),
        ]),
        Json::object(vec![
            ("name", Json::string("remove_task")),
            (
                "description",
                Json::string(
                    "Remove one task from the chief's ordered task list. Requires confirmed: true and is journaled under the caller's name.",
                ),
            ),
            (
                "inputSchema",
                schema(
                    vec![
                        ("id", string_property()),
                        ("confirmed", Json::object(vec![("type", Json::string("boolean"))])),
                    ],
                    &["id", "confirmed"],
                    false,
                ),
            ),
        ]),
        Json::object(vec![
            ("name", Json::string("list_streams")),
            (
                "description",
                Json::string("List every stream with its key, label, status, model, workdir and open permissions."),
            ),
            ("inputSchema", schema(Vec::new(), &[], false)),
        ]),
        Json::object(vec![
            ("name", Json::string("list_permissions")),
            (
                "description",
                Json::string("List every open permission request across streams with its id and offered options."),
            ),
            ("inputSchema", schema(Vec::new(), &[], false)),
        ]),
        Json::object(vec![
            ("name", Json::string("get_stream_status")),
            (
                "description",
                Json::string(
                    "Return one stream's current card: label, status, model, pending prompts and open permissions.",
                ),
            ),
            ("inputSchema", schema(vec![("stream", string_property())], &["stream"], false)),
        ]),
        Json::object(vec![
            ("name", Json::string("get_stream_log")),
            ("description", Json::string("Return the recent normalised agent events of one stream, oldest first.")),
            (
                "inputSchema",
                schema(
                    vec![
                        ("stream", string_property()),
                        ("limit", Json::object(vec![("type", Json::string("integer")), ("minimum", Json::integer(0))])),
                    ],
                    &["stream"],
                    false,
                ),
            ),
        ]),
        Json::object(vec![
            ("name", Json::string("get_last_message")),
            (
                "description",
                Json::string("Return the last assistant message text of one stream, or a note that there is none yet."),
            ),
            ("inputSchema", schema(vec![("stream", string_property())], &["stream"], false)),
        ]),
        Json::object(vec![
            ("name", Json::string("notify_owner")),
            (
                "description",
                Json::string(
                    "Send an attention notice to the owner's console and journal it; use it when delegating a permission question, reporting no tasks or asking for a decision.",
                ),
            ),
            ("inputSchema", schema(vec![("message", string_property())], &["message"], false)),
        ]),
        Json::object(vec![
            ("name", Json::string("send_prompt")),
            (
                "description",
                Json::string(
                    "Send a prompt to one stream. Requires confirmed: true; actions are journaled under the caller's name.",
                ),
            ),
            (
                "inputSchema",
                schema(
                    vec![
                        ("stream", string_property()),
                        ("text", string_property()),
                        ("confirmed", Json::object(vec![("type", Json::string("boolean"))])),
                    ],
                    &["stream", "text", "confirmed"],
                    false,
                ),
            ),
        ]),
        Json::object(vec![
            ("name", Json::string("new_session")),
            (
                "description",
                Json::string(
                    "Start a fresh agent session for an idle stream (like pi /new), resetting its context, usage and transcript log. Requires confirmed: true and is journaled under the caller's name.",
                ),
            ),
            (
                "inputSchema",
                schema(
                    vec![
                        ("stream", string_property()),
                        ("confirmed", Json::object(vec![("type", Json::string("boolean"))])),
                    ],
                    &["stream", "confirmed"],
                    false,
                ),
            ),
        ]),
        Json::object(vec![
            ("name", Json::string("start_stream")),
            (
                "description",
                Json::string(
                    "Start a sleeping stream's agent process. Requires confirmed: true and is journaled under the caller's name.",
                ),
            ),
            (
                "inputSchema",
                schema(
                    vec![
                        ("stream", string_property()),
                        ("confirmed", Json::object(vec![("type", Json::string("boolean"))])),
                    ],
                    &["stream", "confirmed"],
                    false,
                ),
            ),
        ]),
        Json::object(vec![
            ("name", Json::string("stop_stream")),
            (
                "description",
                Json::string(
                    "Stop an idle non-chief stream's agent process (the chief always runs); the session resumes on the next start. Requires confirmed: true and is journaled under the caller's name.",
                ),
            ),
            (
                "inputSchema",
                schema(
                    vec![
                        ("stream", string_property()),
                        ("confirmed", Json::object(vec![("type", Json::string("boolean"))])),
                    ],
                    &["stream", "confirmed"],
                    false,
                ),
            ),
        ]),
        Json::object(vec![
            ("name", Json::string("shutdown_host")),
            (
                "description",
                Json::string(
                    "Power off the host after all work is finished. Requires confirmed: true and is journaled under the caller's name; use it only when asked for automatic shutdown and every stream is idle with no open permissions.",
                ),
            ),
            (
                "inputSchema",
                schema(
                    vec![("confirmed", Json::object(vec![("type", Json::string("boolean"))]))],
                    &["confirmed"],
                    false,
                ),
            ),
        ]),
        Json::object(vec![
            ("name", Json::string("answer_permission")),
            (
                "description",
                Json::string(
                    "Answer one open permission request by stream, request id and offered choice. Requires confirmed: true and is journaled under the caller's name.",
                ),
            ),
            (
                "inputSchema",
                schema(
                    vec![
                        ("stream", string_property()),
                        ("request_id", string_property()),
                        ("choice", string_property()),
                        ("confirmed", Json::object(vec![("type", Json::string("boolean"))])),
                    ],
                    &["stream", "request_id", "choice", "confirmed"],
                    false,
                ),
            ),
        ]),
    ];
    Json::object(vec![("tools", Json::array(tools))])
}
