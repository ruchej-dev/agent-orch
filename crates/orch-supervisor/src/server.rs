//! The Unix socket server: one JSONL connection per client over the supervisor's command surface.
//!
//! Every client talks to the supervisor and to nothing else (ADR 0001). Requests carry an `id`
//! answered by a matching `response`; a subscribed connection also receives pushed `event` records.
//! A malformed or unknown request gets a named error and the server keeps serving other records and
//! other connections.

use std::fmt;
use std::io::Write;
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use orch_core::json::Json;
use orch_core::jsonl::JsonlReader;
use orch_core::{ModelChoice, StreamKey};

use crate::protocol::{
    chief_access_to_json, chief_access_update_from_json, error_response, logged_event_to_json, model_catalog_to_json,
    model_to_json, ok_response, open_permission_to_json, permission_answer_from_json, stream_view_to_json,
    supervisor_event_to_json, tasks_to_json,
};
use crate::supervisor::{SendCommand, SendOutcome, Supervisor, SupervisorEvent};
use crate::tasks::{TaskStatus, TaskUpdate};

/// The supervisor could not own its socket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerError(pub String);

impl ServerError {
    /// Wraps a sentence describing what went wrong.
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for ServerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ServerError {}

/// A running Unix socket server; dropping it stops accepting and removes the socket file.
pub struct SocketServer {
    path: PathBuf,
    shutdown: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl SocketServer {
    /// Binds `path` and starts accepting clients in the background.
    pub fn start(path: impl Into<PathBuf>, supervisor: Arc<Supervisor>) -> Result<Self, ServerError> {
        let path = path.into();
        prepare_socket(&path)?;
        let listener = UnixListener::bind(&path)
            .map_err(|error| ServerError::new(format!("cannot bind socket `{}`: {error}", path.display())))?;
        if let Err(error) = listener.set_nonblocking(true) {
            let _ = std::fs::remove_file(&path);
            return Err(ServerError::new(format!("cannot configure socket `{}`: {error}", path.display())));
        }
        let shutdown = Arc::new(AtomicBool::new(false));
        let thread_shutdown = Arc::clone(&shutdown);
        let thread_supervisor = Arc::clone(&supervisor);
        let join = std::thread::Builder::new()
            .name("orch-socket-accept".to_owned())
            .spawn(move || accept_loop(listener, thread_supervisor, thread_shutdown))
            .map_err(|error| {
                let _ = std::fs::remove_file(&path);
                ServerError::new(format!("cannot start the socket accept thread: {error}"))
            })?;
        Ok(Self { path, shutdown, join: Some(join) })
    }

    /// The socket path this server is listening on.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// A flag the serve loop can watch; a `shutdown` request sets it after replying.
    pub fn shutdown_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.shutdown)
    }
}

impl Drop for SocketServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

fn prepare_socket(path: &Path) -> Result<(), ServerError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|error| ServerError::new(format!("cannot create `{}`: {error}", parent.display())))?;
    }
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => {
            if !metadata.file_type().is_socket() {
                return Err(ServerError::new(format!(
                    "`{}` exists and is not a Unix socket; choose another socket path",
                    path.display()
                )));
            }
            if UnixStream::connect(path).is_ok() {
                return Err(ServerError::new(format!(
                    "socket `{}` is already served by another supervisor",
                    path.display()
                )));
            }
            std::fs::remove_file(path).map_err(|error| {
                ServerError::new(format!("cannot remove stale socket `{}`: {error}", path.display()))
            })?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(ServerError::new(format!("cannot inspect socket `{}`: {error}", path.display())));
        }
    }
    Ok(())
}

