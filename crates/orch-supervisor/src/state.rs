//! On-disk stream snapshots and append-only event logs under the workspace's `.orch/` directory.
//!
//! Each stream's config profile, last status, exit code and opaque session reference live in
//! `.orch/streams/<key>.json`; every normalised event is appended to `.orch/logs/<key>.jsonl` with
//! its per-stream sequence number, so a supervisor restart rebuilds the board and recent log before
//! relaunching or resuming each agent.

use std::collections::{HashSet, VecDeque};
use std::io::Write;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use orch_core::json::Json;
use orch_core::jsonl::JsonlReader;
use orch_core::{Status, StreamKey, UsageSummary};

use crate::config::{StreamSpec, stream_spec_from_json, stream_spec_to_json};
use crate::protocol::{
    logged_event_from_json, logged_event_to_json, tasks_from_json, tasks_to_json, usage_summary_from_json,
    usage_summary_to_json,
};
use crate::runtime::LoggedEvent;
use crate::supervisor::SupervisorError;
use crate::tasks::{Task, validate_tasks};

/// One stream's persisted snapshot: its config profile plus what it was doing and how to resume.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StreamRecord {
    pub(crate) spec: StreamSpec,
    pub(crate) status: Status,
    pub(crate) exit_code: Option<i32>,
    pub(crate) resume_token: Option<String>,
    pub(crate) usage: UsageSummary,
    pub(crate) order: usize,
}

/// A stream rebuilt from disk with its bounded recent event log.
pub(crate) struct LoadedStream {
    pub(crate) record: StreamRecord,
    pub(crate) events: Vec<LoggedEvent>,
}

/// The state directory rooted at `.orch/` (configured through `SupervisorConfig::state_dir`).
pub(crate) struct StateStore {
    root: PathBuf,
}

