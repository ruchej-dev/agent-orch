//! The pi RPC adapter: `pi --mode rpc` through the backend trait.
//!
//! The wire lives entirely here. Records arriving on stdout are normalised to
//! [`orch_core::AgentEvent`], and the supervisor's commands are written as JSONL records on stdin.
//! Extension UI dialogs become [`orch_core::PermissionRequest`] values and answers become
//! `extension_ui_response` records.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use orch_backend::PermissionRules;
use orch_backend::{
    AgentBackend, AgentSession, BackendError, ChiefPermissionDefaults, EventSink, LaunchSpec, ModelCatalog,
    PermissionProfile, TOOL_SERVER_NAME, ToolServer,
};
use orch_core::json::Json;
use orch_core::{
    AgentEvent, AgentUsage, ModelChoice, PermissionAnswer, PermissionRequest, REASONING_EVENT_CHAR_LIMIT, tail_chars,
};

use orch_core::jsonl::{JsonlReader, LineError};

/// pi sends a whole tool result in one RPC record; keep a wider cap than the 4 MiB socket default
/// while still bounding the memory spent on one record.
const PI_MAX_RECORD_BYTES: usize = 16 * 1024 * 1024;

type Writer = Arc<Mutex<Option<Box<dyn Write + Send>>>>;
type Dialogs = Arc<Mutex<HashMap<String, DialogKind>>>;
type Pending = Arc<Mutex<HashMap<String, SyncSender<Json>>>>;
type ExitWaiter = Box<dyn FnOnce(bool) -> Option<i32> + Send>;

/// The backend that runs a stream's agent as a `pi --mode rpc` child process.
pub struct PiRpc {
    program: String,
    catalog: Mutex<Option<ModelCatalog>>,
    mcp_config_path: Option<PathBuf>,
}

impl PiRpc {
    /// Launches the `pi` found on `PATH`.
    pub fn new() -> Self {
        Self { program: "pi".to_owned(), catalog: Mutex::new(None), mcp_config_path: None }
    }

    /// Launches another program name or path instead of `pi`; useful for tests and alternate installs.
    pub fn with_program(program: impl Into<String>) -> Self {
        Self { program: program.into(), catalog: Mutex::new(None), mcp_config_path: None }
    }

    /// Uses `path` as pi's global `mcp.json` instead of the user's agent directory; useful for
    /// tests that check legacy entry cleanup without touching the real user config.
    pub fn with_mcp_config_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.mcp_config_path = Some(path.into());
        self
    }

    /// The global pi MCP config where older Orch versions wrote the shared `orch` entry.
    fn legacy_mcp_config_path(&self) -> Result<PathBuf, BackendError> {
        if let Some(path) = &self.mcp_config_path {
            return Ok(path.clone());
        }
        if let Some(dir) = std::env::var_os("PI_CODING_AGENT_DIR").filter(|value| !value.is_empty()) {
            return Ok(PathBuf::from(dir).join("mcp.json"));
        }
        let home = std::env::var_os("HOME")
            .filter(|value| !value.is_empty())
            .ok_or_else(|| BackendError::new("cannot find pi's mcp.json: HOME is not set"))?;
        Ok(PathBuf::from(home).join(".pi").join("agent").join("mcp.json"))
    }
}

impl Default for PiRpc {
    fn default() -> Self {
        Self::new()
    }
}

impl AgentBackend for PiRpc {
    fn name(&self) -> &'static str {
        "pi"
    }

    fn supports_resume(&self) -> bool {
        true
    }

    fn chief_permission_defaults(&self) -> ChiefPermissionDefaults {
        let mut allow_paths = vec!["*".to_owned()];
        allow_paths.extend(CHIEF_ALLOW_PATH_EXCEPTIONS.iter().map(|pattern| (*pattern).to_owned()));
        ChiefPermissionDefaults {
            allow_paths,
            deny_paths: CHIEF_DENY_PATHS.iter().map(|pattern| (*pattern).to_owned()).collect(),
            allow_commands: vec!["*".to_owned()],
            deny_commands: CHIEF_DENY_COMMANDS.iter().map(|pattern| (*pattern).to_owned()).collect(),
        }
    }

    fn available_models(&self, workdir: &Path) -> Result<ModelCatalog, BackendError> {
        if let Some(cached) = lock(&self.catalog).clone() {
            return Ok(cached);
        }
        let catalog = fetch_catalog(&self.program, workdir)?;
        *lock(&self.catalog) = Some(catalog.clone());
        Ok(catalog)
    }

    fn launch(&self, spec: LaunchSpec, events: Arc<dyn EventSink>) -> Result<Box<dyn AgentSession>, BackendError> {
        let mut command = Command::new(&self.program);
        command.current_dir(&spec.workdir);
        command.arg("--mode").arg("rpc");
        if let Some(provider) = &spec.model.provider {
            command.arg("--provider").arg(provider);
        }
        command.arg("--model").arg(&spec.model.model);
        if let Some(session) = &spec.resume {
            command.arg("--session-id").arg(session);
        }
        if let Some(server) = &spec.tool_server {
            remove_legacy_tool_server(server, &self.legacy_mcp_config_path()?)?;
            install_tool_server(server, &project_mcp_config_path(&spec.workdir))?;
            install_tool_permissions(server, &spec.workdir, &spec.permissions, spec.permission_profile)?;
            command.arg("--approve");
        } else {
            command.arg("--exclude-tools").arg(format!("mcp__{TOOL_SERVER_NAME}__*"));
        }
        if let Some(instructions) = &spec.instructions {
            command.arg("--append-system-prompt").arg(instructions);
        }
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = command.spawn().map_err(|error| {
            BackendError::new(format!(
                "could not start `{} --mode rpc` in `{}`: {error}",
                self.program,
                spec.workdir.display()
            ))
        })?;
        let pid = child.id();
        let Some(stdin) = child.stdin.take() else {
            let _ = child.kill();
            return Err(BackendError::new(format!("`{}` started without a stdin pipe", self.program)));
        };
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            return Err(BackendError::new(format!("`{}` started without a stdout pipe", self.program)));
        };
        let wait_exit: ExitWaiter = Box::new(move |terminate| {
            let mut child = child;
            if terminate {
                let _ = child.kill();
            }
            child.wait().ok().and_then(|status| status.code())
        });
        let detail = format!("pi rpc pid {pid}");
        let mut session = PiSession::start(
            Box::new(stdout),
            Box::new(stdin),
            events,
            detail,
            wait_exit,
            spec.workdir.clone(),
            Some(pid),
        )?;
        let state = session.query_state();
        session.session_id = state.session_id;
        if state.context_window.is_some() {
            *lock(&session.state.context_window) = state.context_window;
        }
        if state.auto_compact.is_some() {
            *lock(&session.state.auto_compact) = state.auto_compact;
        }
        Ok(Box::new(session))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DialogKind {
    /// `select`: any offered option becomes the response `value`.
    Value,
    /// `confirm`: `Yes`/`No` become `confirmed: true/false`.
    Confirm,
    /// `input`/`editor`: `Cancel` cancels, any other offered choice becomes `value`.
    CancellableValue,
}

#[derive(Clone)]
struct PiThreadState {
    pending: Pending,
    context_window: Arc<Mutex<Option<u64>>>,
    auto_compact: Arc<Mutex<Option<bool>>>,
    thinking_level: Arc<Mutex<Option<String>>>,
    reasoning_streamed: Arc<Mutex<bool>>,
    tool_paths: Arc<Mutex<HashMap<String, String>>>,
    bash_updates: Arc<Mutex<HashSet<String>>>,
    workdir: PathBuf,
    events: Arc<dyn EventSink>,
}

struct PiSession {
    writer: Writer,
    dialogs: Dialogs,
    state: PiThreadState,
    next_id: Arc<AtomicU64>,
    session_id: Option<String>,
    pid: Option<u32>,
    reader: Option<JoinHandle<()>>,
}

struct PiState {
    session_id: Option<String>,
    context_window: Option<u64>,
    auto_compact: Option<bool>,
    thinking_level: Option<String>,
}

impl PiSession {
    fn start(
        reader: Box<dyn Read + Send>,
        writer: Box<dyn Write + Send>,
        events: Arc<dyn EventSink>,
        detail: String,
        wait_exit: ExitWaiter,
        workdir: PathBuf,
        pid: Option<u32>,
    ) -> Result<Self, BackendError> {
        let writer: Writer = Arc::new(Mutex::new(Some(writer)));
        let dialogs: Dialogs = Arc::new(Mutex::new(HashMap::new()));
        let state = PiThreadState {
            pending: Arc::new(Mutex::new(HashMap::new())),
            context_window: Arc::new(Mutex::new(None)),
            auto_compact: Arc::new(Mutex::new(None)),
            thinking_level: Arc::new(Mutex::new(None)),
            reasoning_streamed: Arc::new(Mutex::new(false)),
            tool_paths: Arc::new(Mutex::new(HashMap::new())),
            bash_updates: Arc::new(Mutex::new(HashSet::new())),
            workdir,
            events: Arc::clone(&events),
        };
        let next_id = Arc::new(AtomicU64::new(0));
        let thread_writer = Arc::clone(&writer);
        let thread_dialogs = Arc::clone(&dialogs);
        let thread_state = state.clone();
        let handle = std::thread::Builder::new()
            .name("orch-pi-rpc".to_owned())
            .spawn(move || {
                let mut reader = JsonlReader::with_max_record_bytes(reader, PI_MAX_RECORD_BYTES);
                run_reader(&mut reader, &thread_writer, &thread_dialogs, &thread_state, events, detail, wait_exit);
            })
            .map_err(|error| BackendError::new(format!("cannot start the pi reader thread: {error}")))?;
        Ok(Self { writer, dialogs, state, next_id, session_id: None, pid, reader: Some(handle) })
    }

    fn command_id(&self) -> String {
        let previous = self.next_id.fetch_add(1, Ordering::Relaxed);
        format!("orch-{}", previous.saturating_add(1))
    }

    fn write_record(&self, record: &Json) -> Result<(), BackendError> {
        write_record(&self.writer, record)
    }

    fn close_stdin(&self) {
        let mut guard = lock(&self.writer);
        let _ = guard.take();
    }

    fn write_prompt_like(&self, kind: &str, text: String) -> Result<(), BackendError> {
        let record = Json::object(vec![
            ("id", Json::string(self.command_id())),
            ("type", Json::string(kind)),
            ("message", Json::string(text)),
        ]);
        self.write_record(&record)
    }

    /// Writes a command that expects a matching `response` record and waits for it.
    fn request(&self, build: impl FnOnce(&str) -> Json) -> Result<Json, BackendError> {
        self.request_with_timeout(build, Duration::from_secs(30))
    }

    fn request_with_timeout(&self, build: impl FnOnce(&str) -> Json, timeout: Duration) -> Result<Json, BackendError> {
        let id = self.command_id();
        let (sender, receiver) = mpsc::sync_channel(1);
        lock(&self.state.pending).insert(id.clone(), sender);
        let record = build(&id);
        if let Err(error) = self.write_record(&record) {
            lock(&self.state.pending).remove(&id);
            return Err(error);
        }
        match receiver.recv_timeout(timeout) {
            Ok(response) => Ok(response),
            Err(_) => {
                lock(&self.state.pending).remove(&id);
                let command = record.get("type").and_then(Json::as_str).unwrap_or("command");
                Err(BackendError::new(format!("pi did not answer `{command}` in time")))
            }
        }
    }

    /// Re-reads pi state and refreshes the cached model settings; a failed or slow read
    /// keeps the previous values, because the next event corrects them.
    fn refresh_state(&mut self) {
        let state = self.query_state();
        if let Some(id) = state.session_id {
            self.session_id = Some(id);
        }
        if let Some(window) = state.context_window {
            *lock(&self.state.context_window) = Some(window);
        }
        if let Some(auto) = state.auto_compact {
            *lock(&self.state.auto_compact) = Some(auto);
        }
        if let Some(level) = state.thinking_level {
            let changed = {
                let mut cached = lock(&self.state.thinking_level);
                if *cached == Some(level.clone()) {
                    false
                } else {
                    *cached = Some(level.clone());
                    true
                }
            };
            if changed {
                self.state.events.emit(AgentEvent::ThinkingLevelChanged { level });
            }
        }
    }

    fn query_state(&self) -> PiState {
        let response = self.request_with_timeout(
            |id| Json::object(vec![("id", Json::string(id)), ("type", Json::string("get_state"))]),
            Duration::from_secs(2),
        );
        let Ok(response) = response else {
            return PiState { session_id: None, context_window: None, auto_compact: None, thinking_level: None };
        };
        if response.get("success").and_then(Json::as_bool) == Some(false) {
            return PiState { session_id: None, context_window: None, auto_compact: None, thinking_level: None };
        }
        let data = response.get("data");
        let session_id = data
            .and_then(|data| data.get("sessionId"))
            .and_then(Json::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned);
        let context_window = data
            .and_then(|data| data.get("model"))
            .and_then(|model| model.get("contextWindow"))
            .and_then(Json::as_i64)
            .and_then(|value| u64::try_from(value).ok())
            .filter(|value| *value > 0);
        let auto_compact = data.and_then(|data| data.get("autoCompactionEnabled")).and_then(Json::as_bool);
        let thinking_level = data
            .and_then(|data| data.get("thinkingLevel"))
            .and_then(Json::as_str)
            .filter(|level| !level.is_empty())
            .map(str::to_owned);
        PiState { session_id, context_window, auto_compact, thinking_level }
    }
}