fn accept_loop(listener: UnixListener, supervisor: Arc<Supervisor>, shutdown: Arc<AtomicBool>) {
    while !shutdown.load(Ordering::Relaxed) {
        match listener.accept() {
            Ok((stream, _address)) => {
                let _ = stream.set_nonblocking(false);
                let client_supervisor = Arc::clone(&supervisor);
                let client_shutdown = Arc::clone(&shutdown);
                let _ = std::thread::Builder::new()
                    .name("orch-socket-client".to_owned())
                    .spawn(move || handle_connection(stream, client_supervisor, client_shutdown));
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
}

fn handle_connection(stream: UnixStream, supervisor: Arc<Supervisor>, shutdown: Arc<AtomicBool>) {
    let Ok(read_stream) = stream.try_clone() else {
        return;
    };
    let writer = Arc::new(Mutex::new(stream));
    let closed = Arc::new(AtomicBool::new(false));
    let mut reader = JsonlReader::new(read_stream);
    let mut subscribed = false;
    loop {
        match reader.next_record() {
            Ok(Some(line)) => {
                let (keep, subscription) = handle_line(&line, &supervisor, &writer, &mut subscribed, &shutdown);
                if let Some(receiver) = subscription {
                    let event_writer = Arc::clone(&writer);
                    let event_closed = Arc::clone(&closed);
                    let _ = std::thread::Builder::new()
                        .name("orch-socket-events".to_owned())
                        .spawn(move || forward_events(receiver, event_writer, event_closed));
                }
                if !keep {
                    break;
                }
            }
            Ok(None) => break,
            Err(error) => {
                let _ = write_line(&writer, &error_response(None, &format!("cannot read the request: {error}")));
                break;
            }
        }
    }
    closed.store(true, Ordering::Relaxed);
}

fn forward_events(receiver: Receiver<SupervisorEvent>, writer: Arc<Mutex<UnixStream>>, closed: Arc<AtomicBool>) {
    loop {
        match receiver.recv_timeout(Duration::from_millis(200)) {
            Ok(event) => {
                if closed.load(Ordering::Relaxed) {
                    break;
                }
                if write_line(&writer, &supervisor_event_to_json(&event)).is_err() {
                    break;
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                if closed.load(Ordering::Relaxed) {
                    break;
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

enum Dispatch {
    Reply(Json),
    Subscribed(Receiver<SupervisorEvent>),
}

fn handle_line(
    line: &str,
    supervisor: &Supervisor,
    writer: &Arc<Mutex<UnixStream>>,
    subscribed: &mut bool,
    shutdown: &AtomicBool,
) -> (bool, Option<Receiver<SupervisorEvent>>) {
    let request = match Json::parse(line) {
        Ok(request) => request,
        Err(error) => {
            let keep = write_line(writer, &error_response(None, &format!("malformed JSON: {error}"))).is_ok();
            return (keep, None);
        }
    };
    if request.as_object().is_none() {
        let error = format!("a request must be a JSON object, found {}", request.kind());
        let keep = write_line(writer, &error_response(None, &error)).is_ok();
        return (keep, None);
    }
    let Some(id) = request.get("id").and_then(Json::as_str) else {
        let keep = write_line(writer, &error_response(None, "the request is missing a string `id`")).is_ok();
        return (keep, None);
    };
    if id.is_empty() {
        let keep = write_line(writer, &error_response(None, "the request has an empty `id`")).is_ok();
        return (keep, None);
    }
    let Some(command) = request.get("command").and_then(Json::as_str) else {
        let keep = write_line(writer, &error_response(Some(id), "the request is missing a string `command`")).is_ok();
        return (keep, None);
    };
    if command == "shutdown" {
        let result = Json::object(vec![("shutdown", Json::Bool(true))]);
        let _written = write_line(writer, &ok_response(Some(id), result)).is_ok();
        shutdown.store(true, Ordering::Relaxed);
        return (false, None);
    }
    match dispatch(command, &request, supervisor, subscribed) {
        Ok(Dispatch::Reply(result)) => {
            let keep = write_line(writer, &ok_response(Some(id), result)).is_ok();
            (keep, None)
        }
        Ok(Dispatch::Subscribed(receiver)) => {
            let keep = write_line(writer, &ok_response(Some(id), Json::object(Vec::new()))).is_ok();
            (keep, Some(receiver))
        }
        Err(message) => {
            let keep = write_line(writer, &error_response(Some(id), &message)).is_ok();
            (keep, None)
        }
    }
}

fn dispatch(command: &str, request: &Json, supervisor: &Supervisor, subscribed: &mut bool) -> Result<Dispatch, String> {
    match command {
        "list_streams" => {
            let views = supervisor.list_streams().map_err(|error| error.0)?;
            let streams = views.iter().map(stream_view_to_json).collect();
            Ok(Dispatch::Reply(Json::object(vec![("streams", Json::array(streams))])))
        }
        "get_stream_status" => {
            let key = request_stream(request)?;
            let view = supervisor.stream(&key).map_err(|error| error.0)?;
            Ok(Dispatch::Reply(stream_view_to_json(&view)))
        }
        "reload" => {
            let summary = supervisor.reload().map_err(|error| error.0)?;
            let keys = |items: &[StreamKey]| Json::array(items.iter().map(|key| Json::string(key.as_str())).collect());
            Ok(Dispatch::Reply(Json::object(vec![
                ("added", keys(&summary.added)),
                ("updated", keys(&summary.updated)),
                ("removed", keys(&summary.removed)),
            ])))
        }
        "notify" => {
            let message = request_text(request)?;
            let from = match request.get("from") {
                None | Some(Json::Null) => "person".to_owned(),
                Some(Json::String(text)) => text.clone(),
                Some(other) => {
                    return Err(format!("`from` must be a string or null, found {}", other.kind()));
                }
            };
            supervisor.notify(from, message).map_err(|error| error.0)?;
            Ok(Dispatch::Reply(Json::object(Vec::new())))
        }
        "list_permissions" => {
            let permissions = supervisor.open_permissions().map_err(|error| error.0)?;
            let items = permissions.iter().map(open_permission_to_json).collect();
            Ok(Dispatch::Reply(Json::object(vec![("permissions", Json::array(items))])))
        }
        "chief_access" => {
            let access = supervisor.chief_access().map_err(|error| error.0)?;
            Ok(Dispatch::Reply(chief_access_to_json(&access)))
        }
        "update_chief_access" => {
            let actor = match request.get("actor") {
                None | Some(Json::Null) => "person".to_owned(),
                Some(Json::String(text)) => text.clone(),
                Some(other) => {
                    return Err(format!("`actor` must be a string or null, found {}", other.kind()));
                }
            };
            if actor.trim().is_empty() {
                return Err("`actor` must not be empty".to_owned());
            }
            let update = chief_access_update_from_json(request).map_err(|error| error.0)?;
            let access = supervisor.update_chief_access(actor, update).map_err(|error| error.0)?;
            Ok(Dispatch::Reply(chief_access_to_json(&access)))
        }
        "list_tasks" => {
            let tasks = supervisor.list_tasks().map_err(|error| error.0)?;
            Ok(Dispatch::Reply(tasks_to_json(&tasks)))
        }
        "add_task" => {
            let actor = request_actor(request)?;
            let id =
                request.get("task_id").and_then(Json::as_str).ok_or_else(|| "missing string `task_id`".to_owned())?;
            let title =
                request.get("title").and_then(Json::as_str).ok_or_else(|| "missing string `title`".to_owned())?;
            let stream = match request.get("stream") {
                None | Some(Json::Null) => None,
                Some(Json::String(text)) => Some(text.clone()),
                Some(other) => {
                    return Err(format!("`stream` must be a string or null, found {}", other.kind()));
                }
            };
            let status = match request.get("status") {
                None | Some(Json::Null) => TaskStatus::Queued,
                Some(Json::String(word)) => TaskStatus::from_word(word).ok_or_else(|| {
                    format!("unknown task status `{word}` (expected queued, active, done or cancelled)")
                })?,
                Some(other) => {
                    return Err(format!("`status` must be a string, found {}", other.kind()));
                }
            };
            let position = request_position(request)?;
            let tasks = supervisor.add_task(actor, id, title, stream, status, position).map_err(|error| error.0)?;
            Ok(Dispatch::Reply(tasks_to_json(&tasks)))
        }
        "update_task" => {
            let actor = request_actor(request)?;
            let id =
                request.get("task_id").and_then(Json::as_str).ok_or_else(|| "missing string `task_id`".to_owned())?;
            let title = match request.get("title") {
                None => None,
                Some(Json::String(text)) => Some(text.clone()),
                Some(other) => {
                    return Err(format!("`title` must be a string, found {}", other.kind()));
                }
            };
            let stream = match request.get("stream") {
                None => None,
                Some(Json::Null) => Some(None),
                Some(Json::String(text)) => Some(Some(text.clone())),
                Some(other) => {
                    return Err(format!("`stream` must be a string or null, found {}", other.kind()));
                }
            };
            let status = match request.get("status") {
                None | Some(Json::Null) => None,
                Some(Json::String(word)) => Some(TaskStatus::from_word(word).ok_or_else(|| {
                    format!("unknown task status `{word}` (expected queued, active, done or cancelled)")
                })?),
                Some(other) => {
                    return Err(format!("`status` must be a string, found {}", other.kind()));
                }
            };
            let position = request_position(request)?;
            let update = TaskUpdate { title, stream, status, position };
            let tasks = supervisor.update_task(actor, id, update).map_err(|error| error.0)?;
            Ok(Dispatch::Reply(tasks_to_json(&tasks)))
        }
        "remove_task" => {
            let actor = request_actor(request)?;
            let id =
                request.get("task_id").and_then(Json::as_str).ok_or_else(|| "missing string `task_id`".to_owned())?;
            let tasks = supervisor.remove_task(actor, id).map_err(|error| error.0)?;
            Ok(Dispatch::Reply(tasks_to_json(&tasks)))
        }
        "shutdown_host" => {
            let actor = match request.get("actor") {
                None | Some(Json::Null) => "person".to_owned(),
                Some(Json::String(text)) => text.clone(),
                Some(other) => {
                    return Err(format!("`actor` must be a string or null, found {}", other.kind()));
                }
            };
            if actor.trim().is_empty() {
                return Err("`actor` must not be empty".to_owned());
            }
            if !matches!(request.get("confirmed"), Some(Json::Bool(true))) {
                return Err("`shutdown_host` requires `confirmed: true`".to_owned());
            }
            supervisor.shutdown_host(actor).map_err(|error| error.0)?;
            Ok(Dispatch::Reply(Json::object(vec![("shutdown", Json::Bool(true))])))
        }
        "subscribe" => {
            if *subscribed {
                return Err("this connection is already subscribed".to_owned());
            }
            let receiver = supervisor.subscribe().map_err(|error| error.0)?;
            *subscribed = true;
            Ok(Dispatch::Subscribed(receiver))
        }
        "get_log" | "get_stream_log" => {
            let key = request_stream(request)?;
            let limit = match request.get("limit") {
                None | Some(Json::Null) => None,
                Some(value) => {
                    let raw = value.as_i64().ok_or_else(|| "`limit` must be a non-negative integer".to_owned())?;
                    let limit =
                        usize::try_from(raw).map_err(|_| "`limit` must be a non-negative integer".to_owned())?;
                    Some(limit)
                }
            };
            let events = supervisor.recent_events(&key, limit).map_err(|error| error.0)?;
            let items = events.iter().map(logged_event_to_json).collect();
            Ok(Dispatch::Reply(Json::object(vec![("events", Json::array(items))])))
        }
        "prompt" | "send_prompt" | "steer" | "abort" => {
            let key = request_stream(request)?;
            let action = match command {
                "prompt" | "send_prompt" => SendCommand::Prompt(request_text(request)?),
                "steer" => SendCommand::Steer(request_text(request)?),
                _ => SendCommand::Abort,
            };
            let sent_by = match request.get("sent_by") {
                None | Some(Json::Null) => "person".to_owned(),
                Some(Json::String(text)) => text.clone(),
                Some(other) => {
                    return Err(format!("`sent_by` must be a string or null, found {}", other.kind()));
                }
            };
            if sent_by.trim().is_empty() {
                return Err("`sent_by` must not be empty".to_owned());
            }
            let outcome = supervisor.send_by(&key, sent_by, action).map_err(|error| error.0)?;
            Ok(Dispatch::Reply(Json::object(vec![("outcome", Json::string(outcome_word(outcome)))])))
        }
        "list_models" => {
            let key = request_stream(request)?;
            let catalog = supervisor.available_models(&key).map_err(|error| error.0)?;
            Ok(Dispatch::Reply(model_catalog_to_json(&catalog)))
        }
        "set_model" => {
            let key = request_stream(request)?;
            let provider = match request.get("provider") {
                None | Some(Json::Null) => None,
                Some(Json::String(text)) => Some(text.clone()),
                Some(other) => {
                    return Err(format!("`provider` must be a string or null, found {}", other.kind()));
                }
            };
            let model = request
                .get("model")
                .and_then(Json::as_str)
                .filter(|text| !text.is_empty())
                .ok_or_else(|| "missing non-empty string `model`".to_owned())?;
            let choice = ModelChoice { provider, model: model.to_owned() };
            supervisor.set_model(&key, choice.clone()).map_err(|error| error.0)?;
            Ok(Dispatch::Reply(Json::object(vec![("model", model_to_json(&choice))])))
        }
        "set_group" => {
            let key = request_stream(request)?;
            let group = match request.get("group") {
                None | Some(Json::Null) => None,
                Some(Json::String(text)) => Some(text.clone()),
                Some(other) => {
                    return Err(format!("`group` must be a string or null, found {}", other.kind()));
                }
            };
            let view = supervisor.set_group(&key, group).map_err(|error| error.0)?;
            Ok(Dispatch::Reply(stream_view_to_json(&view)))
        }
        "set_thinking_level" => {
            let key = request_stream(request)?;
            let level = request
                .get("level")
                .and_then(Json::as_str)
                .filter(|text| !text.is_empty())
                .ok_or_else(|| "missing non-empty string `level`".to_owned())?;
            supervisor.set_thinking_level(&key, level.to_owned()).map_err(|error| error.0)?;
            Ok(Dispatch::Reply(Json::object(vec![("level", Json::string(level))])))
        }
        "run_command" => {
            let key = request_stream(request)?;
            let command = request
                .get("text")
                .and_then(Json::as_str)
                .filter(|text| !text.trim().is_empty())
                .ok_or_else(|| "missing non-empty string `text`".to_owned())?;
            let exclude_from_context = match request.get("exclude_from_context") {
                None | Some(Json::Null) => false,
                Some(Json::Bool(value)) => *value,
                Some(other) => {
                    return Err(format!("`exclude_from_context` must be a boolean, found {}", other.kind()));
                }
            };
            supervisor.run_command(&key, command, exclude_from_context).map_err(|error| error.0)?;
            Ok(Dispatch::Reply(Json::object(vec![("outcome", Json::string("started"))])))
        }
        "start_stream" | "stop_stream" => {
            let key = request_stream(request)?;
            let sent_by = match request.get("sent_by") {
                None | Some(Json::Null) => "person".to_owned(),
                Some(Json::String(text)) => text.clone(),
                Some(other) => {
                    return Err(format!("`sent_by` must be a string or null, found {}", other.kind()));
                }
            };
            if sent_by.trim().is_empty() {
                return Err("`sent_by` must not be empty".to_owned());
            }
            if command == "start_stream" {
                supervisor.start_stream_by(&key, sent_by).map_err(|error| error.0)?;
            } else {
                supervisor.stop_stream_by(&key, sent_by).map_err(|error| error.0)?;
            }
            Ok(Dispatch::Reply(Json::object(Vec::new())))
        }
        "new_session" => {
            let key = request_stream(request)?;
            let sent_by = match request.get("sent_by") {
                None | Some(Json::Null) => "person".to_owned(),
                Some(Json::String(text)) => text.clone(),
                Some(other) => {
                    return Err(format!("`sent_by` must be a string or null, found {}", other.kind()));
                }
            };
            supervisor.new_session_by(&key, sent_by).map_err(|error| error.0)?;
            Ok(Dispatch::Reply(Json::object(Vec::new())))
        }
        "answer_permission" => {
            let key = request_stream(request)?;
            let answer = permission_answer_from_json(request).map_err(|error| error.0)?;
            let answered_by = match request.get("answered_by") {
                None | Some(Json::Null) => "person".to_owned(),
                Some(Json::String(text)) => text.clone(),
                Some(other) => {
                    return Err(format!("`answered_by` must be a string or null, found {}", other.kind()));
                }
            };
            if answered_by.trim().is_empty() {
                return Err("`answered_by` must not be empty".to_owned());
            }
            supervisor.answer_by(&key, answered_by, answer).map_err(|error| error.0)?;
            Ok(Dispatch::Reply(Json::object(Vec::new())))
        }
        other => Err(format!("unknown command `{other}`")),
    }
}

fn request_stream(request: &Json) -> Result<StreamKey, String> {
    let text = request.get("stream").and_then(Json::as_str).ok_or_else(|| "missing string `stream`".to_owned())?;
    StreamKey::new(text).map_err(|error| error.0)
}

fn request_text(request: &Json) -> Result<String, String> {
    request.get("text").and_then(Json::as_str).map(str::to_owned).ok_or_else(|| "missing string `text`".to_owned())
}

fn request_actor(request: &Json) -> Result<String, String> {
    let actor = match request.get("actor") {
        None | Some(Json::Null) => "person".to_owned(),
        Some(Json::String(text)) => text.clone(),
        Some(other) => {
            return Err(format!("`actor` must be a string or null, found {}", other.kind()));
        }
    };
    if actor.trim().is_empty() {
        return Err("`actor` must not be empty".to_owned());
    }
    Ok(actor)
}

fn request_position(request: &Json) -> Result<Option<usize>, String> {
    match request.get("position") {
        None | Some(Json::Null) => Ok(None),
        Some(value) => {
            let raw = value.as_i64().ok_or_else(|| "`position` must be a non-negative integer".to_owned())?;
            let position = usize::try_from(raw).map_err(|_| "`position` must be a non-negative integer".to_owned())?;
            Ok(Some(position))
        }
    }
}

fn outcome_word(outcome: SendOutcome) -> &'static str {
    match outcome {
        SendOutcome::Started => "started",
        SendOutcome::Queued => "queued",
        SendOutcome::Steered => "steered",
        SendOutcome::Aborted => "aborted",
        SendOutcome::Idle => "idle",
    }
}

fn write_line(writer: &Arc<Mutex<UnixStream>>, record: &Json) -> std::io::Result<()> {
    let mut line = record.to_json_string();
    line.push('\n');
    let mut guard = lock(writer);
    guard.write_all(line.as_bytes())?;
    guard.flush()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}