impl StateStore {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self { root }
    }

    fn streams_dir(&self) -> PathBuf {
        self.root.join("streams")
    }

    fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    fn stream_path(&self, key: &StreamKey) -> PathBuf {
        self.streams_dir().join(format!("{}.json", key.as_str()))
    }

    fn log_path(&self, key: &StreamKey) -> PathBuf {
        self.logs_dir().join(format!("{}.jsonl", key.as_str()))
    }

    fn tasks_path(&self) -> PathBuf {
        self.root.join("tasks.json")
    }

    pub(crate) fn load_tasks(&self) -> Result<Vec<Task>, SupervisorError> {
        let path = self.tasks_path();
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                return Err(SupervisorError::new(format!("cannot read task list `{}`: {error}", path.display())));
            }
        };
        let json = Json::parse(&text)
            .map_err(|error| SupervisorError::new(format!("malformed task list `{}`: {error}", path.display())))?;
        let tasks = tasks_from_json(&json)
            .map_err(|error| SupervisorError::new(format!("invalid task list `{}`: {}", path.display(), error.0)))?;
        validate_tasks(tasks)
            .map_err(|message| SupervisorError::new(format!("invalid task list `{}`: {message}", path.display())))
    }

    pub(crate) fn write_tasks(&self, tasks: &[Task]) -> Result<(), SupervisorError> {
        std::fs::create_dir_all(&self.root).map_err(|error| {
            SupervisorError::new(format!("cannot create state directory `{}`: {error}", self.root.display()))
        })?;
        let path = self.tasks_path();
        let temp = self.root.join("tasks.json.tmp");
        let mut line = tasks_to_json(tasks).to_json_string();
        line.push('\n');
        std::fs::write(&temp, line)
            .map_err(|error| SupervisorError::new(format!("cannot write task list `{}`: {error}", temp.display())))?;
        std::fs::rename(&temp, &path)
            .map_err(|error| SupervisorError::new(format!("cannot replace task list `{}`: {error}", path.display())))
    }

    pub(crate) fn write_record(&self, record: &StreamRecord) -> Result<(), SupervisorError> {
        let dir = self.streams_dir();
        std::fs::create_dir_all(&dir).map_err(|error| {
            SupervisorError::new(format!("cannot create state directory `{}`: {error}", dir.display()))
        })?;
        let mut fields = match stream_spec_to_json(&record.spec) {
            Json::Object(fields) => fields,
            _ => Vec::new(),
        };
        fields.push(("status".to_owned(), Json::string(record.status.word())));
        fields.push((
            "exit_code".to_owned(),
            record.exit_code.map(|code| Json::integer(i64::from(code))).unwrap_or(Json::Null),
        ));
        fields
            .push(("resume_token".to_owned(), record.resume_token.as_deref().map(Json::string).unwrap_or(Json::Null)));
        fields.push(("usage".to_owned(), usage_summary_to_json(&record.usage)));
        fields.push(("order".to_owned(), Json::integer(i64::try_from(record.order).unwrap_or(i64::MAX))));
        let path = self.stream_path(&record.spec.key);
        let temp = self.streams_dir().join(format!("{}.json.tmp", record.spec.key.as_str()));
        let mut line = Json::Object(fields).to_json_string();
        line.push('\n');
        std::fs::write(&temp, line).map_err(|error| {
            SupervisorError::new(format!("cannot write stream snapshot `{}`: {error}", temp.display()))
        })?;
        std::fs::rename(&temp, &path).map_err(|error| {
            SupervisorError::new(format!("cannot replace stream snapshot `{}`: {error}", path.display()))
        })
    }

    pub(crate) fn remove_record(&self, key: &StreamKey) -> Result<(), SupervisorError> {
        let path = self.stream_path(key);
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => {
                Err(SupervisorError::new(format!("cannot remove stream snapshot `{}`: {error}", path.display())))
            }
        }
    }

    pub(crate) fn append_event(&self, key: &StreamKey, logged: &LoggedEvent) -> Result<(), SupervisorError> {
        let dir = self.logs_dir();
        std::fs::create_dir_all(&dir).map_err(|error| {
            SupervisorError::new(format!("cannot create log directory `{}`: {error}", dir.display()))
        })?;
        let path = self.log_path(key);
        let mut line = logged_event_to_json(logged).to_json_string();
        line.push('\n');
        let mut file =
            std::fs::OpenOptions::new().create(true).append(true).open(&path).map_err(|error| {
                SupervisorError::new(format!("cannot open stream log `{}`: {error}", path.display()))
            })?;
        file.write_all(line.as_bytes())
            .and_then(|()| file.flush())
            .and_then(|()| file.sync_data())
            .map_err(|error| SupervisorError::new(format!("cannot append to stream log `{}`: {error}", path.display())))
    }

    pub(crate) fn reset_log(&self, key: &StreamKey) -> Result<(), SupervisorError> {
        let path = self.log_path(key);
        match std::fs::symlink_metadata(&path) {
            Ok(_) => {
                let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
                let archive = self.logs_dir().join(format!("{}.jsonl.old.{nanos}", key.as_str()));
                std::fs::rename(&path, &archive).map_err(|error| {
                    SupervisorError::new(format!(
                        "cannot archive stream log `{}` to `{}`: {error}",
                        path.display(),
                        archive.display()
                    ))
                })?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(SupervisorError::new(format!("cannot inspect stream log `{}`: {error}", path.display())));
            }
        }
        Ok(())
    }

    pub(crate) fn load(&self, ring_capacity: usize) -> Result<Vec<LoadedStream>, SupervisorError> {
        let dir = self.streams_dir();
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                return Err(SupervisorError::new(format!("cannot read state directory `{}`: {error}", dir.display())));
            }
        };
        let mut paths: Vec<PathBuf> = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| {
                SupervisorError::new(format!("cannot read an entry in `{}`: {error}", dir.display()))
            })?;
            let path = entry.path();
            if path.extension().and_then(|extension| extension.to_str()) == Some("json") {
                paths.push(path);
            }
        }
        paths.sort();
        let mut loaded = Vec::new();
        let mut seen: HashSet<StreamKey> = HashSet::new();
        for path in paths {
            let text = std::fs::read_to_string(&path).map_err(|error| {
                SupervisorError::new(format!("cannot read stream snapshot `{}`: {error}", path.display()))
            })?;
            let json = Json::parse(&text).map_err(|error| {
                SupervisorError::new(format!("malformed stream snapshot `{}`: {error}", path.display()))
            })?;
            let record = parse_record(&json).map_err(|message| {
                SupervisorError::new(format!("invalid stream snapshot `{}`: {message}", path.display()))
            })?;
            if !seen.insert(record.spec.key.clone()) {
                return Err(SupervisorError::new(format!(
                    "stream `{}` appears twice in the state directory `{}`",
                    record.spec.key,
                    dir.display()
                )));
            }
            let events = self.load_log(&record.spec.key, ring_capacity)?;
            loaded.push(LoadedStream { record, events });
        }
        loaded.sort_by(|left, right| {
            (left.record.order, left.record.spec.key.as_str())
                .cmp(&(right.record.order, right.record.spec.key.as_str()))
        });
        Ok(loaded)
    }

    fn load_log(&self, key: &StreamKey, ring_capacity: usize) -> Result<Vec<LoggedEvent>, SupervisorError> {
        let path = self.log_path(key);
        let file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                return Err(SupervisorError::new(format!("cannot open stream log `{}`: {error}", path.display())));
            }
        };
        let mut reader = JsonlReader::new(file);
        let mut recent: VecDeque<LoggedEvent> = VecDeque::new();
        loop {
            match reader.next_record() {
                Ok(Some(line)) => {
                    let json = Json::parse(&line).map_err(|error| {
                        SupervisorError::new(format!("malformed stream log `{}`: {error}", path.display()))
                    })?;
                    let logged = logged_event_from_json(&json).map_err(|error| {
                        SupervisorError::new(format!("invalid stream log record in `{}`: {}", path.display(), error.0))
                    })?;
                    if recent.len() >= ring_capacity.max(1) {
                        recent.pop_front();
                    }
                    recent.push_back(logged);
                }
                Ok(None) => break,
                Err(error) => {
                    return Err(SupervisorError::new(format!("cannot read stream log `{}`: {error}", path.display())));
                }
            }
        }
        Ok(recent.into_iter().collect())
    }
}