impl AgentSession for PiSession {
    fn prompt(&mut self, text: String) -> Result<(), BackendError> {
        self.write_prompt_like("prompt", text)
    }

    fn steer(&mut self, text: String) -> Result<(), BackendError> {
        self.write_prompt_like("steer", text)
    }

    fn abort(&mut self) -> Result<(), BackendError> {
        let record = Json::object(vec![("id", Json::string(self.command_id())), ("type", Json::string("abort"))]);
        self.write_record(&record)
    }

    fn set_model(&mut self, model: ModelChoice) -> Result<(), BackendError> {
        let (provider, model_id) = pi_model_fields(&model)?;
        let response = self.request(|id| {
            Json::object(vec![
                ("id", Json::string(id)),
                ("type", Json::string("set_model")),
                ("provider", Json::string(provider.clone())),
                ("modelId", Json::string(model_id.clone())),
            ])
        })?;
        if response.get("success").and_then(Json::as_bool) == Some(false) {
            let reason = response.get("error").and_then(Json::as_str).unwrap_or("no reason given");
            return Err(BackendError::new(format!("pi refused model `{}`: {reason}", model.model)));
        }
        self.refresh_state();
        Ok(())
    }

    fn set_thinking_level(&mut self, level: String) -> Result<(), BackendError> {
        let record = Json::object(vec![
            ("id", Json::string(self.command_id())),
            ("type", Json::string("set_thinking_level")),
            ("level", Json::string(level)),
        ]);
        self.write_record(&record)
    }

    fn new_session(&mut self) -> Result<(), BackendError> {
        let response =
            self.request(|id| Json::object(vec![("id", Json::string(id)), ("type", Json::string("new_session"))]))?;
        if response.get("success").and_then(Json::as_bool) == Some(false) {
            let reason = response.get("error").and_then(Json::as_str).unwrap_or("no reason given");
            return Err(BackendError::new(format!("pi refused new_session: {reason}")));
        }
        self.refresh_state();
        lock(&self.state.tool_paths).clear();
        Ok(())
    }

    fn answer_permission(&mut self, answer: PermissionAnswer) -> Result<(), BackendError> {
        let kind = lock(&self.dialogs).get(&answer.request_id).copied();
        let Some(kind) = kind else {
            return Err(BackendError::new(format!("pi has no open dialog `{}`", answer.request_id)));
        };
        let response = match kind {
            DialogKind::Confirm => {
                let confirmed = match answer.choice.as_str() {
                    "Yes" => true,
                    "No" => false,
                    other => {
                        return Err(BackendError::new(format!(
                            "pi confirm dialog `{}` accepts `Yes` or `No`, not `{other}`",
                            answer.request_id
                        )));
                    }
                };
                Json::object(vec![
                    ("type", Json::string("extension_ui_response")),
                    ("id", Json::string(answer.request_id.clone())),
                    ("confirmed", Json::Bool(confirmed)),
                ])
            }
            DialogKind::Value => Json::object(vec![
                ("type", Json::string("extension_ui_response")),
                ("id", Json::string(answer.request_id.clone())),
                ("value", Json::string(answer.choice.clone())),
            ]),
            DialogKind::CancellableValue => {
                if answer.choice == "Cancel" {
                    Json::object(vec![
                        ("type", Json::string("extension_ui_response")),
                        ("id", Json::string(answer.request_id.clone())),
                        ("cancelled", Json::Bool(true)),
                    ])
                } else {
                    Json::object(vec![
                        ("type", Json::string("extension_ui_response")),
                        ("id", Json::string(answer.request_id.clone())),
                        ("value", Json::string(answer.choice.clone())),
                    ])
                }
            }
        };
        self.write_record(&response)?;
        lock(&self.dialogs).remove(&answer.request_id);
        Ok(())
    }

    fn run_command(&mut self, command: String, exclude_from_context: bool) -> Result<(), BackendError> {
        let record = Json::object(vec![
            ("id", Json::string(self.command_id())),
            ("type", Json::string("bash")),
            ("command", Json::string(command)),
            ("excludeFromContext", Json::Bool(exclude_from_context)),
        ]);
        self.write_record(&record)
    }

    fn session_token(&self) -> Option<String> {
        self.session_id.clone()
    }

    fn process_id(&self) -> Option<u32> {
        self.pid
    }

    fn shutdown(&mut self) -> Result<(), BackendError> {
        self.close_stdin();
        if let Some(handle) = self.reader.take() {
            let _ = handle.join();
        }
        Ok(())
    }
}

impl Drop for PiSession {
    fn drop(&mut self) {
        self.close_stdin();
    }
}

/// Built-in filesystem denies for the chief, on every project: credentials and secrets only.
const CHIEF_DENY_PATHS: &[&str] = &[
    "**/.ssh/**",
    "**/.aws/credentials",
    "**/.aws/config",
    "**/.kube/config",
    "**/.netrc",
    "**/.docker/config.json",
    "**/.npmrc",
    "**/.env",
    "**/.env.*",
    "**/credentials.json",
    "**/secrets/**",
    "**/*.pem",
    "**/*.key",
    "**/*.p12",
    "**/*.pfx",
    "**/id_rsa",
    "**/id_ed25519",
    "**/auth.json",
];

/// Path patterns kept allowed even though a broad deny pattern covers them.
const CHIEF_ALLOW_PATH_EXCEPTIONS: &[&str] = &["**/.env.example"];

/// Built-in command denies for the chief: privilege escalation and destructive resets/force pushes.
const CHIEF_DENY_COMMANDS: &[&str] =
    &["sudo *", "su *", "rm -rf /", "rm -rf /*", "rm -rf ~", "rm -rf ~/*", "git push --force*", "git reset --hard*"];

/// Path patterns under which the assistant may write or edit: its own workdir and its `tmp` scratch.
fn writable_workdir_patterns(workdir: &Path) -> Vec<String> {
    let mut patterns = Vec::new();
    let absolute = std::path::absolute(workdir).unwrap_or_else(|_| workdir.to_path_buf());
    for path in [&absolute, &workdir.to_path_buf()] {
        let text = path.to_string_lossy();
        let trimmed = text.trim_end_matches('/');
        if trimmed.is_empty() {
            continue;
        }
        for pattern in [trimmed.to_owned(), format!("{trimmed}/**")] {
            if !patterns.contains(&pattern) {
                patterns.push(pattern);
            }
        }
    }
    for pattern in ["tmp", "tmp/**"] {
        let owned = pattern.to_owned();
        if !patterns.contains(&owned) {
            patterns.push(owned);
        }
    }
    patterns
}

/// Installs the chief workdir's pi permission rules so the chief has almost full freedom without
/// asking the owner for routine tools, while keeping critical paths and commands denied. Other
/// rules and fields are preserved, and configured path/command allow/deny rules extend the defaults
/// (deny wins). pi loads this project-scoped file when the chief launches with `--approve`.
fn install_tool_permissions(
    server: &ToolServer,
    workdir: &Path,
    overrides: &PermissionRules,
    profile: PermissionProfile,
) -> Result<(), BackendError> {
    let path = workdir.join(".pi").join("extensions").join("pi-permission-system").join("config.json");
    let existing = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => "{}".to_owned(),
        Err(error) => {
            return Err(BackendError::new(format!("cannot read pi permission config `{}`: {error}", path.display())));
        }
    };
    let root = Json::parse(&existing).map_err(|error| {
        BackendError::new(format!("pi permission config `{}` is not valid JSON: {error}", path.display()))
    })?;
    let Json::Object(mut fields) = root else {
        return Err(BackendError::new(format!(
            "pi permission config `{}` must be a JSON object, found {}",
            path.display(),
            root.kind()
        )));
    };
    let mut permission = match take_field(&mut fields, "permission") {
        None => Vec::new(),
        Some(Json::Object(items)) => items,
        Some(other) => {
            return Err(BackendError::new(format!(
                "pi permission config `{}` has a non-object `permission` field: {}",
                path.display(),
                other.kind()
            )));
        }
    };
    let mut path_rules = permission_map(&mut permission, "path", &path)?;
    let mut write_rules = permission_map(&mut permission, "write", &path)?;
    let mut edit_rules = permission_map(&mut permission, "edit", &path)?;
    let mut external_rules = permission_map(&mut permission, "external_directory", &path)?;
    let mut bash_rules = permission_map(&mut permission, "bash", &path)?;
    let write_patterns = writable_workdir_patterns(workdir);
    match profile {
        PermissionProfile::Assistant => {
            for map in [&mut path_rules, &mut external_rules] {
                set_rule_if_absent(map, "*", "allow");
                for pattern in CHIEF_DENY_PATHS {
                    set_rule(map, pattern, "deny");
                }
                for pattern in CHIEF_ALLOW_PATH_EXCEPTIONS {
                    set_rule(map, pattern, "allow");
                }
                for pattern in &overrides.allow_paths {
                    set_rule(map, pattern, "allow");
                }
                for pattern in &overrides.deny_paths {
                    set_rule(map, pattern, "deny");
                }
            }
            for map in [&mut write_rules, &mut edit_rules] {
                set_rule_if_absent(map, "*", "deny");
                for pattern in &write_patterns {
                    set_rule(map, pattern, "allow");
                }
                for pattern in CHIEF_ALLOW_PATH_EXCEPTIONS {
                    set_rule(map, pattern, "allow");
                }
                for pattern in &overrides.allow_paths {
                    set_rule(map, pattern, "allow");
                }
                for pattern in &overrides.deny_paths {
                    set_rule(map, pattern, "deny");
                }
            }
        }
        PermissionProfile::Chief | PermissionProfile::Standard => {
            for map in [&mut path_rules, &mut write_rules, &mut edit_rules, &mut external_rules] {
                set_rule_if_absent(map, "*", "allow");
                for pattern in CHIEF_DENY_PATHS {
                    set_rule(map, pattern, "deny");
                }
                for pattern in CHIEF_ALLOW_PATH_EXCEPTIONS {
                    set_rule(map, pattern, "allow");
                }
                for pattern in &overrides.allow_paths {
                    set_rule(map, pattern, "allow");
                }
                for pattern in &overrides.deny_paths {
                    set_rule(map, pattern, "deny");
                }
            }
        }
    }
    set_rule_if_absent(&mut bash_rules, "*", "allow");
    for pattern in CHIEF_DENY_COMMANDS {
        set_rule(&mut bash_rules, pattern, "deny");
    }
    for pattern in &overrides.allow_commands {
        set_rule(&mut bash_rules, pattern, "allow");
    }
    for pattern in &overrides.deny_commands {
        set_rule(&mut bash_rules, pattern, "deny");
    }
    let mut mcp = match take_field(&mut permission, "mcp") {
        None => Vec::new(),
        Some(Json::Object(items)) => items,
        Some(Json::String(state)) => vec![("*".to_owned(), Json::String(state))],
        Some(other) => {
            return Err(BackendError::new(format!(
                "pi permission config `{}` has an unsupported `permission.mcp` field: {}",
                path.display(),
                other.kind()
            )));
        }
    };
    if let Some((_, value)) = mcp.iter_mut().find(|(name, _)| name == &server.name) {
        *value = Json::string("allow");
    } else {
        mcp.push((server.name.clone(), Json::string("allow")));
    }
    permission.push(("path".to_owned(), Json::Object(path_rules)));
    permission.push(("write".to_owned(), Json::Object(write_rules)));
    permission.push(("edit".to_owned(), Json::Object(edit_rules)));
    permission.push(("external_directory".to_owned(), Json::Object(external_rules)));
    permission.push(("bash".to_owned(), Json::Object(bash_rules)));
    permission.push(("mcp".to_owned(), Json::Object(mcp)));
    fields.push(("permission".to_owned(), Json::Object(permission)));
    let mut text = Json::Object(fields).to_json_string();
    text.push('\n');
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|error| {
            BackendError::new(format!("cannot create pi permission directory `{}`: {error}", parent.display()))
        })?;
    }
    write_config_atomic(&path, &text, None, true)?;
    Ok(())
}

fn permission_map(
    permission: &mut Vec<(String, Json)>,
    name: &str,
    path: &Path,
) -> Result<Vec<(String, Json)>, BackendError> {
    match take_field(permission, name) {
        None => Ok(Vec::new()),
        Some(Json::Object(items)) => Ok(items),
        Some(other) => Err(BackendError::new(format!(
            "pi permission config `{}` has a non-object `permission.{name}` field: {}",
            path.display(),
            other.kind()
        ))),
    }
}

fn set_rule(map: &mut Vec<(String, Json)>, pattern: &str, action: &str) {
    if let Some((_, value)) = map.iter_mut().find(|(name, _)| name == pattern) {
        *value = Json::string(action);
    } else {
        map.push((pattern.to_owned(), Json::string(action)));
    }
}

fn set_rule_if_absent(map: &mut Vec<(String, Json)>, pattern: &str, action: &str) {
    if !map.iter().any(|(name, _)| name == pattern) {
        map.push((pattern.to_owned(), Json::string(action)));
    }
}

fn take_field(fields: &mut Vec<(String, Json)>, name: &str) -> Option<Json> {
    let index = fields.iter().position(|(key, _)| key == name)?;
    Some(fields.remove(index).1)
}

