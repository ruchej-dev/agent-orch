//! A JSONL client for the supervisor's Unix socket.
//!
//! The console, the CLI and the chief agent all use this door (ADR 0001). Events pushed after
//! `subscribe` are queued by arrival order while a request waits for its response; reconnecting
//! opens a fresh connection and sends `subscribe` again.

use std::collections::VecDeque;
use std::fmt;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use orch_core::StreamKey;
use orch_core::json::Json;
use orch_core::jsonl::JsonlReader;

use crate::protocol::{chief_access_from_json, chief_access_update_to_json, stream_view_from_json, tasks_from_json};
use crate::runtime::StreamView;
use crate::supervisor::{ChiefAccess, ChiefAccessUpdate};
use crate::tasks::Task;

/// The client could not reach or understand the supervisor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientError(pub String);

impl ClientError {
    /// Wraps a sentence describing what went wrong.
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ClientError {}

/// A connection to one supervisor socket.
pub struct SocketClient {
    path: PathBuf,
    writer: UnixStream,
    reader: JsonlReader<UnixStream>,
    next_id: u64,
    pending: VecDeque<Json>,
    subscribed: bool,
}

impl SocketClient {
    /// Connects to the supervisor socket at `path`.
    pub fn connect(path: impl Into<PathBuf>) -> Result<Self, ClientError> {
        let path = path.into();
        let (writer, reader) = open(&path)?;
        Ok(Self { path, writer, reader, next_id: 0, pending: VecDeque::new(), subscribed: false })
    }

    /// The socket path this client talks to.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether this client has an active subscription.
    pub fn is_subscribed(&self) -> bool {
        self.subscribed
    }

    /// Sends one command object (without `id`) and waits for its matching response, queueing any
    /// pushed events that arrive first.
    pub fn request(&mut self, command: Json) -> Result<Json, ClientError> {
        let id = self.next_request_id();
        let request = with_id(command, &id)?;
        write_record(&mut self.writer, &request)?;
        loop {
            let record = self.read_record()?;
            match record.get("type").and_then(Json::as_str) {
                Some("response") => {
                    let response_id = record.get("id").and_then(Json::as_str);
                    if response_id != Some(id.as_str()) {
                        continue;
                    }
                    if record.get("ok").and_then(Json::as_bool) == Some(true) {
                        return Ok(record.get("result").cloned().unwrap_or(Json::Null));
                    }
                    let error =
                        record.get("error").and_then(Json::as_str).unwrap_or("the supervisor refused the command");
                    return Err(ClientError::new(error.to_owned()));
                }
                Some("event") => self.pending.push_back(record),
                _ => {}
            }
        }
    }

    /// Fetches the chief's effective access policy, rules and permission overrides.
    pub fn chief_access(&mut self) -> Result<ChiefAccess, ClientError> {
        let result = self.request(Json::object(vec![("command", Json::string("chief_access"))]))?;
        chief_access_from_json(&result).map_err(|error| ClientError::new(error.0))
    }

    /// Validates and applies an edit to the chief's access settings as `actor`.
    pub fn update_chief_access(&mut self, actor: &str, update: &ChiefAccessUpdate) -> Result<ChiefAccess, ClientError> {
        let mut fields = vec![
            ("command".to_owned(), Json::string("update_chief_access")),
            ("actor".to_owned(), Json::string(actor)),
        ];
        if let Json::Object(items) = chief_access_update_to_json(update) {
            fields.extend(items);
        }
        let result = self.request(Json::Object(fields))?;
        chief_access_from_json(&result).map_err(|error| ClientError::new(error.0))
    }

    /// Assigns a stream to a named group or clears its group, returning the updated view.
    pub fn set_group(&mut self, key: &StreamKey, group: Option<&str>) -> Result<StreamView, ClientError> {
        let result = self.request(Json::object(vec![
            ("command", Json::string("set_group")),
            ("stream", Json::string(key.as_str())),
            ("group", group.map(Json::string).unwrap_or(Json::Null)),
        ]))?;
        stream_view_from_json(&result).map_err(|error| ClientError::new(error.0))
    }

    /// Fetches the chief's ordered task list.
    pub fn list_tasks(&mut self) -> Result<Vec<Task>, ClientError> {
        let result = self.request(Json::object(vec![("command", Json::string("list_tasks"))]))?;
        tasks_from_json(&result).map_err(|error| ClientError::new(error.0))
    }

    /// Subscribes this connection to pushed supervisor events.
    pub fn subscribe(&mut self) -> Result<(), ClientError> {
        if self.subscribed {
            return Ok(());
        }
        self.request(Json::object(vec![("command", Json::string("subscribe"))]))?;
        self.subscribed = true;
        Ok(())
    }

    /// Waits for the next pushed event record.
    pub fn next_event(&mut self) -> Result<Json, ClientError> {
        if let Some(event) = self.pending.pop_front() {
            return Ok(event);
        }
        loop {
            let record = self.read_record()?;
            match record.get("type").and_then(Json::as_str) {
                Some("event") => return Ok(record),
                Some("response") => continue,
                _ => continue,
            }
        }
    }

    /// Reopens the connection after the supervisor restarted and resubscribes when subscribed.
    pub fn reconnect(&mut self) -> Result<(), ClientError> {
        let (writer, reader) = open(&self.path)?;
        self.writer = writer;
        self.reader = reader;
        self.pending.clear();
        if self.subscribed {
            self.request(Json::object(vec![("command", Json::string("subscribe"))]))?;
            self.subscribed = true;
        }
        Ok(())
    }

    fn next_request_id(&mut self) -> String {
        let previous = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        format!("c{}", previous.saturating_add(1))
    }

    fn read_record(&mut self) -> Result<Json, ClientError> {
        let line = self
            .reader
            .next_record()
            .map_err(|error| ClientError::new(format!("cannot read from `{}`: {error}", self.path.display())))?
            .ok_or_else(|| {
                ClientError::new(format!("the supervisor closed the connection `{}`", self.path.display()))
            })?;
        Json::parse(&line).map_err(|error| ClientError::new(format!("malformed record from the supervisor: {error}")))
    }
}

fn open(path: &Path) -> Result<(UnixStream, JsonlReader<UnixStream>), ClientError> {
    let stream = UnixStream::connect(path).map_err(|error| {
        ClientError::new(format!(
            "no supervisor is listening on `{}`; run `orch serve` first ({error})",
            path.display()
        ))
    })?;
    let read_stream = stream.try_clone().map_err(|error| {
        ClientError::new(format!("cannot open the socket `{}` for reading: {error}", path.display()))
    })?;
    Ok((stream, JsonlReader::new(read_stream)))
}

fn with_id(command: Json, id: &str) -> Result<Json, ClientError> {
    let kind = command.kind();
    let Json::Object(fields) = command else {
        return Err(ClientError::new(format!("a client command must be a JSON object, found {kind}")));
    };
    let mut with_id = Vec::with_capacity(fields.len().saturating_add(1));
    with_id.push(("id".to_owned(), Json::string(id)));
    for (name, value) in fields {
        if name != "id" {
            with_id.push((name, value));
        }
    }
    Ok(Json::Object(with_id))
}

fn write_record(writer: &mut UnixStream, record: &Json) -> Result<(), ClientError> {
    let mut line = record.to_json_string();
    line.push('\n');
    writer
        .write_all(line.as_bytes())
        .and_then(|()| writer.flush())
        .map_err(|error| ClientError::new(format!("cannot write to the supervisor: {error}")))
}