fn parse_record(json: &Json) -> Result<StreamRecord, String> {
    let Some(fields) = json.as_object() else {
        return Err(format!("expected a JSON object, found {}", json.kind()));
    };
    let mut spec_fields: Vec<(String, Json)> = Vec::new();
    let mut status = None;
    let mut exit_code = None;
    let mut resume_token = None;
    let mut usage = UsageSummary::default();
    let mut order = 0usize;
    for (name, value) in fields {
        match name.as_str() {
            "key" | "workdir" | "label" | "group" | "backend" | "model" => {
                spec_fields.push((name.clone(), value.clone()));
            }
            "status" => {
                let word = value.as_str().ok_or("`status` must be a string")?;
                status = Some(status_from_word(word).ok_or_else(|| format!("unknown status `{word}`"))?);
            }
            "exit_code" => {
                exit_code = match value {
                    Json::Null => None,
                    other => {
                        let raw = other.as_i64().ok_or("`exit_code` must be an integer or null")?;
                        Some(i32::try_from(raw).map_err(|_| "`exit_code` is out of range for i32")?)
                    }
                };
            }
            "resume_token" => {
                resume_token = match value {
                    Json::Null => None,
                    Json::String(text) if !text.is_empty() => Some(text.clone()),
                    Json::String(_) => return Err("`resume_token` must not be empty".to_owned()),
                    other => return Err(format!("`resume_token` must be a string or null, found {}", other.kind())),
                };
            }
            "usage" => {
                usage = usage_summary_from_json(value).map_err(|error| error.0)?;
            }
            "order" => {
                let raw = value.as_i64().ok_or("`order` must be a non-negative integer")?;
                order = usize::try_from(raw).map_err(|_| "`order` must be a non-negative integer")?;
            }
            other => return Err(format!("unknown field `{other}` in a stream snapshot")),
        }
    }
    let spec = stream_spec_from_json(&Json::Object(spec_fields)).map_err(|error| error.0)?;
    let status = status.ok_or("missing `status`")?;
    Ok(StreamRecord { spec, status, exit_code, resume_token, usage, order })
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