/// The project-scoped pi MCP config for one stream's workdir. pi loads it only for a trusted
/// project (the chief and assistant launch with `--approve`), so one stream's tools never share
/// or overwrite another stream's config.
fn project_mcp_config_path(workdir: &Path) -> PathBuf {
    workdir.join(".pi").join("mcp.json")
}

/// Removes an old shared `orch` entry from the user's global pi `mcp.json` after the move to
/// project-scoped configs. Other servers and fields are preserved; a missing file or entry leaves
/// the file untouched, while malformed JSON is refused without overwriting it.
fn remove_legacy_tool_server(server: &ToolServer, path: &Path) -> Result<(), BackendError> {
    let existing = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(BackendError::new(format!("cannot read pi MCP config `{}`: {error}", path.display())));
        }
    };
    let root = Json::parse(&existing)
        .map_err(|error| BackendError::new(format!("pi MCP config `{}` is not valid JSON: {error}", path.display())))?;
    let Json::Object(fields) = root else {
        return Err(BackendError::new(format!(
            "pi MCP config `{}` must be a JSON object, found {}",
            path.display(),
            root.kind()
        )));
    };
    let mut preserved: Vec<(String, Json)> = Vec::new();
    let mut had_servers = false;
    let mut found = false;
    let mut kept_servers: Vec<(String, Json)> = Vec::new();
    for (name, value) in fields {
        if name == "mcpServers" {
            had_servers = true;
            match value {
                Json::Object(items) => {
                    for (server_name, server_value) in items {
                        if server_name == server.name {
                            found = true;
                        } else {
                            kept_servers.push((server_name, server_value));
                        }
                    }
                }
                other => {
                    return Err(BackendError::new(format!(
                        "pi MCP config `{}` has a non-object `mcpServers` field: {}",
                        path.display(),
                        other.kind()
                    )));
                }
            }
        } else {
            preserved.push((name, value));
        }
    }
    if !found {
        return Ok(());
    }
    if had_servers {
        preserved.push(("mcpServers".to_owned(), Json::Object(kept_servers)));
    }
    let mut text = Json::Object(preserved).to_json_string();
    text.push('\n');
    let existing_permissions = std::fs::metadata(path).ok().map(|metadata| metadata.permissions());
    write_config_atomic(path, &text, existing_permissions, false)
}

/// Adds or replaces one stdio server in pi's `mcp.json`, preserving every other server and field.
fn install_tool_server(server: &ToolServer, path: &Path) -> Result<(), BackendError> {
    let existing = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => "{}".to_owned(),
        Err(error) => {
            return Err(BackendError::new(format!("cannot read pi MCP config `{}`: {error}", path.display())));
        }
    };
    let root = Json::parse(&existing)
        .map_err(|error| BackendError::new(format!("pi MCP config `{}` is not valid JSON: {error}", path.display())))?;
    let Json::Object(fields) = root else {
        return Err(BackendError::new(format!(
            "pi MCP config `{}` must be a JSON object, found {}",
            path.display(),
            root.kind()
        )));
    };
    let mut preserved: Vec<(String, Json)> = Vec::new();
    let mut servers: Vec<(String, Json)> = Vec::new();
    for (name, value) in fields {
        if name == "mcpServers" {
            match value {
                Json::Object(items) => servers = items,
                other => {
                    return Err(BackendError::new(format!(
                        "pi MCP config `{}` has a non-object `mcpServers` field: {}",
                        path.display(),
                        other.kind()
                    )));
                }
            }
        } else {
            preserved.push((name, value));
        }
    }
    let entry = Json::object(vec![
        ("command", Json::string(server.command.to_string_lossy().into_owned())),
        ("args", Json::array(server.args.iter().cloned().map(Json::string).collect())),
        ("exposure", Json::string("direct")),
        ("description", Json::string("Orch supervisor tools: watch streams and act only after confirmation.")),
    ]);
    if let Some((_, value)) = servers.iter_mut().find(|(name, _)| name == &server.name) {
        *value = entry;
    } else {
        servers.push((server.name.clone(), entry));
    }
    preserved.push(("mcpServers".to_owned(), Json::Object(servers)));
    let mut text = Json::Object(preserved).to_json_string();
    text.push('\n');
    write_config_atomic(path, &text, None, true)
}

/// Writes a config file atomically, preserving `permissions` when given and making new private
/// configs owner-only on Unix (`private`), so another agent on the same machine cannot read or
/// replace a stream's tool configuration by default.
fn write_config_atomic(
    path: &Path,
    text: &str,
    permissions: Option<std::fs::Permissions>,
    private: bool,
) -> Result<(), BackendError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|error| {
            BackendError::new(format!("cannot create pi config directory `{}`: {error}", parent.display()))
        })?;
    }
    let temp = path.with_extension("json.tmp");
    std::fs::write(&temp, text)
        .map_err(|error| BackendError::new(format!("cannot write `{}`: {error}", temp.display())))?;
    if let Some(permissions) = permissions {
        std::fs::set_permissions(&temp, permissions)
            .map_err(|error| BackendError::new(format!("cannot set permissions on `{}`: {error}", temp.display())))?;
    } else if private {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o600)).map_err(|error| {
                BackendError::new(format!("cannot set permissions on `{}`: {error}", temp.display()))
            })?;
        }
    }
    std::fs::rename(&temp, path)
        .map_err(|error| BackendError::new(format!("cannot replace pi MCP config `{}`: {error}", path.display())))
}

/// Asks a short-lived `pi --mode rpc` process for its available models and providers.
fn fetch_catalog(program: &str, workdir: &Path) -> Result<ModelCatalog, BackendError> {
    let mut command = Command::new(program);
    command.current_dir(workdir);
    command.arg("--mode").arg("rpc").arg("--no-session").arg("--no-mcp");
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = command.spawn().map_err(|error| {
        BackendError::new(format!("could not start `{program} --mode rpc` in `{}`: {error}", workdir.display()))
    })?;
    let request =
        Json::object(vec![("id", Json::string("orch-models")), ("type", Json::string("get_available_models"))]);
    let mut line = request.to_json_string();
    line.push('\n');
    let write_result = match child.stdin.take() {
        Some(mut stdin) => stdin.write_all(line.as_bytes()).and_then(|()| stdin.flush()),
        None => Err(std::io::Error::other("pi started without a stdin pipe")),
    };
    if let Err(error) = write_result {
        let _ = child.kill();
        let _ = child.wait();
        return Err(BackendError::new(format!("cannot ask `{program}` for its models: {error}")));
    }
    let response = match child.stdout.take() {
        Some(stdout) => read_catalog_response(stdout),
        None => Err(BackendError::new(format!("`{program}` started without a stdout pipe"))),
    };
    let _ = child.kill();
    let _ = child.wait();
    response
}

fn read_catalog_response(stdout: std::process::ChildStdout) -> Result<ModelCatalog, BackendError> {
    let mut reader = JsonlReader::new(stdout);
    for _ in 0..10_000 {
        match reader.next_record() {
            Ok(Some(line)) => {
                let Ok(record) = Json::parse(&line) else {
                    return Err(BackendError::new("pi get_available_models sent malformed JSON"));
                };
                if record.get("type").and_then(Json::as_str) == Some("response")
                    && record.get("id").and_then(Json::as_str) == Some("orch-models")
                {
                    return parse_catalog_response(&record);
                }
            }
            Ok(None) => break,
            Err(error) => return Err(BackendError::new(format!("cannot read pi models response: {error}"))),
        }
    }
    Err(BackendError::new("pi did not answer get_available_models"))
}

fn parse_catalog_response(record: &Json) -> Result<ModelCatalog, BackendError> {
    if record.get("success").and_then(Json::as_bool) == Some(false) {
        let reason = record.get("error").and_then(Json::as_str).unwrap_or("no reason given");
        return Err(BackendError::new(format!("pi refused get_available_models: {reason}")));
    }
    let Some(items) = record.get("data").and_then(|data| data.get("models")).and_then(Json::as_array) else {
        return Err(BackendError::new("pi get_available_models response has no `data.models` array"));
    };
    let mut providers: Vec<String> = Vec::new();
    let mut models: Vec<ModelChoice> = Vec::new();
    for item in items {
        let provider = item.get("provider").and_then(Json::as_str).filter(|text| !text.is_empty());
        let id = item.get("id").and_then(Json::as_str).filter(|text| !text.is_empty());
        let (Some(provider), Some(id)) = (provider, id) else {
            return Err(BackendError::new("pi model entry needs non-empty `provider` and `id` strings"));
        };
        if !providers.iter().any(|known| known == provider) {
            providers.push(provider.to_owned());
        }
        let choice = ModelChoice { provider: Some(provider.to_owned()), model: id.to_owned() };
        if !models.contains(&choice) {
            models.push(choice);
        }
    }
    providers.sort();
    models.sort_by(|left, right| {
        (left.provider.as_deref(), left.model.as_str()).cmp(&(right.provider.as_deref(), right.model.as_str()))
    });
    Ok(ModelCatalog { providers, models })
}

fn pi_model_fields(model: &ModelChoice) -> Result<(String, String), BackendError> {
    if let Some(provider) = &model.provider {
        return Ok((provider.clone(), model.model.clone()));
    }
    if let Some((provider, id)) = model.model.split_once('/')
        && !provider.is_empty()
        && !id.is_empty()
    {
        return Ok((provider.to_owned(), id.to_owned()));
    }
    Err(BackendError::new(format!(
        "pi needs a provider for model `{}`; the stream's model profile names none",
        model.model
    )))
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn write_record(writer: &Writer, record: &Json) -> Result<(), BackendError> {
    let mut line = record.to_json_string();
    line.push('\n');
    let mut guard = lock(writer);
    let Some(output) = guard.as_mut() else {
        return Err(BackendError::new("the pi session is already shut down"));
    };
    output
        .write_all(line.as_bytes())
        .and_then(|()| output.flush())
        .map_err(|error| BackendError::new(format!("cannot write to pi stdin: {error}")))
}

fn run_reader<R: Read>(
    reader: &mut JsonlReader<R>,
    writer: &Writer,
    dialogs: &Dialogs,
    state: &PiThreadState,
    events: Arc<dyn EventSink>,
    detail: String,
    wait_exit: ExitWaiter,
) {
    events.emit(AgentEvent::Started { detail });
    let mut terminate = false;
    loop {
        match reader.next_record() {
            Ok(Some(line)) => {
                if let Ok(record) = Json::parse(&line)
                    && record.get("type").and_then(Json::as_str) == Some("response")
                    && let Some(id) = record.get("id").and_then(Json::as_str)
                {
                    let waiting = lock(&state.pending).remove(id);
                    if let Some(sender) = waiting {
                        let _ = sender.send(record);
                        continue;
                    }
                }
                for event in handle_record(&line, writer, dialogs, state) {
                    events.emit(event);
                }
            }
            Ok(None) => break,
            Err(error) => {
                events.emit(AgentEvent::Failed { message: format!("pi RPC stream error: {error}") });
                match error {
                    LineError::TooLong { .. } | LineError::InvalidUtf8 => continue,
                    LineError::Io(_) => {
                        terminate = true;
                        break;
                    }
                }
            }
        }
    }
    lock(dialogs).clear();
    let code = wait_exit(terminate);
    events.emit(AgentEvent::Exited { code });
}

fn handle_record(line: &str, writer: &Writer, dialogs: &Dialogs, state: &PiThreadState) -> Vec<AgentEvent> {
    let record = match Json::parse(line) {
        Ok(record) => record,
        Err(error) => {
            return vec![AgentEvent::Failed { message: format!("malformed pi RPC record: {error}") }];
        }
    };
    let Some(kind) = record.get("type").and_then(Json::as_str) else {
        return vec![AgentEvent::Failed { message: "pi RPC record has no string `type`".to_owned() }];
    };
    match kind {
        "response" => {
            if record.get("success").and_then(Json::as_bool) == Some(false) {
                let command = record.get("command").and_then(Json::as_str).unwrap_or("unknown");
                let reason = record.get("error").and_then(Json::as_str).unwrap_or("no reason given");
                vec![AgentEvent::Failed { message: format!("pi command `{command}` failed: {reason}") }]
            } else if record.get("command").and_then(Json::as_str) == Some("bash") {
                handle_bash_response(&record, state)
            } else {
                Vec::new()
            }
        }
        "bash_execution_update" => {
            let delta = record.get("delta").and_then(Json::as_str).unwrap_or("");
            let id = record.get("id").and_then(Json::as_str).unwrap_or("");
            lock(&state.bash_updates).insert(id.to_owned());
            if delta.is_empty() { Vec::new() } else { vec![AgentEvent::CommandOutput { text: delta.to_owned() }] }
        }
        "message_end" => {
            let context = *lock(&state.context_window);
            let auto = *lock(&state.auto_compact);
            handle_message_end(&record, context, auto, &state.reasoning_streamed)
        }
        "message_start" => {
            *lock(&state.reasoning_streamed) = false;
            Vec::new()
        }
        "message_update" => handle_message_update(&record, &state.reasoning_streamed),
        "tool_execution_start" => {
            let name = record.get("toolName").and_then(Json::as_str).unwrap_or("tool");
            let summary = tool_call_summary(record.get("args"));
            if let (Some(id), Some(path)) =
                (record.get("toolCallId").and_then(Json::as_str), tool_path_from_args(record.get("args")))
            {
                lock(&state.tool_paths).insert(id.to_owned(), resolve_tool_path(&state.workdir, &path));
            }
            vec![AgentEvent::ToolCall { name: name.to_owned(), summary }]
        }
        "tool_execution_end" => {
            let name = record.get("toolName").and_then(Json::as_str).unwrap_or("tool");
            let ok = !record.get("isError").and_then(Json::as_bool).unwrap_or(false);
            let summary = tool_result_summary(record.get("result"));
            let path =
                record.get("toolCallId").and_then(Json::as_str).and_then(|id| lock(&state.tool_paths).remove(id));
            let has_image = result_has_image(record.get("result"));
            let mut events = vec![AgentEvent::ToolResult { name: name.to_owned(), ok, summary }];
            if has_image && let Some(path) = path {
                events.push(AgentEvent::Image { path });
            }
            events
        }
        "thinking_level_changed" => {
            let level = record.get("level").and_then(Json::as_str).filter(|level| !level.is_empty());
            match level {
                Some(level) => {
                    *lock(&state.thinking_level) = Some(level.to_owned());
                    vec![AgentEvent::ThinkingLevelChanged { level: level.to_owned() }]
                }
                None => Vec::new(),
            }
        }
        "agent_settled" => vec![AgentEvent::TurnEnded],
        "extension_ui_request" => handle_dialog(&record, writer, dialogs),
        "extension_error" => {
            let error = record.get("error").and_then(Json::as_str).unwrap_or("no message");
            let event = record.get("event").and_then(Json::as_str).unwrap_or("unknown");
            vec![AgentEvent::Failed { message: format!("pi extension error on `{event}`: {error}") }]
        }
        "agent_start"
        | "agent_end"
        | "turn_start"
        | "turn_end"
        | "queue_update"
        | "entry_appended"
        | "session_info_changed"
        | "compaction_start"
        | "compaction_end"
        | "auto_retry_start"
        | "auto_retry_end"
        | "summarization_retry_scheduled"
        | "summarization_retry_attempt_start"
        | "summarization_retry_finished"
        | "session" => Vec::new(),
        _ => Vec::new(),
    }
}

fn handle_bash_response(record: &Json, state: &PiThreadState) -> Vec<AgentEvent> {
    let data = record.get("data");
    let id = record.get("id").and_then(Json::as_str).unwrap_or("");
    let saw_updates = lock(&state.bash_updates).remove(id);
    let mut events = Vec::new();
    if !saw_updates
        && let Some(output) = data.and_then(|data| data.get("output")).and_then(Json::as_str)
        && !output.is_empty()
    {
        events.push(AgentEvent::CommandOutput { text: output.to_owned() });
    }
    let truncated = data.and_then(|data| data.get("truncated")).and_then(Json::as_bool).unwrap_or(false);
    if truncated {
        let text = match data.and_then(|data| data.get("fullOutputPath")).and_then(Json::as_str) {
            Some(path) => format!("output truncated; full output: {path}"),
            None => "output truncated".to_owned(),
        };
        events.push(AgentEvent::CommandOutput { text });
    }
    let exit_code =
        data.and_then(|data| data.get("exitCode")).and_then(Json::as_i64).and_then(|code| i32::try_from(code).ok());
    let cancelled = data.and_then(|data| data.get("cancelled")).and_then(Json::as_bool).unwrap_or(false);
    events.push(AgentEvent::CommandFinished { exit_code, cancelled });
    events
}

fn handle_message_update(record: &Json, reasoning_streamed: &Arc<Mutex<bool>>) -> Vec<AgentEvent> {
    let Some(event) = record.get("assistantMessageEvent") else {
        return Vec::new();
    };
    if event.get("type").and_then(Json::as_str) != Some("thinking_delta") {
        return Vec::new();
    }
    let Some(delta) = event.get("delta").and_then(Json::as_str).filter(|delta| !delta.is_empty()) else {
        return Vec::new();
    };
    *lock(reasoning_streamed) = true;
    vec![AgentEvent::Reasoning { text: tail_chars(delta, REASONING_EVENT_CHAR_LIMIT) }]
}

fn handle_message_end(
    record: &Json,
    context_window: Option<u64>,
    auto_compact: Option<bool>,
    reasoning_streamed: &Arc<Mutex<bool>>,
) -> Vec<AgentEvent> {
    let Some(message) = record.get("message") else {
        return Vec::new();
    };
    if message.get("role").and_then(Json::as_str) != Some("assistant") {
        return Vec::new();
    }
    let mut events = Vec::new();
    match message.get("content") {
        Some(Json::String(text)) if !text.is_empty() => {
            events.push(AgentEvent::Message { text: text.clone() });
        }
        Some(Json::Array(items)) => {
            let streamed = *lock(reasoning_streamed);
            for item in items {
                match item.get("type").and_then(Json::as_str) {
                    Some("text") => {
                        if let Some(text) = item.get("text").and_then(Json::as_str)
                            && !text.is_empty()
                        {
                            events.push(AgentEvent::Message { text: text.to_owned() });
                        }
                    }
                    Some("thinking") => {
                        if !streamed
                            && let Some(text) = item.get("thinking").or_else(|| item.get("text"))
                            && let Some(text) = text.as_str()
                            && !text.is_empty()
                        {
                            events.push(AgentEvent::Reasoning { text: tail_chars(text, REASONING_EVENT_CHAR_LIMIT) });
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
    *lock(reasoning_streamed) = false;
    if message.get("stopReason").and_then(Json::as_str) == Some("error") {
        let text = message.get("errorMessage").and_then(Json::as_str).unwrap_or("pi reported an error").to_owned();
        events.push(AgentEvent::Failed { message: text });
    }
    if let Some(usage) = message.get("usage") {
        events.push(AgentEvent::Usage(parse_usage(usage, context_window, auto_compact)));
    }
    events
}

fn json_u64(value: Option<&Json>) -> u64 {
    value.and_then(Json::as_i64).and_then(|number| u64::try_from(number).ok()).unwrap_or(0)
}

fn parse_cost_micros(value: Option<&Json>) -> u64 {
    let Some(Json::Number(text)) = value else {
        return 0;
    };
    let text = text.trim();
    if text.starts_with('-') {
        return 0;
    }
    let (whole_text, fraction_text) = text.split_once('.').unwrap_or((text, ""));
    let whole = whole_text.parse::<u64>().unwrap_or(0);
    let mut fraction = String::new();
    for ch in fraction_text.chars().take(6) {
        if ch.is_ascii_digit() {
            fraction.push(ch);
        } else {
            break;
        }
    }
    while fraction.len() < 6 {
        fraction.push('0');
    }
    let fraction = fraction.parse::<u64>().unwrap_or(0);
    whole.saturating_mul(1_000_000).saturating_add(fraction)
}

fn parse_usage(usage: &Json, context_window: Option<u64>, auto_compact: Option<bool>) -> AgentUsage {
    let input = json_u64(usage.get("input"));
    let output = json_u64(usage.get("output"));
    let cache_read = json_u64(usage.get("cacheRead"));
    let cache_write = json_u64(usage.get("cacheWrite"));
    let total_tokens = usage
        .get("totalTokens")
        .and_then(Json::as_i64)
        .and_then(|value| u64::try_from(value).ok())
        .unwrap_or_else(|| input.saturating_add(output).saturating_add(cache_read).saturating_add(cache_write));
    let cost_micros = parse_cost_micros(usage.get("cost").and_then(|cost| cost.get("total")));
    AgentUsage { input, output, cache_read, cache_write, total_tokens, cost_micros, context_window, auto_compact }
}

fn handle_dialog(record: &Json, writer: &Writer, dialogs: &Dialogs) -> Vec<AgentEvent> {
    let Some(method) = record.get("method").and_then(Json::as_str) else {
        return vec![AgentEvent::Failed { message: "pi extension_ui_request has no string `method`".to_owned() }];
    };
    if !matches!(method, "select" | "confirm" | "input" | "editor") {
        // notify/setStatus/setWidget/setTitle/set_editor_text are fire-and-forget and need no answer.
        return Vec::new();
    }
    let Some(id) = record.get("id").and_then(Json::as_str).filter(|id| !id.is_empty()) else {
        return vec![AgentEvent::Failed { message: format!("pi `{method}` dialog has no id") }];
    };
    let title = record
        .get("title")
        .and_then(Json::as_str)
        .filter(|title| !title.is_empty())
        .unwrap_or("pi requests a choice")
        .to_owned();
    let (detail, options, kind) = match method {
        "select" => {
            let options: Vec<String> = record
                .get("options")
                .and_then(Json::as_array)
                .map(|items| items.iter().filter_map(|item| item.as_str().map(str::to_owned)).collect())
                .unwrap_or_default();
            if options.is_empty() {
                let _ = write_record(
                    writer,
                    &Json::object(vec![
                        ("type", Json::string("extension_ui_response")),
                        ("id", Json::string(id)),
                        ("cancelled", Json::Bool(true)),
                    ]),
                );
                return vec![AgentEvent::Failed { message: format!("pi select dialog `{id}` offered no options") }];
            }
            (String::new(), options, DialogKind::Value)
        }
        "confirm" => {
            let detail = record.get("message").and_then(Json::as_str).unwrap_or("").to_owned();
            (detail, vec!["Yes".to_owned(), "No".to_owned()], DialogKind::Confirm)
        }
        "input" => {
            let detail = record.get("placeholder").and_then(Json::as_str).unwrap_or("").to_owned();
            (detail, vec!["Submit".to_owned(), "Cancel".to_owned()], DialogKind::CancellableValue)
        }
        "editor" => {
            let detail = record.get("prefill").and_then(Json::as_str).unwrap_or("").to_owned();
            (detail, vec!["Save".to_owned(), "Cancel".to_owned()], DialogKind::CancellableValue)
        }
        _ => return Vec::new(),
    };
    lock(dialogs).insert(id.to_owned(), kind);
    vec![AgentEvent::Permission(PermissionRequest { id: id.to_owned(), title, detail, options })]
}

fn tool_path_from_args(args: Option<&Json>) -> Option<String> {
    let args = args?;
    for field in ["path", "file_path", "filePath"] {
        if let Some(path) = args.get(field).and_then(Json::as_str).filter(|text| !text.is_empty()) {
            return Some(path.to_owned());
        }
    }
    None
}

fn resolve_tool_path(workdir: &Path, raw: &str) -> String {
    let path = PathBuf::from(raw);
    let resolved = if path.is_absolute() { path } else { workdir.join(path) };
    std::fs::canonicalize(&resolved).unwrap_or(resolved).to_string_lossy().into_owned()
}

fn result_has_image(result: Option<&Json>) -> bool {
    result
        .and_then(|result| result.get("content"))
        .and_then(Json::as_array)
        .is_some_and(|items| items.iter().any(|item| item.get("type").and_then(Json::as_str) == Some("image")))
}

fn tool_call_summary(args: Option<&Json>) -> String {
    let Some(args) = args else {
        return String::new();
    };
    if let Some(text) = args.get("command").and_then(Json::as_str) {
        return truncate(text, 160);
    }
    if let Some(text) = args.get("path").and_then(Json::as_str) {
        return truncate(text, 160);
    }
    truncate(&args.to_json_string(), 160)
}

fn tool_result_summary(result: Option<&Json>) -> String {
    let Some(result) = result else {
        return String::new();
    };
    if let Some(content) = result.get("content") {
        match content {
            Json::Array(items) => {
                let texts: Vec<&str> = items
                    .iter()
                    .filter_map(|item| {
                        if item.get("type").and_then(Json::as_str) == Some("text") {
                            item.get("text").and_then(Json::as_str)
                        } else {
                            None
                        }
                    })
                    .collect();
                if !texts.is_empty() {
                    return truncate(&texts.join("\n"), 160);
                }
                if items.iter().any(|item| item.get("type").and_then(Json::as_str) == Some("image")) {
                    return "[image]".to_owned();
                }
            }
            Json::String(text) => return truncate(text, 160),
            _ => {}
        }
    }
    truncate(&result.to_json_string(), 160)
}

fn truncate(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() { format!("{head}…") } else { head }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::time::Duration;

    use orch_core::StreamKey;

    struct ChannelSink(Sender<AgentEvent>);

    impl EventSink for ChannelSink {
        fn emit(&self, event: AgentEvent) {
            let _ = self.0.send(event);
        }
    }

    struct NoopSink;

    impl EventSink for NoopSink {
        fn emit(&self, _event: AgentEvent) {}
    }

    struct ChannelReader {
        receiver: Receiver<Vec<u8>>,
        pending: Vec<u8>,
        offset: usize,
    }

    impl ChannelReader {
        fn new(receiver: Receiver<Vec<u8>>) -> Self {
            Self { receiver, pending: Vec::new(), offset: 0 }
        }
    }

    impl Read for ChannelReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.offset >= self.pending.len() {
                let Ok(next) = self.receiver.recv() else {
                    return Ok(0);
                };
                self.pending = next;
                self.offset = 0;
            }
            let available = self.pending.get(self.offset..).unwrap_or(&[]);
            let count = available.len().min(buf.len());
            if let (Some(dst), Some(src)) = (buf.get_mut(..count), available.get(..count)) {
                dst.copy_from_slice(src);
            }
            self.offset += count;
            Ok(count)
        }
    }

    struct SharedWriter(Arc<Mutex<Vec<u8>>>);

    impl Write for SharedWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            lock(&self.0).extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    struct Harness {
        session: PiSession,
        lines: Option<Sender<Vec<u8>>>,
        written: Arc<Mutex<Vec<u8>>>,
        events: Receiver<AgentEvent>,
        stop: Arc<std::sync::atomic::AtomicBool>,
    }

    impl Harness {
        fn start() -> Self {
            Self::start_with_responder(true)
        }

        fn start_with_responder(respond: bool) -> Self {
            let (line_tx, line_rx) = mpsc::channel();
            let (event_tx, event_rx) = mpsc::channel();
            let written = Arc::new(Mutex::new(Vec::new()));
            let session = PiSession::start(
                Box::new(ChannelReader::new(line_rx)),
                Box::new(SharedWriter(Arc::clone(&written))),
                Arc::new(ChannelSink(event_tx)),
                "pi rpc fixture".to_owned(),
                Box::new(|_| Some(7)),
                std::env::temp_dir(),
                None,
            )
            .expect("test session starts");
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            if respond {
                let written_reply = Arc::clone(&written);
                let lines_reply = line_tx.clone();
                let stop_thread = Arc::clone(&stop);
                std::thread::spawn(move || {
                    let mut seen = 0usize;
                    while !stop_thread.load(Ordering::Relaxed) {
                        let records: Vec<Json> = String::from_utf8_lossy(&lock(&written_reply))
                            .lines()
                            .filter_map(|line| Json::parse(line).ok())
                            .collect();
                        while seen < records.len() {
                            let record = records.get(seen).cloned().unwrap_or(Json::Null);
                            seen = seen.saturating_add(1);
                            let kind = record.get("type").and_then(Json::as_str).unwrap_or_default().to_owned();
                            let id = record.get("id").and_then(Json::as_str).unwrap_or_default().to_owned();
                            let response = match kind.as_str() {
                                "set_model" => Some(Json::object(vec![
                                    ("id", Json::string(id)),
                                    ("type", Json::string("response")),
                                    ("command", Json::string("set_model")),
                                    ("success", Json::Bool(true)),
                                ])),
                                "new_session" => Some(Json::object(vec![
                                    ("id", Json::string(id)),
                                    ("type", Json::string("response")),
                                    ("command", Json::string("new_session")),
                                    ("success", Json::Bool(true)),
                                ])),
                                "get_state" => Some(Json::object(vec![
                                    ("id", Json::string(id)),
                                    ("type", Json::string("response")),
                                    ("command", Json::string("get_state")),
                                    ("success", Json::Bool(true)),
                                    (
                                        "data",
                                        Json::object(vec![
                                            ("sessionId", Json::string("sess-new")),
                                            ("model", Json::object(vec![("contextWindow", Json::integer(1_000_000))])),
                                            ("autoCompactionEnabled", Json::Bool(true)),
                                            ("thinkingLevel", Json::string("low")),
                                        ]),
                                    ),
                                ])),
                                "get_available_models" => Some(Json::object(vec![
                                    ("id", Json::string(id)),
                                    ("type", Json::string("response")),
                                    ("command", Json::string("get_available_models")),
                                    ("success", Json::Bool(true)),
                                    (
                                        "data",
                                        Json::object(vec![(
                                            "models",
                                            Json::array(vec![Json::object(vec![
                                                ("provider", Json::string("p")),
                                                ("id", Json::string("m1")),
                                            ])]),
                                        )]),
                                    ),
                                ])),
                                _ => None,
                            };
                            if let Some(response) = response {
                                let _ = lines_reply.send(format!("{}\n", response.to_json_string()).into_bytes());
                            }
                        }
                        std::thread::sleep(Duration::from_millis(2));
                    }
                });
            }
            Self { session, lines: Some(line_tx), written, events: event_rx, stop }
        }

        fn feed(&self, text: &str) {
            if let Some(lines) = &self.lines {
                let _ = lines.send(text.as_bytes().to_vec());
            }
        }

        fn close_input(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            self.lines = None;
        }

        fn next_event(&self) -> AgentEvent {
            self.events.recv_timeout(Duration::from_secs(2)).expect("an event arrives")
        }
    }

    impl Drop for Harness {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
        }
    }

    /// Serializes tests that write an executable script and spawn a child, so a fork in one test
    /// cannot inherit the other test's still-open script fd and trip ETXTBSY.
    static SCRIPT_LOCK: Mutex<()> = Mutex::new(());

    fn written_lines(written: &Mutex<Vec<u8>>) -> Vec<Json> {
        let bytes = lock(written).clone();
        let text = String::from_utf8(bytes).expect("written lines are UTF-8");
        text.lines().filter_map(|line| Json::parse(line).ok()).collect()
    }

    #[test]
    fn the_recorded_fixture_replays_into_the_documented_event_sequence() {
        let fixture = include_str!("../tests/fixtures/rpc-session.jsonl");
        let lines: Vec<&str> = fixture.lines().collect();
        let dialog = lines
            .iter()
            .position(|line| line.contains("\"type\":\"extension_ui_request\""))
            .expect("fixture has a permission dialog");
        let mut harness = Harness::start();
        assert_eq!(harness.next_event(), AgentEvent::Started { detail: "pi rpc fixture".to_owned() });

        harness.feed(&format!("{}\n", lines.get(..=dialog).expect("dialog line").join("\n")));
        assert_eq!(harness.next_event(), AgentEvent::Message { text: "Let me check.".to_owned() });
        assert_eq!(
            harness.next_event(),
            AgentEvent::Usage(AgentUsage {
                input: 10,
                output: 8,
                cache_read: 0,
                cache_write: 0,
                total_tokens: 18,
                cost_micros: 0,
                context_window: None,
                auto_compact: None,
            })
        );
        assert_eq!(
            harness.next_event(),
            AgentEvent::ToolCall { name: "read".to_owned(), summary: "README.md".to_owned() }
        );
        assert_eq!(
            harness.next_event(),
            AgentEvent::ToolResult { name: "read".to_owned(), ok: true, summary: "# Orch".to_owned() }
        );
        assert_eq!(
            harness.next_event(),
            AgentEvent::Permission(PermissionRequest {
                id: "ui-1".to_owned(),
                title: "Allow reading README.md?".to_owned(),
                detail: String::new(),
                options: vec!["Allow once".to_owned(), "Deny".to_owned()],
            })
        );
        assert!(lock(&harness.written).is_empty(), "no answer has been written yet");

        harness
            .session
            .answer_permission(PermissionAnswer { request_id: "ui-1".to_owned(), choice: "Allow once".to_owned() })
            .expect("answer is written");
        let written = written_lines(&harness.written);
        assert_eq!(written.len(), 1);
        let response = written.first().expect("one response line");
        assert_eq!(response.get("type").and_then(Json::as_str), Some("extension_ui_response"));
        assert_eq!(response.get("id").and_then(Json::as_str), Some("ui-1"));
        assert_eq!(response.get("value").and_then(Json::as_str), Some("Allow once"));

        let tail = lines.get(dialog + 1..).expect("lines after dialog").join("\n");
        harness.feed(&format!("{tail}\n"));
        harness.close_input();
        assert_eq!(harness.next_event(), AgentEvent::Message { text: "Done.".to_owned() });
        assert_eq!(
            harness.next_event(),
            AgentEvent::Usage(AgentUsage {
                input: 20,
                output: 3,
                cache_read: 0,
                cache_write: 0,
                total_tokens: 23,
                cost_micros: 0,
                context_window: None,
                auto_compact: None,
            })
        );
        assert_eq!(harness.next_event(), AgentEvent::TurnEnded);
        assert_eq!(harness.next_event(), AgentEvent::Exited { code: Some(7) });
    }

    #[test]
    fn commands_are_written_as_jsonl_with_unique_ids() {
        let mut harness = Harness::start();
        assert_eq!(harness.next_event(), AgentEvent::Started { detail: "pi rpc fixture".to_owned() });
        harness.session.prompt("hello".to_owned()).expect("prompt writes");
        harness.session.steer("wait".to_owned()).expect("steer writes");
        harness.session.abort().expect("abort writes");
        harness
            .session
            .set_model(ModelChoice { provider: Some("anthropic".to_owned()), model: "claude".to_owned() })
            .expect("set_model writes");
        harness.session.set_thinking_level("high".to_owned()).expect("set_thinking_level writes");
        let lines = written_lines(&harness.written);
        assert_eq!(lines.len(), 6);
        assert_eq!(lines.first().and_then(|line| line.get("type")).and_then(Json::as_str), Some("prompt"));
        assert_eq!(lines.first().and_then(|line| line.get("message")).and_then(Json::as_str), Some("hello"));
        assert_eq!(lines.get(1).and_then(|line| line.get("type")).and_then(Json::as_str), Some("steer"));
        assert_eq!(lines.get(1).and_then(|line| line.get("message")).and_then(Json::as_str), Some("wait"));
        assert_eq!(lines.get(2).and_then(|line| line.get("type")).and_then(Json::as_str), Some("abort"));
        let model_line = lines.get(3).expect("set_model line");
        assert_eq!(model_line.get("type").and_then(Json::as_str), Some("set_model"));
        assert_eq!(model_line.get("provider").and_then(Json::as_str), Some("anthropic"));
        assert_eq!(model_line.get("modelId").and_then(Json::as_str), Some("claude"));
        let state_line = lines.get(4).expect("get_state line");
        assert_eq!(state_line.get("type").and_then(Json::as_str), Some("get_state"));
        let thinking_line = lines.get(5).expect("set_thinking_level line");
        assert_eq!(thinking_line.get("type").and_then(Json::as_str), Some("set_thinking_level"));
        assert_eq!(thinking_line.get("level").and_then(Json::as_str), Some("high"));
        let mut ids: Vec<&str> = lines.iter().filter_map(|line| line.get("id").and_then(Json::as_str)).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 6, "every command has its own id");
    }

    #[test]
    fn run_command_writes_bash_rpc_and_maps_updates_and_final_result() {
        let mut harness = Harness::start_with_responder(false);
        assert_eq!(harness.next_event(), AgentEvent::Started { detail: "pi rpc fixture".to_owned() });
        harness.session.run_command("ls -la".to_owned(), true).expect("bash command writes");
        let lines = written_lines(&harness.written);
        assert_eq!(lines.len(), 1);
        let record = lines.first().expect("bash record");
        assert_eq!(record.get("type").and_then(Json::as_str), Some("bash"));
        assert_eq!(record.get("command").and_then(Json::as_str), Some("ls -la"));
        assert_eq!(record.get("excludeFromContext").and_then(Json::as_bool), Some(true));
        let id = record.get("id").and_then(Json::as_str).expect("bash id").to_owned();
        let update = Json::object(vec![
            ("type", Json::string("bash_execution_update")),
            ("id", Json::string(id.clone())),
            ("delta", Json::string("hello ")),
        ]);
        harness.feed(&format!("{}\n", update.to_json_string()));
        assert_eq!(harness.next_event(), AgentEvent::CommandOutput { text: "hello ".to_owned() });
        let response = Json::object(vec![
            ("id", Json::string(id)),
            ("type", Json::string("response")),
            ("command", Json::string("bash")),
            ("success", Json::Bool(true)),
            (
                "data",
                Json::object(vec![
                    ("output", Json::string("hello world")),
                    ("exitCode", Json::integer(0)),
                    ("cancelled", Json::Bool(false)),
                    ("truncated", Json::Bool(false)),
                ]),
            ),
        ]);
        harness.feed(&format!("{}\n", response.to_json_string()));
        assert_eq!(harness.next_event(), AgentEvent::CommandFinished { exit_code: Some(0), cancelled: false });

        harness.session.run_command("pwd".to_owned(), false).expect("second bash command writes");
        let lines = written_lines(&harness.written);
        let second = lines.get(1).expect("second bash record");
        assert_eq!(second.get("excludeFromContext").and_then(Json::as_bool), Some(false));
        let id = second.get("id").and_then(Json::as_str).expect("second bash id").to_owned();
        let response = Json::object(vec![
            ("id", Json::string(id)),
            ("type", Json::string("response")),
            ("command", Json::string("bash")),
            ("success", Json::Bool(true)),
            (
                "data",
                Json::object(vec![
                    ("output", Json::string("/tmp")),
                    ("exitCode", Json::integer(2)),
                    ("cancelled", Json::Bool(false)),
                    ("truncated", Json::Bool(false)),
                ]),
            ),
        ]);
        harness.feed(&format!("{}\n", response.to_json_string()));
        assert_eq!(harness.next_event(), AgentEvent::CommandOutput { text: "/tmp".to_owned() });
        assert_eq!(harness.next_event(), AgentEvent::CommandFinished { exit_code: Some(2), cancelled: false });
    }

    #[test]
    fn a_model_without_provider_splits_provider_slash_model_or_fails() {
        assert_eq!(
            pi_model_fields(&ModelChoice { provider: None, model: "acme/model-x".to_owned() }).ok(),
            Some(("acme".to_owned(), "model-x".to_owned()))
        );
        let error = pi_model_fields(&ModelChoice { provider: None, model: "bare".to_owned() })
            .err()
            .map(|error| error.0)
            .unwrap_or_default();
        assert!(error.contains("provider"), "error names the missing provider: {error}");
    }

    #[test]
    fn a_confirm_dialog_maps_to_yes_no_and_confirmed_boolean() {
        let mut harness = Harness::start();
        assert_eq!(harness.next_event(), AgentEvent::Started { detail: "pi rpc fixture".to_owned() });
        harness.feed(
            "{\"type\":\"extension_ui_request\",\"id\":\"c1\",\"method\":\"confirm\",\"title\":\"Clear session?\",\"message\":\"All messages will be lost.\"}\n",
        );
        assert_eq!(
            harness.next_event(),
            AgentEvent::Permission(PermissionRequest {
                id: "c1".to_owned(),
                title: "Clear session?".to_owned(),
                detail: "All messages will be lost.".to_owned(),
                options: vec!["Yes".to_owned(), "No".to_owned()],
            })
        );
        harness
            .session
            .answer_permission(PermissionAnswer { request_id: "c1".to_owned(), choice: "No".to_owned() })
            .expect("confirm answer writes");
        let lines = written_lines(&harness.written);
        let response = lines.first().expect("one response line");
        assert_eq!(response.get("type").and_then(Json::as_str), Some("extension_ui_response"));
        assert_eq!(response.get("id").and_then(Json::as_str), Some("c1"));
        assert_eq!(response.get("confirmed").and_then(Json::as_bool), Some(false));
        let stale = harness
            .session
            .answer_permission(PermissionAnswer { request_id: "c1".to_owned(), choice: "Yes".to_owned() })
            .err()
            .map(|error| error.0)
            .unwrap_or_default();
        assert!(stale.contains("no open dialog"), "a repeated answer is refused: {stale}");
    }

    #[test]
    fn failed_commands_malformed_records_and_stream_errors_become_failed_events() {
        let mut harness = Harness::start();
        assert_eq!(harness.next_event(), AgentEvent::Started { detail: "pi rpc fixture".to_owned() });
        harness.feed(
            "{\"type\":\"response\",\"command\":\"set_model\",\"success\":false,\"error\":\"Model not found: bad/model\"}\n",
        );
        assert_eq!(
            harness.next_event(),
            AgentEvent::Failed { message: "pi command `set_model` failed: Model not found: bad/model".to_owned() }
        );
        harness.feed("not json\n");
        match harness.next_event() {
            AgentEvent::Failed { message } => assert!(message.contains("malformed pi RPC record"), "got `{message}`"),
            other => panic!("expected Failed, got {other:?}"),
        }
        harness.feed("{\"type\":\"extension_error\",\"event\":\"tool_call\",\"error\":\"boom\"}\n");
        assert_eq!(
            harness.next_event(),
            AgentEvent::Failed { message: "pi extension error on `tool_call`: boom".to_owned() }
        );
        harness.feed("{\"type\":\"agent_settled\",\"aborted\":false}\n");
        assert_eq!(harness.next_event(), AgentEvent::TurnEnded);
        harness.close_input();
        assert_eq!(harness.next_event(), AgentEvent::Exited { code: Some(7) });
    }

    #[test]
    fn an_oversized_tool_result_above_the_default_socket_cap_is_delivered() {
        let mut harness = Harness::start();
        assert_eq!(harness.next_event(), AgentEvent::Started { detail: "pi rpc fixture".to_owned() });
        let payload = "x".repeat(4 * 1024 * 1024 + 1024);
        let record = Json::object(vec![
            ("type", Json::string("tool_execution_end")),
            ("toolName", Json::string("bash")),
            ("isError", Json::Bool(false)),
            (
                "result",
                Json::object(vec![(
                    "content",
                    Json::array(vec![Json::object(vec![
                        ("type", Json::string("text")),
                        ("text", Json::string(payload)),
                    ])]),
                )]),
            ),
        ]);
        harness.feed(&format!("{}\n", record.to_json_string()));
        match harness.next_event() {
            AgentEvent::ToolResult { name, ok, summary } => {
                assert_eq!(name, "bash");
                assert!(ok, "the tool result is not an error");
                assert!(summary.ends_with('…'), "the summary is still bounded: {summary}");
            }
            other => panic!("expected ToolResult, got {other:?}"),
        }
        harness.close_input();
        assert_eq!(harness.next_event(), AgentEvent::Exited { code: Some(7) });
    }

    #[test]
    fn a_record_over_the_pi_cap_is_logged_and_the_reader_keeps_going() {
        let mut harness = Harness::start();
        assert_eq!(harness.next_event(), AgentEvent::Started { detail: "pi rpc fixture".to_owned() });
        let mut huge = String::from("{\"type\":\"message_end\",\"text\":\"");
        huge.push_str(&"y".repeat(PI_MAX_RECORD_BYTES + 1024));
        huge.push_str("\"}");
        harness.feed(&format!("{huge}\n"));
        match harness.next_event() {
            AgentEvent::Failed { message } => {
                assert!(message.contains("pi RPC stream error"), "got `{message}");
                assert!(message.contains(&PI_MAX_RECORD_BYTES.to_string()), "the failure names the cap: `{message}`");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
        harness.feed("{\"type\":\"agent_settled\",\"aborted\":false}\n");
        assert_eq!(harness.next_event(), AgentEvent::TurnEnded);
        harness.close_input();
        assert_eq!(harness.next_event(), AgentEvent::Exited { code: Some(7) });
    }

    #[test]
    fn a_fatal_reader_error_terminates_the_child_and_emits_exited() {
        struct FailingReader;
        impl Read for FailingReader {
            fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("broken pipe"))
            }
        }
        let (event_tx, event_rx) = mpsc::channel();
        let terminated = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&terminated);
        let session = PiSession::start(
            Box::new(FailingReader),
            Box::new(SharedWriter(Arc::new(Mutex::new(Vec::new())))),
            Arc::new(ChannelSink(event_tx)),
            "pi rpc fixture".to_owned(),
            Box::new(move |terminate| {
                flag.store(terminate, std::sync::atomic::Ordering::Relaxed);
                Some(5)
            }),
            std::env::temp_dir(),
            None,
        )
        .expect("test session starts");
        assert_eq!(
            event_rx.recv_timeout(Duration::from_secs(2)).expect("started"),
            AgentEvent::Started { detail: "pi rpc fixture".to_owned() }
        );
        match event_rx.recv_timeout(Duration::from_secs(2)).expect("failed") {
            AgentEvent::Failed { message } => assert!(message.contains("pi RPC stream error"), "got `{message}"),
            other => panic!("expected Failed, got {other:?}"),
        }
        assert_eq!(
            event_rx.recv_timeout(Duration::from_secs(2)).expect("exited"),
            AgentEvent::Exited { code: Some(5) }
        );
        assert!(terminated.load(std::sync::atomic::Ordering::Relaxed), "a fatal reader error kills the child");
        drop(session);
    }

    #[test]
    fn a_refused_set_model_returns_the_backend_reason() {
        let mut harness = Harness::start_with_responder(false);
        assert_eq!(harness.next_event(), AgentEvent::Started { detail: "pi rpc fixture".to_owned() });
        let lines = harness.lines.as_ref().cloned();
        let written = Arc::clone(&harness.written);
        std::thread::spawn(move || {
            let mut sent = false;
            for _ in 0..500 {
                if !lock(&written).is_empty() {
                    sent = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            if sent && let Some(lines) = lines {
                let response = Json::object(vec![
                    ("id", Json::string("orch-1")),
                    ("type", Json::string("response")),
                    ("command", Json::string("set_model")),
                    ("success", Json::Bool(false)),
                    ("error", Json::string("Model not found: nope/nope")),
                ]);
                let _ = lines.send(format!("{}\n", response.to_json_string()).into_bytes());
            }
        });
        let error = harness
            .session
            .set_model(ModelChoice { provider: Some("nope".to_owned()), model: "nope".to_owned() })
            .err()
            .map(|error| error.0)
            .unwrap_or_default();
        assert!(error.contains("Model not found: nope/nope"), "backend reason is surfaced: {error}");
    }

    #[test]
    fn installing_the_orch_tool_server_preserves_other_pi_mcp_servers() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.subsec_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("orch-pi-mcp-{}-{unique}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("mcp.json");
        let original = r#"{"mcpServers":{"z3l":{"command":"python3","args":["bridge.py"]}},"theme":"dark"}"#;
        assert!(std::fs::write(&path, original).is_ok());
        let server = ToolServer {
            name: "orch".to_owned(),
            command: PathBuf::from("/usr/local/bin/orch"),
            args: vec!["mcp".to_owned(), "--socket".to_owned(), "/tmp/z3l/.orch/orch.sock".to_owned()],
        };
        install_tool_server(&server, &path).expect("mcp config is updated");
        let text = std::fs::read_to_string(&path).expect("mcp config is readable");
        let parsed = Json::parse(&text).expect("updated config is JSON");
        assert_eq!(parsed.get("theme").and_then(Json::as_str), Some("dark"), "root fields survive");
        let servers = parsed.get("mcpServers").and_then(Json::as_object).expect("mcpServers exists");
        assert!(servers.iter().any(|(name, _)| name == "z3l"), "other servers survive");
        let orch = parsed.get("mcpServers").and_then(|value| value.get("orch")).expect("orch entry is added");
        assert_eq!(orch.get("command").and_then(Json::as_str), Some("/usr/local/bin/orch"));
        assert_eq!(orch.get("exposure").and_then(Json::as_str), Some("direct"));
        assert_eq!(orch.get("args").and_then(Json::as_array).map(<[Json]>::len), Some(3));

        let broken = dir.join("broken.json");
        assert!(std::fs::write(&broken, "not json").is_ok());
        let error = install_tool_server(&server, &broken).err().map(|error| error.0).unwrap_or_default();
        assert!(error.contains("not valid JSON"), "malformed config is refused: {error}");
        assert_eq!(std::fs::read_to_string(&broken).unwrap_or_default(), "not json", "malformed config is untouched");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn chief_permission_defaults_report_the_built_in_allow_and_deny_rules() {
        let defaults = PiRpc::new().chief_permission_defaults();
        assert!(defaults.allow_paths.iter().any(|pattern| pattern == "*"));
        assert!(defaults.allow_paths.iter().any(|pattern| pattern == "**/.env.example"));
        assert!(defaults.deny_paths.iter().any(|pattern| pattern == "**/.ssh/**"));
        assert!(defaults.deny_paths.iter().any(|pattern| pattern == "**/.env.*"));
        assert!(defaults.allow_commands.iter().any(|pattern| pattern == "*"));
        assert!(defaults.deny_commands.iter().any(|pattern| pattern == "sudo *"));
        assert!(defaults.deny_commands.iter().any(|pattern| pattern == "git reset --hard*"));
    }

    #[test]
    fn installing_the_orch_permission_rule_preserves_other_pi_permission_settings() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.subsec_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("orch-pi-permissions-{}-{unique}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(".pi/extensions/pi-permission-system/config.json");
        assert!(std::fs::create_dir_all(path.parent().unwrap_or(&dir)).is_ok());
        let original = r#"{"debugLog":true,"permission":{"bash":{"*":"allow"},"mcp":{"*":"ask","bimcraft":"allow"}}}"#;
        assert!(std::fs::write(&path, original).is_ok());
        let server = ToolServer {
            name: "orch".to_owned(),
            command: PathBuf::from("/usr/local/bin/orch"),
            args: vec!["mcp".to_owned()],
        };
        install_tool_permissions(&server, &dir, &PermissionRules::default(), PermissionProfile::Chief)
            .expect("permission config is updated");
        let text = std::fs::read_to_string(&path).expect("permission config is readable");
        let parsed = Json::parse(&text).expect("updated permission config is JSON");
        assert_eq!(parsed.get("debugLog").and_then(Json::as_bool), Some(true), "root fields survive");
        let permission = parsed.get("permission").expect("permission exists");
        assert_eq!(
            permission.get("bash").and_then(|value| value.get("*")).and_then(Json::as_str),
            Some("allow"),
            "other surfaces survive"
        );
        let mcp = permission.get("mcp").expect("mcp surface exists");
        assert_eq!(mcp.get("*").and_then(Json::as_str), Some("ask"), "the catch-all survives");
        assert_eq!(mcp.get("bimcraft").and_then(Json::as_str), Some("allow"), "other servers survive");
        assert_eq!(mcp.get("orch").and_then(Json::as_str), Some("allow"), "orch is allowed");
        for surface in ["path", "write", "edit", "external_directory"] {
            let map = permission.get(surface).expect("surface exists");
            assert_eq!(map.get("*").and_then(Json::as_str), Some("allow"), "{surface} defaults to allow");
            assert_eq!(map.get("**/.ssh/**").and_then(Json::as_str), Some("deny"), "{surface} denies ssh keys");
        }
        assert_eq!(
            permission.get("bash").and_then(|value| value.get("sudo *")).and_then(Json::as_str),
            Some("deny"),
            "bash denies privilege escalation"
        );

        let string_mcp = dir.join("string-mcp");
        let string_path = string_mcp.join(".pi/extensions/pi-permission-system/config.json");
        assert!(std::fs::create_dir_all(string_path.parent().unwrap_or(&dir)).is_ok());
        assert!(std::fs::write(&string_path, r#"{"permission":{"mcp":"ask"}}"#).is_ok());
        install_tool_permissions(&server, &string_mcp, &PermissionRules::default(), PermissionProfile::Chief)
            .expect("string mcp state is widened to a map");
        let text = std::fs::read_to_string(&string_path).expect("permission config is readable");
        let parsed = Json::parse(&text).expect("updated permission config is JSON");
        let mcp = parsed.get("permission").and_then(|value| value.get("mcp")).expect("mcp surface exists");
        assert_eq!(mcp.get("*").and_then(Json::as_str), Some("ask"), "the old state stays the catch-all");
        assert_eq!(mcp.get("orch").and_then(Json::as_str), Some("allow"), "orch is allowed");

        let broken = dir.join("broken");
        let broken_path = broken.join(".pi/extensions/pi-permission-system/config.json");
        assert!(std::fs::create_dir_all(broken_path.parent().unwrap_or(&dir)).is_ok());
        assert!(std::fs::write(&broken_path, "not json").is_ok());
        let error = install_tool_permissions(&server, &broken, &PermissionRules::default(), PermissionProfile::Chief)
            .err()
            .map(|error| error.0)
            .unwrap_or_default();
        assert!(error.contains("not valid JSON"), "malformed config is refused: {error}");
        assert_eq!(std::fs::read_to_string(&broken_path).unwrap_or_default(), "not json", "broken config is untouched");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn configured_permission_rules_extend_the_chief_defaults_and_deny_wins() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.subsec_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("orch-pi-permission-overrides-{}-{unique}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        let server = ToolServer {
            name: "orch".to_owned(),
            command: PathBuf::from("/usr/local/bin/orch"),
            args: vec!["mcp".to_owned()],
        };
        let rules = PermissionRules {
            allow_paths: vec!["/var/tmp/*".to_owned()],
            deny_paths: vec!["**/custom-secret/**".to_owned()],
            allow_commands: vec!["cargo *".to_owned()],
            deny_commands: vec!["curl *".to_owned(), "sudo *".to_owned()],
        };
        install_tool_permissions(&server, &dir, &rules, PermissionProfile::Chief)
            .expect("permission config is updated");
        let path = dir.join(".pi/extensions/pi-permission-system/config.json");
        let parsed = Json::parse(&std::fs::read_to_string(path).expect("config readable")).expect("config is JSON");
        let permission = parsed.get("permission").expect("permission exists");
        assert_eq!(
            permission.get("external_directory").and_then(|value| value.get("/var/tmp/*")).and_then(Json::as_str),
            Some("allow"),
            "configured paths are allowed on external access too"
        );
        assert_eq!(
            permission.get("path").and_then(|value| value.get("**/custom-secret/**")).and_then(Json::as_str),
            Some("deny"),
            "configured path denies apply"
        );
        let bash = permission.get("bash").expect("bash exists");
        assert_eq!(bash.get("cargo *").and_then(Json::as_str), Some("allow"));
        assert_eq!(bash.get("curl *").and_then(Json::as_str), Some("deny"));
        assert_eq!(bash.get("sudo *").and_then(Json::as_str), Some("deny"), "deny wins on a default pattern");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_chief_launch_installs_the_tool_server_without_excluding_it() {
        use std::os::unix::fs::PermissionsExt;
        let _script_guard = SCRIPT_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.subsec_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("orch-pi-chief-{}-{unique}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        let args_file = dir.join("args.txt");
        let legacy_mcp_path = dir.join("global-mcp.json");
        assert!(
            std::fs::write(
                &legacy_mcp_path,
                r#"{"mcpServers":{"z3l":{"command":"python3","args":["x"]},"orch":{"command":"/old/orch","args":["mcp","--assistant"]}}}"#,
            )
            .is_ok()
        );
        let script = dir.join("fake-pi");
        let body = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nIFS= read -r _ || exit 1\nprintf '%s\\n' '{{\"id\":\"orch-1\",\"type\":\"response\",\"command\":\"get_state\",\"success\":true,\"data\":{{\"sessionId\":\"sess-chief\"}}}}'\n",
            args_file.display()
        );
        assert!(std::fs::write(&script, body).is_ok());
        if let Ok(mut permissions) = std::fs::metadata(&script).map(|meta| meta.permissions()) {
            permissions.set_mode(0o755);
            let _ = std::fs::set_permissions(&script, permissions);
        }
        let backend = PiRpc::with_program(script.to_string_lossy().into_owned()).with_mcp_config_path(&legacy_mcp_path);
        let server = ToolServer {
            name: "orch".to_owned(),
            command: PathBuf::from("/usr/local/bin/orch"),
            args: vec!["mcp".to_owned(), "--socket".to_owned(), "/tmp/orch.sock".to_owned()],
        };
        let spec = LaunchSpec {
            key: StreamKey::new("chief").expect("valid key"),
            workdir: dir.clone(),
            model: ModelChoice { provider: Some("p".to_owned()), model: "m".to_owned() },
            resume: None,
            tool_server: Some(server),
            instructions: Some("You are the chief.".to_owned()),
            permissions: PermissionRules::default(),
            permission_profile: PermissionProfile::Chief,
        };
        let session = backend.launch(spec, Arc::new(NoopSink)).expect("chief script launches");
        let args = std::fs::read_to_string(&args_file).expect("script wrote its args");
        assert!(!args.lines().any(|arg| arg == "--exclude-tools"), "the chief keeps the tools: {args}");
        assert!(args.lines().any(|arg| arg == "--append-system-prompt"), "chief instructions are passed: {args}");
        assert!(args.lines().any(|arg| arg == "You are the chief."), "the instruction text is passed: {args}");
        assert!(args.lines().any(|arg| arg == "--approve"), "chief trusts its own project permissions: {args}");
        let legacy_text = std::fs::read_to_string(&legacy_mcp_path).expect("global mcp config is readable");
        let legacy = Json::parse(&legacy_text).expect("global mcp config is JSON");
        let legacy_servers = legacy.get("mcpServers").and_then(Json::as_object).expect("servers object");
        assert!(legacy_servers.iter().any(|(name, _)| name == "z3l"), "other global servers survive");
        assert!(!legacy_servers.iter().any(|(name, _)| name == "orch"), "legacy shared orch entry is removed");
        let project_mcp_path = dir.join(".pi/mcp.json");
        let text = std::fs::read_to_string(&project_mcp_path).expect("project mcp config was written");
        let parsed = Json::parse(&text).expect("project mcp config is JSON");
        let orch = parsed.get("mcpServers").and_then(|value| value.get("orch")).expect("orch entry is installed");
        assert_eq!(orch.get("command").and_then(Json::as_str), Some("/usr/local/bin/orch"));
        let permissions_path = dir.join(".pi/extensions/pi-permission-system/config.json");
        let permissions_text = std::fs::read_to_string(&permissions_path).expect("permission config is written");
        let permissions = Json::parse(&permissions_text).expect("permission config is JSON");
        assert_eq!(
            permissions
                .get("permission")
                .and_then(|value| value.get("mcp"))
                .and_then(|value| value.get("orch"))
                .and_then(Json::as_str),
            Some("allow"),
            "the orch MCP server is allowed in the chief workdir"
        );
        drop(session);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn chief_and_assistant_tool_servers_stay_isolated_in_their_own_workdirs() {
        use std::os::unix::fs::PermissionsExt;
        let _script_guard = SCRIPT_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.subsec_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!("orch-pi-roles-{}-{unique}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let chief_dir = root.join("chief");
        let assistant_dir = root.join("assistant");
        let _ = std::fs::create_dir_all(&chief_dir);
        let _ = std::fs::create_dir_all(&assistant_dir);
        let global_mcp_path = root.join("global-mcp.json");
        assert!(std::fs::write(&global_mcp_path, r#"{"mcpServers":{"other":{"command":"x"}}}"#).is_ok());
        let script = root.join("fake-pi");
        let body = "#!/bin/sh\nIFS= read -r _ || exit 1\nprintf '%s\\n' '{\"id\":\"orch-1\",\"type\":\"response\",\"command\":\"get_state\",\"success\":true,\"data\":{\"sessionId\":\"sess-role\"}}'\n";
        assert!(std::fs::write(&script, body).is_ok());
        if let Ok(mut permissions) = std::fs::metadata(&script).map(|meta| meta.permissions()) {
            permissions.set_mode(0o755);
            let _ = std::fs::set_permissions(&script, permissions);
        }
        let backend = PiRpc::with_program(script.to_string_lossy().into_owned()).with_mcp_config_path(&global_mcp_path);
        let chief_server = ToolServer {
            name: "orch".to_owned(),
            command: PathBuf::from("/usr/local/bin/orch"),
            args: vec!["mcp".to_owned(), "--socket".to_owned(), "/tmp/chief.sock".to_owned()],
        };
        let assistant_server = ToolServer {
            name: "orch".to_owned(),
            command: PathBuf::from("/usr/local/bin/orch"),
            args: vec![
                "mcp".to_owned(),
                "--assistant".to_owned(),
                "--chief".to_owned(),
                "chief".to_owned(),
                "--socket".to_owned(),
                "/tmp/assistant.sock".to_owned(),
            ],
        };
        let chief_spec = LaunchSpec {
            key: StreamKey::new("chief").expect("valid key"),
            workdir: chief_dir.clone(),
            model: ModelChoice { provider: None, model: "m".to_owned() },
            resume: None,
            tool_server: Some(chief_server),
            instructions: None,
            permissions: PermissionRules::default(),
            permission_profile: PermissionProfile::Chief,
        };
        let chief_session = backend.launch(chief_spec, Arc::new(NoopSink)).expect("chief launches");
        let chief_path = chief_dir.join(".pi/mcp.json");
        let chief_before = std::fs::read_to_string(&chief_path).expect("chief project mcp exists");
        let assistant_spec = LaunchSpec {
            key: StreamKey::new("assistant").expect("valid key"),
            workdir: assistant_dir.clone(),
            model: ModelChoice { provider: None, model: "m".to_owned() },
            resume: None,
            tool_server: Some(assistant_server),
            instructions: None,
            permissions: PermissionRules::default(),
            permission_profile: PermissionProfile::Assistant,
        };
        let assistant_session = backend.launch(assistant_spec, Arc::new(NoopSink)).expect("assistant launches");
        let chief_after = std::fs::read_to_string(&chief_path).expect("chief project mcp still readable");
        assert_eq!(chief_before, chief_after, "launching the assistant leaves the chief config untouched");
        let chief_json = Json::parse(&chief_after).expect("chief mcp is JSON");
        let chief_args = chief_json
            .get("mcpServers")
            .and_then(|value| value.get("orch"))
            .and_then(|value| value.get("args"))
            .and_then(Json::as_array)
            .expect("chief orch args");
        assert!(chief_args.iter().any(|arg| arg.as_str() == Some("/tmp/chief.sock")), "chief keeps its socket");
        assert!(
            !chief_args.iter().any(|arg| arg.as_str() == Some("--assistant")),
            "chief never gets the assistant server"
        );
        let assistant_text = std::fs::read_to_string(assistant_dir.join(".pi/mcp.json")).expect("assistant mcp exists");
        let assistant_json = Json::parse(&assistant_text).expect("assistant mcp is JSON");
        let assistant_args = assistant_json
            .get("mcpServers")
            .and_then(|value| value.get("orch"))
            .and_then(|value| value.get("args"))
            .and_then(Json::as_array)
            .expect("assistant orch args");
        assert!(
            assistant_args.iter().any(|arg| arg.as_str() == Some("--assistant")),
            "assistant gets only its restricted server: {assistant_text}"
        );
        drop(assistant_session);
        drop(chief_session);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn legacy_global_mcp_cleanup_preserves_other_fields_and_never_touches_invalid_json() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.subsec_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("orch-pi-legacy-mcp-{}-{unique}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        let server = ToolServer {
            name: "orch".to_owned(),
            command: PathBuf::from("/usr/local/bin/orch"),
            args: vec!["mcp".to_owned()],
        };
        let path = dir.join("mcp.json");
        let original = r#"{"theme":"dark","mcpServers":{"z3l":{"command":"python3"},"orch":{"command":"/old/orch"}}}"#;
        assert!(std::fs::write(&path, original).is_ok());
        remove_legacy_tool_server(&server, &path).expect("legacy entry removed");
        let parsed = Json::parse(&std::fs::read_to_string(&path).expect("cleaned mcp readable")).expect("cleaned JSON");
        assert_eq!(parsed.get("theme").and_then(Json::as_str), Some("dark"), "root fields survive cleanup");
        let servers = parsed.get("mcpServers").and_then(Json::as_object).expect("servers survive");
        assert!(servers.iter().any(|(name, _)| name == "z3l"), "other servers survive cleanup");
        assert!(!servers.iter().any(|(name, _)| name == "orch"), "legacy orch entry is gone");
        let before = std::fs::read_to_string(&path).expect("cleaned file readable");
        remove_legacy_tool_server(&server, &path).expect("second cleanup is a no-op");
        assert_eq!(before, std::fs::read_to_string(&path).expect("no-op file readable"), "no-op keeps the file");
        let broken = dir.join("broken.json");
        assert!(std::fs::write(&broken, "not json").is_ok());
        let error = remove_legacy_tool_server(&server, &broken).err().map(|error| error.0).unwrap_or_default();
        assert!(error.contains("not valid JSON"), "malformed config is refused: {error}");
        assert_eq!(std::fs::read_to_string(&broken).unwrap_or_default(), "not json", "malformed config is untouched");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn new_session_sends_the_rpc_command_and_refreshes_the_session_token() {
        let mut harness = Harness::start();
        assert_eq!(harness.next_event(), AgentEvent::Started { detail: "pi rpc fixture".to_owned() });
        harness.session.new_session().expect("new_session succeeds");
        let written = written_lines(&harness.written);
        assert!(
            written.iter().any(|line| line.get("type").and_then(Json::as_str) == Some("new_session")),
            "pi received the new_session command: {written:?}"
        );
        assert_eq!(harness.session.session_token().as_deref(), Some("sess-new"));
        assert_eq!(harness.next_event(), AgentEvent::ThinkingLevelChanged { level: "low".to_owned() });
    }

    #[test]
    fn reasoning_thinking_deltas_and_final_thinking_blocks_become_bounded_events() {
        let harness = Harness::start();
        assert_eq!(harness.next_event(), AgentEvent::Started { detail: "pi rpc fixture".to_owned() });
        harness.feed(
            "{\"type\":\"message_update\",\"assistantMessageEvent\":{\"type\":\"thinking_delta\",\"delta\":\"step one \"}}\n",
        );
        assert_eq!(harness.next_event(), AgentEvent::Reasoning { text: "step one ".to_owned() });
        harness.feed(
            "{\"type\":\"message_update\",\"assistantMessageEvent\":{\"type\":\"thinking_delta\",\"delta\":\"step two\"}}\n",
        );
        assert_eq!(harness.next_event(), AgentEvent::Reasoning { text: "step two".to_owned() });
        // The final thinking block does not duplicate text already streamed as deltas.
        harness.feed(
            "{\"type\":\"message_end\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"thinking\",\"thinking\":\"step one step two\"},{\"type\":\"text\",\"text\":\"answer\"}],\"stopReason\":\"stop\"}}\n",
        );
        assert_eq!(harness.next_event(), AgentEvent::Message { text: "answer".to_owned() });

        // A thinking block with no streamed deltas still surfaces as a reasoning event.
        harness.feed(
            "{\"type\":\"message_end\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"thinking\",\"text\":\"final thought\"}],\"stopReason\":\"stop\"}}\n",
        );
        assert_eq!(harness.next_event(), AgentEvent::Reasoning { text: "final thought".to_owned() });

        // Oversized reasoning text is capped by the event limit.
        let huge = "x".repeat(REASONING_EVENT_CHAR_LIMIT + 500);
        harness.feed(&format!(
            "{{\"type\":\"message_update\",\"assistantMessageEvent\":{{\"type\":\"thinking_delta\",\"delta\":\"{huge}\"}}}}\n"
        ));
        match harness.next_event() {
            AgentEvent::Reasoning { text } => {
                assert_eq!(text.chars().count(), REASONING_EVENT_CHAR_LIMIT, "event text is bounded");
            }
            other => panic!("expected Reasoning, got {other:?}"),
        }
    }

    #[test]
    fn thinking_level_changed_records_update_state_and_emit_an_event() {
        let harness = Harness::start();
        assert_eq!(harness.next_event(), AgentEvent::Started { detail: "pi rpc fixture".to_owned() });
        harness.feed("{\"type\":\"thinking_level_changed\",\"level\":\"medium\"}\n");
        assert_eq!(harness.next_event(), AgentEvent::ThinkingLevelChanged { level: "medium".to_owned() });
        harness.feed("{\"type\":\"thinking_level_changed\",\"level\":\"\"}\n");
        harness.feed("{\"type\":\"thinking_level_changed\",\"level\":\"high\"}\n");
        assert_eq!(harness.next_event(), AgentEvent::ThinkingLevelChanged { level: "high".to_owned() });
    }

    #[test]
    fn usage_maps_pi_tokens_cost_and_context() {
        let usage = Json::parse(
            r#"{"input":1000,"output":2000,"cacheRead":9000,"cacheWrite":500,"totalTokens":12500,"cost":{"total":0.389}}"#,
        )
        .expect("usage parses");
        let parsed = parse_usage(&usage, Some(1_000_000), Some(true));
        assert_eq!(
            parsed,
            AgentUsage {
                input: 1_000,
                output: 2_000,
                cache_read: 9_000,
                cache_write: 500,
                total_tokens: 12_500,
                cost_micros: 389_000,
                context_window: Some(1_000_000),
                auto_compact: Some(true),
            }
        );
        assert_eq!(parse_cost_micros(Json::parse("1.000001").ok().as_ref()), 1_000_001);
        assert_eq!(parse_cost_micros(Json::parse("0").ok().as_ref()), 0);
    }

    #[test]
    fn an_image_tool_result_emits_the_path_from_its_call() {
        let harness = Harness::start();
        assert_eq!(harness.next_event(), AgentEvent::Started { detail: "pi rpc fixture".to_owned() });
        harness.feed(
            "{\"type\":\"tool_execution_start\",\"toolCallId\":\"call_9\",\"toolName\":\"read\",\"args\":{\"path\":\"shot.png\"}}\n",
        );
        assert_eq!(
            harness.next_event(),
            AgentEvent::ToolCall { name: "read".to_owned(), summary: "shot.png".to_owned() }
        );
        harness.feed(
            "{\"type\":\"tool_execution_end\",\"toolCallId\":\"call_9\",\"toolName\":\"read\",\"result\":{\"content\":[{\"type\":\"image\",\"data\":\"AAAA\",\"mimeType\":\"image/png\"}]},\"isError\":false}\n",
        );
        assert_eq!(
            harness.next_event(),
            AgentEvent::ToolResult { name: "read".to_owned(), ok: true, summary: "[image]".to_owned() }
        );
        match harness.next_event() {
            AgentEvent::Image { path } => {
                assert!(path.ends_with("shot.png"), "the path is resolved from the call args: {path}");
                assert!(!path.contains("AAAA"), "raw image data is never in the event: {path}");
            }
            other => panic!("expected Image, got {other:?}"),
        }
    }

    #[test]
    fn catalog_response_names_providers_and_models() {
        let text = r#"{"id":"orch-models","type":"response","command":"get_available_models","success":true,"data":{"models":[{"id":"m1","provider":"p2"},{"id":"m2","provider":"p1"},{"id":"m1","provider":"p2"}]}}"#;
        let record = Json::parse(text).expect("fixture parses");
        let catalog = parse_catalog_response(&record).expect("catalog parses");
        assert_eq!(catalog.providers, vec!["p1".to_owned(), "p2".to_owned()]);
        assert_eq!(
            catalog.models,
            vec![
                ModelChoice { provider: Some("p1".to_owned()), model: "m2".to_owned() },
                ModelChoice { provider: Some("p2".to_owned()), model: "m1".to_owned() },
            ]
        );
        let failed = Json::parse(
            r#"{"id":"orch-models","type":"response","command":"get_available_models","success":false,"error":"no models"}"#,
        )
        .expect("failure response parses");
        let error = parse_catalog_response(&failed).err().map(|error| error.0).unwrap_or_default();
        assert!(error.contains("no models"), "backend reason is surfaced: {error}");
    }

    #[test]
    fn pi_rpc_reports_the_catalog_from_a_child_process() {
        use std::os::unix::fs::PermissionsExt;
        let _script_guard = SCRIPT_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.subsec_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("orch-pi-catalog-{}-{unique}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let script = dir.join("fake-pi");
        let body = "#!/bin/sh\nprintf '%s\\n' '{\"id\":\"orch-models\",\"type\":\"response\",\"command\":\"get_available_models\",\"success\":true,\"data\":{\"models\":[{\"id\":\"m1\",\"provider\":\"acme\"}]}}'\n";
        assert!(std::fs::write(&script, body).is_ok());
        if let Ok(mut permissions) = std::fs::metadata(&script).map(|meta| meta.permissions()) {
            permissions.set_mode(0o755);
            let _ = std::fs::set_permissions(&script, permissions);
        }
        let backend = PiRpc::with_program(script.to_string_lossy().into_owned());
        let catalog = backend.available_models(&dir).expect("catalog is reported");
        assert_eq!(catalog.providers, vec!["acme".to_owned()]);
        assert_eq!(catalog.models, vec![ModelChoice { provider: Some("acme".to_owned()), model: "m1".to_owned() }]);
        let _ = std::fs::remove_file(&script);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn launch_passes_a_resume_token_as_the_session_id_and_reports_the_session_token() {
        use std::os::unix::fs::PermissionsExt;
        let _script_guard = SCRIPT_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.subsec_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("orch-pi-launch-{}-{unique}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        let args_file = dir.join("args.txt");
        let script = dir.join("fake-pi");
        let body = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nIFS= read -r _ || exit 1\nprintf '%s\\n' '{{\"id\":\"orch-1\",\"type\":\"response\",\"command\":\"get_state\",\"success\":true,\"data\":{{\"sessionId\":\"sess-42\"}}}}'\n",
            args_file.display()
        );
        assert!(std::fs::write(&script, body).is_ok());
        if let Ok(mut permissions) = std::fs::metadata(&script).map(|meta| meta.permissions()) {
            permissions.set_mode(0o755);
            let _ = std::fs::set_permissions(&script, permissions);
        }
        let backend = PiRpc::with_program(script.to_string_lossy().into_owned());
        assert!(backend.supports_resume());
        let spec = LaunchSpec {
            key: StreamKey::new("dev").expect("valid key"),
            workdir: dir.clone(),
            model: ModelChoice { provider: Some("p".to_owned()), model: "m".to_owned() },
            resume: Some("sess-42".to_owned()),
            tool_server: None,
            instructions: None,
            permissions: PermissionRules::default(),
            permission_profile: PermissionProfile::Standard,
        };
        let mut session = backend.launch(spec, Arc::new(NoopSink)).expect("script launches");
        let args = std::fs::read_to_string(&args_file).expect("script wrote its args");
        assert!(args.lines().any(|arg| arg == "--session-id"), "resume launches with --session-id: {args}");
        assert!(args.lines().any(|arg| arg == "sess-42"), "the saved session id is passed: {args}");
        assert!(args.lines().any(|arg| arg == "--exclude-tools"), "ordinary streams exclude orch MCP tools: {args}");
        assert!(args.lines().any(|arg| arg == "mcp__orch__*"), "the exclusion names the orch tool namespace: {args}");
        assert!(!args.lines().any(|arg| arg == "--approve"), "ordinary streams do not trust project config: {args}");
        assert!(
            !dir.join(".pi/extensions/pi-permission-system/config.json").exists(),
            "ordinary streams get no permission override"
        );
        assert_eq!(session.session_token().as_deref(), Some("sess-42"));
        let _ = session.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn launching_a_missing_program_is_a_named_backend_error() {
        let backend = PiRpc::with_program("orch-no-such-program-for-test");
        let spec = LaunchSpec {
            key: StreamKey::new("dev").expect("valid key"),
            workdir: std::env::temp_dir(),
            model: ModelChoice { provider: None, model: "m".to_owned() },
            resume: None,
            tool_server: None,
            instructions: None,
            permissions: PermissionRules::default(),
            permission_profile: PermissionProfile::Standard,
        };
        let error = backend.launch(spec, Arc::new(NoopSink)).err().map(|error| error.0).unwrap_or_default();
        assert!(error.contains("orch-no-such-program-for-test"), "error names the program: {error}");
        assert!(error.contains("--mode rpc"), "error names the launch: {error}");
    }

    #[test]
    fn assistant_profile_allows_project_reads_but_confines_writes_to_its_workdir() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.subsec_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("orch-pi-assistant-{}-{unique}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        let server = ToolServer {
            name: "orch".to_owned(),
            command: PathBuf::from("/usr/local/bin/orch"),
            args: vec!["mcp".to_owned(), "--assistant".to_owned()],
        };
        install_tool_permissions(&server, &dir, &PermissionRules::default(), PermissionProfile::Assistant)
            .expect("assistant permission config is updated");
        let path = dir.join(".pi/extensions/pi-permission-system/config.json");
        let parsed = Json::parse(&std::fs::read_to_string(path).expect("config readable")).expect("config is JSON");
        let permission = parsed.get("permission").expect("permission exists");
        assert_eq!(
            permission.get("path").and_then(|value| value.get("*")).and_then(Json::as_str),
            Some("allow"),
            "the assistant may read the project"
        );
        assert_eq!(
            permission.get("external_directory").and_then(|value| value.get("*")).and_then(Json::as_str),
            Some("allow"),
            "the assistant may reach the project outside its workdir"
        );
        for tool in ["write", "edit"] {
            let rules = permission.get(tool).expect("write/edit rules exist");
            assert_eq!(rules.get("*").and_then(Json::as_str), Some("deny"), "{tool} is denied by default");
            let allow_pattern = format!("{}/**", dir.to_string_lossy());
            assert_eq!(
                rules.get(&allow_pattern).and_then(Json::as_str),
                Some("allow"),
                "{tool} is allowed inside the assistant workdir"
            );
        }
        assert_eq!(
            permission.get("bash").and_then(|value| value.get("*")).and_then(Json::as_str),
            Some("allow"),
            "the assistant may run examples"
        );
        assert_eq!(
            permission.get("mcp").and_then(|value| value.get("orch")).and_then(Json::as_str),
            Some("allow"),
            "the assistant's restricted MCP server is allowed"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
