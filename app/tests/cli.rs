use std::error::Error;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use orch_core::json::Json;
use orch_core::{AgentEvent, ModelChoice, PermissionAnswer, PermissionRequest, StreamKey};
use orch_supervisor::fake::{FakeBackend, FakeCall};
use orch_supervisor::{
    AgentBackend, AgentSession, BackendError, EventSink, LaunchSpec, SendCommand, SocketServer, StreamSpec, Supervisor,
    SupervisorConfig, WorkspaceConfig,
};

type TestResult = Result<(), Box<dyn Error>>;

static NEXT: AtomicU64 = AtomicU64::new(0);

struct TempSocket {
    dir: PathBuf,
    path: PathBuf,
}

impl TempSocket {
    fn new(name: &str) -> Result<Self, Box<dyn Error>> {
        for workdir in ["/tmp/dev", "/tmp/qa", "/tmp/chief"] {
            std::fs::create_dir_all(workdir)?;
        }
        let unique = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("orch-cli-{name}-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("orch.sock");
        Ok(Self { dir, path })
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn dir(&self) -> &Path {
        &self.dir
    }
}

impl Drop for TempSocket {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

struct EchoBackend;

struct EchoSession {
    events: Arc<dyn EventSink>,
}

impl AgentBackend for EchoBackend {
    fn name(&self) -> &'static str {
        "echo"
    }

    fn launch(&self, spec: LaunchSpec, events: Arc<dyn EventSink>) -> Result<Box<dyn AgentSession>, BackendError> {
        events.emit(AgentEvent::Started { detail: format!("echo session for `{}`", spec.key) });
        Ok(Box::new(EchoSession { events }))
    }
}

impl AgentSession for EchoSession {
    fn prompt(&mut self, text: String) -> Result<(), BackendError> {
        self.events.emit(AgentEvent::Message { text: format!("echo: {text}") });
        self.events.emit(AgentEvent::TurnEnded);
        Ok(())
    }

    fn steer(&mut self, _text: String) -> Result<(), BackendError> {
        Ok(())
    }

    fn abort(&mut self) -> Result<(), BackendError> {
        Ok(())
    }

    fn set_model(&mut self, _model: ModelChoice) -> Result<(), BackendError> {
        Ok(())
    }

    fn answer_permission(&mut self, _answer: PermissionAnswer) -> Result<(), BackendError> {
        Ok(())
    }

    fn shutdown(&mut self) -> Result<(), BackendError> {
        Ok(())
    }
}

fn key(name: &str) -> Result<StreamKey, Box<dyn Error>> {
    Ok(StreamKey::new(name)?)
}

fn wait_started(supervisor: &Supervisor, stream: &StreamKey) -> Result<(), Box<dyn Error>> {
    for _ in 0..400 {
        if supervisor
            .recent_events(stream, None)?
            .iter()
            .any(|logged| matches!(logged.event, AgentEvent::Started { .. }))
        {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Err(std::io::Error::other(format!("timed out waiting for `{stream}` to start")).into())
}

fn run_orch(args: &[&str]) -> Result<Output, Box<dyn Error>> {
    Ok(Command::new(env!("CARGO_BIN_EXE_orch")).args(args).output()?)
}

#[test]
fn status_prints_each_streams_status_and_model() -> TestResult {
    let temp = TempSocket::new("status")?;
    let supervisor = Arc::new(Supervisor::new()?);
    let (backend, _control) = FakeBackend::new();
    supervisor.register(Box::new(EchoBackend))?;
    supervisor.register(Box::new(backend))?;
    let dev = key("dev")?;
    let qa = key("qa")?;
    supervisor.add_stream(StreamSpec::new(
        dev.clone(),
        "/tmp/dev",
        "fake",
        ModelChoice { provider: Some("p".to_owned()), model: "m1".to_owned() },
    ))?;
    supervisor.add_stream(StreamSpec::new(
        qa.clone(),
        "/tmp/qa",
        "fake",
        ModelChoice { provider: Some("p".to_owned()), model: "m2".to_owned() },
    ))?;
    wait_started(&supervisor, &dev)?;
    wait_started(&supervisor, &qa)?;
    let server = SocketServer::start(temp.path(), Arc::clone(&supervisor))?;

    let output = run_orch(&["status", "--socket", &server.path().to_string_lossy()])?;
    assert!(output.status.success(), "status failed: {}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8(output.stdout)?;
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 2, "one line per stream: {stdout}");
    assert!(lines.first().is_some_and(|line| line.contains("dev") && line.contains("idle") && line.contains("p/m1")));
    assert!(lines.get(1).is_some_and(|line| line.contains("qa") && line.contains("idle") && line.contains("p/m2")));
    Ok(())
}

#[test]
fn status_without_a_supervisor_says_to_run_orch_serve() -> TestResult {
    let temp = TempSocket::new("missing")?;
    let output = run_orch(&["status", "--socket", &temp.path().to_string_lossy()])?;
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr)?;
    assert!(stderr.contains("no supervisor is listening"), "got `{stderr}`");
    assert!(stderr.contains("orch serve"), "got `{stderr}`");
    Ok(())
}

#[test]
fn prompt_prints_the_streams_events_in_order_from_another_process() -> TestResult {
    let temp = TempSocket::new("prompt")?;
    let supervisor = Arc::new(Supervisor::new()?);
    supervisor.register(Box::new(EchoBackend))?;
    let dev = key("dev")?;
    supervisor.add_stream(StreamSpec::new(
        dev.clone(),
        "/tmp/dev",
        "echo",
        ModelChoice { provider: Some("p".to_owned()), model: "m1".to_owned() },
    ))?;
    wait_started(&supervisor, &dev)?;
    let server = SocketServer::start(temp.path(), Arc::clone(&supervisor))?;

    let output = run_orch(&["prompt", "--socket", &server.path().to_string_lossy(), "dev", "hello world"])?;
    assert!(output.status.success(), "prompt failed: {}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8(output.stdout)?;
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        lines,
        vec!["dev: prompt from person: hello world", "dev: message: echo: hello world", "dev: turn ended",],
        "the prompt and the stream's events print in order"
    );
    Ok(())
}

#[test]
fn prompt_for_an_unknown_stream_is_a_named_error() -> TestResult {
    let temp = TempSocket::new("ghost")?;
    let supervisor = Arc::new(Supervisor::new()?);
    let (backend, _control) = FakeBackend::new();
    supervisor.register(Box::new(backend))?;
    let dev = key("dev")?;
    supervisor.add_stream(StreamSpec::new(
        dev.clone(),
        "/tmp/dev",
        "fake",
        ModelChoice { provider: None, model: "m1".to_owned() },
    ))?;
    wait_started(&supervisor, &dev)?;
    let server = SocketServer::start(temp.path(), Arc::clone(&supervisor))?;
    let output = run_orch(&["prompt", "--socket", &server.path().to_string_lossy(), "ghost", "hi"])?;
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr)?;
    assert!(stderr.contains("ghost") && stderr.contains("not registered"), "got `{stderr}`");
    Ok(())
}

#[test]
fn serve_refuses_a_missing_config_or_an_unknown_backend_with_a_sentence() -> TestResult {
    let temp = TempSocket::new("serve")?;
    let missing_config = temp.dir().join("missing.json");
    let output = run_orch(&[
        "serve",
        "--config",
        &missing_config.to_string_lossy(),
        "--socket",
        &temp.path().to_string_lossy(),
    ])?;
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr)?;
    assert!(stderr.contains("cannot read config"), "got `{stderr}`");

    let config_path = temp.dir().join("orch.json");
    std::fs::write(
        &config_path,
        r#"{ "streams": [ { "key": "dev", "workdir": "/tmp/dev", "backend": "no-such-backend", "model": { "model": "m1" } } ] }"#,
    )?;
    let output =
        run_orch(&["serve", "--config", &config_path.to_string_lossy(), "--socket", &temp.path().to_string_lossy()])?;
    assert!(!output.status.success());
    let stderr = String::from_utf8(output.stderr)?;
    assert!(stderr.contains("no-such-backend"), "got `{stderr}`");
    Ok(())
}

#[test]
fn permissions_and_answer_cli_round_trip() -> TestResult {
    let temp = TempSocket::new("permissions")?;
    let journal_path = temp.dir().join(".orch/journal.jsonl");
    let config = SupervisorConfig { journal: Some(journal_path.clone()), ..SupervisorConfig::default() };
    let supervisor = Arc::new(Supervisor::with_config(config)?);
    let (backend, control) = FakeBackend::new();
    supervisor.register(Box::new(backend))?;
    let dev = key("dev")?;
    let qa = key("qa")?;
    supervisor.add_stream(StreamSpec::new(
        dev.clone(),
        "/tmp/dev",
        "fake",
        ModelChoice { provider: Some("p".to_owned()), model: "m1".to_owned() },
    ))?;
    supervisor.add_stream(StreamSpec::new(
        qa.clone(),
        "/tmp/qa",
        "fake",
        ModelChoice { provider: Some("p".to_owned()), model: "m2".to_owned() },
    ))?;
    wait_started(&supervisor, &dev)?;
    wait_started(&supervisor, &qa)?;
    supervisor.send(&dev, SendCommand::Prompt("work".to_owned()))?;
    supervisor.send(&qa, SendCommand::Prompt("check".to_owned()))?;
    assert!(control.emit(
        &dev,
        AgentEvent::Permission(PermissionRequest {
            id: "r1".to_owned(),
            title: "Run a command?".to_owned(),
            detail: "cargo test".to_owned(),
            options: vec!["Allow once".to_owned(), "Deny".to_owned()],
        })
    ));
    assert!(control.emit(
        &qa,
        AgentEvent::Permission(PermissionRequest {
            id: "r2".to_owned(),
            title: "Clear?".to_owned(),
            detail: String::new(),
            options: vec!["Yes".to_owned(), "No".to_owned()],
        })
    ));
    for _ in 0..400 {
        if supervisor.open_permissions()?.len() == 2 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(supervisor.open_permissions()?.len(), 2);
    let server = SocketServer::start(temp.path(), Arc::clone(&supervisor))?;
    let socket = server.path().to_string_lossy().into_owned();

    let listed = run_orch(&["permissions", "--socket", &socket])?;
    assert!(listed.status.success(), "permissions failed: {}", String::from_utf8_lossy(&listed.stderr));
    let stdout = String::from_utf8(listed.stdout)?;
    assert!(stdout.contains("dev") && stdout.contains("r1") && stdout.contains("Run a command?"));
    assert!(stdout.contains("qa") && stdout.contains("r2") && stdout.contains("Clear?"));

    let answered = run_orch(&["answer", "--socket", &socket, "dev", "r1", "Allow once"])?;
    assert!(answered.status.success(), "answer failed: {}", String::from_utf8_lossy(&answered.stderr));
    let journal_text = std::fs::read_to_string(&journal_path)?;
    let records: Vec<&str> = journal_text.lines().collect();
    assert_eq!(records.len(), 1);
    let record = Json::parse(records.first().copied().unwrap_or_default())?;
    assert_eq!(record.get("stream").and_then(Json::as_str), Some("dev"));
    assert_eq!(record.get("answered_by").and_then(Json::as_str), Some("person"));

    let stale = run_orch(&["answer", "--socket", &socket, "dev", "r1", "Allow once"])?;
    assert!(!stale.status.success());
    let stderr = String::from_utf8(stale.stderr)?;
    assert!(stderr.contains("stale") && stderr.contains("already answered"), "got `{stderr}`");

    let invented = run_orch(&["answer", "--socket", &socket, "qa", "r2", "Always"])?;
    assert!(!invented.status.success());
    let stderr = String::from_utf8(invented.stderr)?;
    assert!(stderr.contains("Always"), "got `{stderr}`");

    let remaining = run_orch(&["permissions", "--socket", &socket])?;
    assert!(remaining.status.success());
    let stdout = String::from_utf8(remaining.stdout)?;
    assert!(stdout.contains("r2") && !stdout.contains("r1"), "only qa's request remains: {stdout}");
    Ok(())
}

struct ModelEchoBackend;

struct ModelEchoSession {
    events: Arc<dyn EventSink>,
    model: ModelChoice,
}

impl AgentBackend for ModelEchoBackend {
    fn name(&self) -> &'static str {
        "model-echo"
    }

    fn available_models(&self, _workdir: &Path) -> Result<orch_supervisor::ModelCatalog, BackendError> {
        Ok(orch_supervisor::ModelCatalog {
            providers: vec!["p".to_owned(), "q".to_owned()],
            models: vec![
                ModelChoice { provider: Some("p".to_owned()), model: "m1".to_owned() },
                ModelChoice { provider: Some("q".to_owned()), model: "m2".to_owned() },
            ],
        })
    }

    fn launch(&self, spec: LaunchSpec, events: Arc<dyn EventSink>) -> Result<Box<dyn AgentSession>, BackendError> {
        events.emit(AgentEvent::Started { detail: format!("model echo for `{}`", spec.key) });
        Ok(Box::new(ModelEchoSession { events, model: spec.model }))
    }
}

impl AgentSession for ModelEchoSession {
    fn prompt(&mut self, text: String) -> Result<(), BackendError> {
        let model = match &self.model.provider {
            Some(provider) => format!("{provider}/{}", self.model.model),
            None => self.model.model.clone(),
        };
        self.events.emit(AgentEvent::Message { text: format!("{text} on {model}") });
        self.events.emit(AgentEvent::TurnEnded);
        Ok(())
    }

    fn steer(&mut self, _text: String) -> Result<(), BackendError> {
        Ok(())
    }

    fn abort(&mut self) -> Result<(), BackendError> {
        Ok(())
    }

    fn set_model(&mut self, model: ModelChoice) -> Result<(), BackendError> {
        if model.model == "missing" {
            return Err(BackendError::new("Model not found: missing"));
        }
        self.model = model;
        Ok(())
    }

    fn new_session(&mut self) -> Result<(), BackendError> {
        Ok(())
    }

    fn answer_permission(&mut self, _answer: PermissionAnswer) -> Result<(), BackendError> {
        Ok(())
    }

    fn shutdown(&mut self) -> Result<(), BackendError> {
        Ok(())
    }
}

#[test]
fn models_and_model_cli_list_and_switch_the_profile_for_the_next_turn() -> TestResult {
    let temp = TempSocket::new("models-cli")?;
    let supervisor = Arc::new(Supervisor::new()?);
    supervisor.register(Box::new(ModelEchoBackend))?;
    let dev = key("dev")?;
    supervisor.add_stream(StreamSpec::new(
        dev.clone(),
        "/tmp/dev",
        "model-echo",
        ModelChoice { provider: Some("p".to_owned()), model: "m1".to_owned() },
    ))?;
    wait_started(&supervisor, &dev)?;
    let server = SocketServer::start(temp.path(), Arc::clone(&supervisor))?;
    let socket = server.path().to_string_lossy().into_owned();

    let listed = run_orch(&["models", "--socket", &socket, "dev"])?;
    assert!(listed.status.success(), "models failed: {}", String::from_utf8_lossy(&listed.stderr));
    let stdout = String::from_utf8(listed.stdout)?;
    assert!(stdout.contains("p/q") || (stdout.contains("p") && stdout.contains("q")), "got `{stdout}`");
    assert!(stdout.contains("p/m1") && stdout.contains("q/m2"), "got `{stdout}`");

    let switched = run_orch(&["model", "--socket", &socket, "dev", "m2", "--provider", "q"])?;
    assert!(switched.status.success(), "model failed: {}", String::from_utf8_lossy(&switched.stderr));
    let prompt = run_orch(&["prompt", "--socket", &socket, "dev", "hello"])?;
    assert!(prompt.status.success(), "prompt failed: {}", String::from_utf8_lossy(&prompt.stderr));
    let stdout = String::from_utf8(prompt.stdout)?;
    assert!(stdout.contains("hello on q/m2"), "the next turn uses the switched model: {stdout}");

    let refused = run_orch(&["model", "--socket", &socket, "dev", "missing", "--provider", "q"])?;
    assert!(!refused.status.success());
    let stderr = String::from_utf8(refused.stderr)?;
    assert!(stderr.contains("Model not found: missing"), "got `{stderr}`");
    assert_eq!(supervisor.stream(&dev)?.model, ModelChoice { provider: Some("q".to_owned()), model: "m2".to_owned() });

    let reset = run_orch(&["new-session", "--socket", &socket, "dev"])?;
    assert!(reset.status.success(), "new-session failed: {}", String::from_utf8_lossy(&reset.stderr));
    assert!(String::from_utf8(reset.stdout)?.contains("started a new session in `dev`"));
    Ok(())
}

fn send_mcp_line(
    stdin: &mut impl Write,
    stdout: &mut BufReader<impl std::io::Read>,
    request: &Json,
) -> Result<Json, Box<dyn Error>> {
    let mut line = request.to_json_string();
    line.push('\n');
    stdin.write_all(line.as_bytes())?;
    stdin.flush()?;
    let mut response = String::new();
    stdout.read_line(&mut response)?;
    Ok(Json::parse(&response)?)
}

fn mcp_tool(
    stdin: &mut impl Write,
    stdout: &mut BufReader<impl std::io::Read>,
    name: &str,
    arguments: Json,
) -> Result<(String, bool), Box<dyn Error>> {
    let response = send_mcp_line(
        stdin,
        stdout,
        &Json::object(vec![
            ("jsonrpc", Json::string("2.0")),
            ("id", Json::string("c1")),
            ("method", Json::string("tools/call")),
            ("params", Json::object(vec![("name", Json::string(name)), ("arguments", arguments)])),
        ]),
    )?;
    let result = response.get("result").ok_or_else(|| format!("tool call failed: {response:?}"))?;
    let is_error = result.get("isError").and_then(Json::as_bool).unwrap_or(false);
    let text = result
        .get("content")
        .and_then(Json::as_array)
        .and_then(|items| items.first())
        .and_then(|item| item.get("text"))
        .and_then(Json::as_str)
        .unwrap_or_default()
        .to_owned();
    Ok((text, is_error))
}

#[test]
fn the_mcp_binary_serves_a_scripted_chief_that_uses_only_the_socket() -> TestResult {
    let temp = TempSocket::new("mcp")?;
    let journal_path = temp.dir().join(".orch/journal.jsonl");
    let config = SupervisorConfig { journal: Some(journal_path.clone()), ..SupervisorConfig::default() };
    let supervisor = Arc::new(Supervisor::with_config(config)?);
    let (backend, control) = FakeBackend::new();
    supervisor.register_backend("fake", Box::new(backend))?;
    let dev = key("dev")?;
    supervisor.add_stream(StreamSpec::new(
        dev.clone(),
        "/tmp/dev",
        "fake",
        ModelChoice { provider: Some("p".to_owned()), model: "m1".to_owned() },
    ))?;
    wait_started(&supervisor, &dev)?;
    let server = SocketServer::start(temp.path(), Arc::clone(&supervisor))?;

    let mut child = Command::new(env!("CARGO_BIN_EXE_orch"))
        .args(["mcp", "--socket", &server.path().to_string_lossy()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdin = child.stdin.take().ok_or("orch mcp started without stdin")?;
    let mut stdout = BufReader::new(child.stdout.take().ok_or("orch mcp started without stdout")?);
    let initialized = send_mcp_line(
        &mut stdin,
        &mut stdout,
        &Json::object(vec![
            ("jsonrpc", Json::string("2.0")),
            ("id", Json::string("i1")),
            ("method", Json::string("initialize")),
            ("params", Json::object(vec![("protocolVersion", Json::string("2024-11-05"))])),
        ]),
    )?;
    assert!(initialized.get("result").is_some(), "initialize answers: {initialized:?}");

    let (board_text, is_error) = mcp_tool(&mut stdin, &mut stdout, "list_streams", Json::object(Vec::new()))?;
    assert!(!is_error, "list_streams succeeds: {board_text}");
    let board = Json::parse(&board_text)?;
    let streams = board.get("streams").and_then(Json::as_array).ok_or("missing streams")?;
    let dev_view = streams.first().ok_or("missing dev stream")?;
    let explanation = format!(
        "{} is {} on {}",
        dev_view.get("key").and_then(Json::as_str).unwrap_or("?"),
        dev_view.get("status").and_then(Json::as_str).unwrap_or("?"),
        dev_view.get("model").and_then(|model| model.get("provider")).and_then(Json::as_str).unwrap_or("?"),
    );
    assert_eq!(explanation, "dev is idle on p", "the scripted chief explains the board");

    let (status_text, is_error) =
        mcp_tool(&mut stdin, &mut stdout, "get_stream_status", Json::object(vec![("stream", Json::string("dev"))]))?;
    assert!(!is_error, "get_stream_status succeeds: {status_text}");
    assert_eq!(Json::parse(&status_text)?.get("status").and_then(Json::as_str), Some("idle"));

    let (refused, is_error) = mcp_tool(
        &mut stdin,
        &mut stdout,
        "send_prompt",
        Json::object(vec![
            ("stream", Json::string("dev")),
            ("text", Json::string("hello")),
            ("confirmed", Json::Bool(false)),
        ]),
    )?;
    assert!(is_error && refused.contains("confirmation"), "unconfirmed prompt is refused: {refused}");
    assert!(control.calls(&dev).is_empty());
    assert!(!journal_path.exists(), "a refusal writes no journal record");
    let (sent, is_error) = mcp_tool(
        &mut stdin,
        &mut stdout,
        "send_prompt",
        Json::object(vec![
            ("stream", Json::string("dev")),
            ("text", Json::string("hello")),
            ("confirmed", Json::Bool(true)),
        ]),
    )?;
    assert!(!is_error, "confirmed prompt passes: {sent}");
    assert_eq!(control.calls(&dev), vec![FakeCall::Prompt("hello".to_owned())]);
    let journal = std::fs::read_to_string(&journal_path)?;
    let records: Vec<&str> = journal.lines().collect();
    assert_eq!(records.len(), 1);
    let record = Json::parse(records.first().copied().unwrap_or_default())?;
    assert_eq!(record.get("sent_by").and_then(Json::as_str), Some("chief-agent"));

    let request = PermissionRequest {
        id: "r1".to_owned(),
        title: "Run a command?".to_owned(),
        detail: "cargo test".to_owned(),
        options: vec!["Allow once".to_owned(), "Deny".to_owned()],
    };
    assert!(control.emit(&dev, AgentEvent::Permission(request)));
    for _ in 0..400 {
        if supervisor.open_permissions()?.len() == 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(supervisor.open_permissions()?.len(), 1);
    let (refused, is_error) = mcp_tool(
        &mut stdin,
        &mut stdout,
        "answer_permission",
        Json::object(vec![
            ("stream", Json::string("dev")),
            ("request_id", Json::string("r1")),
            ("choice", Json::string("Allow once")),
        ]),
    )?;
    assert!(is_error && refused.contains("confirmation"), "unconfirmed answer is refused: {refused}");
    assert_eq!(supervisor.open_permissions()?.len(), 1);
    let (answered, is_error) = mcp_tool(
        &mut stdin,
        &mut stdout,
        "answer_permission",
        Json::object(vec![
            ("stream", Json::string("dev")),
            ("request_id", Json::string("r1")),
            ("choice", Json::string("Allow once")),
            ("confirmed", Json::Bool(true)),
        ]),
    )?;
    assert!(!is_error, "confirmed answer passes: {answered}");
    assert_eq!(supervisor.open_permissions()?.len(), 0);
    assert_eq!(
        control.calls(&dev).last(),
        Some(&FakeCall::Answer(PermissionAnswer { request_id: "r1".to_owned(), choice: "Allow once".to_owned() }))
    );
    let journal = std::fs::read_to_string(&journal_path)?;
    let records: Vec<&str> = journal.lines().collect();
    assert_eq!(records.len(), 2);
    let answer_record = Json::parse(records.get(1).copied().unwrap_or_default())?;
    assert_eq!(answer_record.get("type").and_then(Json::as_str), Some("permission_answer"));
    assert_eq!(answer_record.get("answered_by").and_then(Json::as_str), Some("chief-agent"));

    drop(stdin);
    let status = child.wait()?;
    assert!(status.success(), "the MCP server exits cleanly when stdin closes");
    Ok(())
}

fn run_orch_in(dir: &Path, args: &[&str]) -> Result<Output, Box<dyn Error>> {
    Ok(Command::new(env!("CARGO_BIN_EXE_orch")).current_dir(dir).args(args).output()?)
}

fn run_orch_with_input(dir: &Path, args: &[&str], input: &str) -> Result<Output, Box<dyn Error>> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_orch"))
        .current_dir(dir)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(input.as_bytes())?;
        stdin.flush()?;
    }
    Ok(child.wait_with_output()?)
}

fn run_git(dir: &Path, args: &[&str]) -> Result<(), Box<dyn Error>> {
    let output = Command::new("git").current_dir(dir).args(args).output()?;
    if !output.status.success() {
        return Err(
            std::io::Error::other(format!("git {args:?} failed: {}", String::from_utf8_lossy(&output.stderr))).into()
        );
    }
    Ok(())
}

#[test]
fn init_writes_config_from_git_worktrees_and_prompts_for_provider_and_model() -> TestResult {
    let temp = TempSocket::new("init-git")?;
    let repo = temp.dir();
    run_git(repo, &["init", "-q"])?;
    run_git(repo, &["symbolic-ref", "HEAD", "refs/heads/dev"])?;
    run_git(
        repo,
        &[
            "-c",
            "user.name=Orch",
            "-c",
            "user.email=orch@example.invalid",
            "commit",
            "--allow-empty",
            "-q",
            "-m",
            "init",
        ],
    )?;
    let linked = repo.join("linked");
    run_git(repo, &["worktree", "add", "-q", "-b", "feature/one", &linked.to_string_lossy(), "HEAD"])?;
    let config_path = repo.join("orch.json");

    let output =
        run_orch_with_input(repo, &["init", "--config", &config_path.to_string_lossy()], "test-provider\nm1\n")?;
    assert!(output.status.success(), "init failed: {}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8(output.stdout)?;
    assert!(stdout.contains("Provider") && stdout.contains("Model"), "init prompts for provider/model: {stdout}");
    assert!(stdout.contains("wrote 3 stream(s)"), "init reports both worktrees plus the chief: {stdout}");

    let config = WorkspaceConfig::load(&config_path)?;
    assert_eq!(config.streams.len(), 3, "two worktrees plus the chief stream");
    assert_eq!(config.chief, Some(key("chief")?));
    let dev = config.streams.iter().find(|spec| spec.key.as_str() == "dev").ok_or("missing dev stream")?;
    let feature =
        config.streams.iter().find(|spec| spec.key.as_str() == "feature-one").ok_or("missing feature-one stream")?;
    let chief = config.streams.iter().find(|spec| spec.key.as_str() == "chief").ok_or("missing chief stream")?;
    assert_eq!(dev.workdir, std::fs::canonicalize(repo)?);
    assert_eq!(dev.label.as_deref(), Some("dev"));
    assert_eq!(feature.workdir, std::fs::canonicalize(&linked)?);
    assert_eq!(feature.label.as_deref(), Some("feature/one"));
    assert_eq!(chief.label, None, "the chief row has no default label");
    assert_eq!(chief.workdir, std::fs::canonicalize(repo.join(".orch/chief"))?);
    for spec in &config.streams {
        assert_eq!(spec.backend, "pi");
        assert_eq!(spec.model, ModelChoice { provider: Some("test-provider".to_owned()), model: "m1".to_owned() });
    }

    let refused =
        run_orch_in(repo, &["init", "--config", &config_path.to_string_lossy(), "--provider", "p", "--model", "m2"])?;
    assert!(!refused.status.success());
    let stderr = String::from_utf8(refused.stderr)?;
    assert!(stderr.contains("already exists") && stderr.contains("--force"), "got `{stderr}`");

    let forced = run_orch_in(
        repo,
        &["init", "--config", &config_path.to_string_lossy(), "--force", "--provider", "p", "--model", "m2"],
    )?;
    assert!(forced.status.success(), "forced init failed: {}", String::from_utf8_lossy(&forced.stderr));
    let config = WorkspaceConfig::load(&config_path)?;
    assert_eq!(
        config.streams.first().map(|spec| spec.model.clone()),
        Some(ModelChoice { provider: Some("p".to_owned()), model: "m2".to_owned() })
    );
    Ok(())
}

#[test]
fn init_workdir_flag_skips_git_and_works_outside_a_repository() -> TestResult {
    let temp = TempSocket::new("init-workdir")?;
    let root = temp.dir();
    let first = root.join("first-tree");
    let second = root.join("second");
    std::fs::create_dir_all(&first)?;
    std::fs::create_dir_all(&second)?;
    let config_path = root.join("orch.json");
    let first_arg = format!("dev={}", first.display());
    let output = run_orch_in(
        root,
        &[
            "init",
            "--config",
            &config_path.to_string_lossy(),
            "--provider",
            "p",
            "--model",
            "m1",
            "--workdir",
            &first_arg,
            "--workdir",
            &second.to_string_lossy(),
        ],
    )?;
    assert!(output.status.success(), "init --workdir failed: {}", String::from_utf8_lossy(&output.stderr));
    let config = WorkspaceConfig::load(&config_path)?;
    assert_eq!(config.streams.len(), 3);
    assert_eq!(config.chief, Some(key("chief")?));
    let dev = config.streams.first().ok_or("missing dev")?;
    assert_eq!(dev.key, key("dev")?);
    assert_eq!(dev.workdir, std::fs::canonicalize(&first)?);
    let second_spec = config.streams.get(1).ok_or("missing second")?;
    assert_eq!(second_spec.key, key("second")?);
    assert_eq!(second_spec.workdir, std::fs::canonicalize(&second)?);
    assert_eq!(second_spec.label.as_deref(), Some("second"));
    let chief = config.streams.get(2).ok_or("missing chief")?;
    assert_eq!(chief.key, key("chief")?);
    assert_eq!(chief.workdir, std::fs::canonicalize(root.join(".orch/chief"))?);
    for spec in &config.streams {
        assert_eq!(spec.model, ModelChoice { provider: Some("p".to_owned()), model: "m1".to_owned() });
    }

    let plain_path = root.join("no-chief.json");
    let plain = run_orch_in(
        root,
        &[
            "init",
            "--no-chief",
            "--config",
            &plain_path.to_string_lossy(),
            "--provider",
            "p",
            "--model",
            "m1",
            "--workdir",
            &first_arg,
        ],
    )?;
    assert!(plain.status.success(), "init --no-chief failed: {}", String::from_utf8_lossy(&plain.stderr));
    let plain_config = WorkspaceConfig::load(&plain_path)?;
    assert_eq!(plain_config.streams.len(), 1);
    assert_eq!(plain_config.chief, None);
    Ok(())
}

#[test]
fn man_prints_the_embedded_page_and_help_lists_it() -> TestResult {
    let printed = run_orch(&["man", "--print"])?;
    assert!(printed.status.success(), "man --print failed: {}", String::from_utf8_lossy(&printed.stderr));
    let text = String::from_utf8(printed.stdout)?;
    assert!(text.contains(".TH ORCH 1"), "raw roff manual page is printed: {text:.80}");
    assert!(text.contains(".B init") && text.contains(".B tui"), "manual page covers the commands");
    let help = run_orch(&["help"])?;
    assert!(help.status.success());
    let usage = String::from_utf8(help.stdout)?;
    assert!(usage.contains("man [--print]"), "help lists the man command: {usage}");
    assert!(usage.contains("tui [--system-colors]"), "help lists the TUI palette flag: {usage}");
    Ok(())
}

#[test]
fn install_script_help_and_syntax_are_valid() -> TestResult {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/install.sh");
    let syntax = Command::new("sh").args(["-n", &script.to_string_lossy()]).output()?;
    assert!(syntax.status.success(), "install script syntax failed: {}", String::from_utf8_lossy(&syntax.stderr));
    let help = Command::new("sh").args([&script.to_string_lossy(), "--help"]).output()?;
    assert!(help.status.success(), "install --help failed: {}", String::from_utf8_lossy(&help.stderr));
    let text = String::from_utf8(help.stdout)?;
    assert!(text.contains("--user") && text.contains("--prefix") && text.contains("--no-build"), "got `{text}`");
    let refused = Command::new("sh").arg(&script).env("SUDO_USER", "someone").output()?;
    assert!(!refused.status.success(), "the whole script under sudo is refused");
    let stderr = String::from_utf8(refused.stderr)?;
    assert!(stderr.contains("without sudo"), "refusal says to run without sudo: {stderr}");
    Ok(())
}

#[test]
fn reload_command_asks_the_supervisor_to_reread_its_config() -> TestResult {
    let temp = TempSocket::new("reload")?;
    let config_path = temp.dir().join("orch.json");
    let initial = r#"{ "streams": [
        { "key": "dev", "workdir": "/tmp/dev", "backend": "echo", "model": { "provider": "p", "model": "m" } },
        { "key": "chief", "workdir": "/tmp/chief", "backend": "echo", "model": { "provider": "p", "model": "m" } }
    ], "chief": { "stream": "chief" } }"#;
    std::fs::write(&config_path, initial)?;
    let workspace = WorkspaceConfig::parse(initial)?;
    let supervisor = Arc::new(Supervisor::with_config(SupervisorConfig {
        chief: Some(key("chief")?),
        chief_instructions: Some(orch_supervisor::chief_system_prompt(&workspace)),
        config_path: Some(config_path.clone()),
        ..SupervisorConfig::default()
    })?);
    supervisor.register(Box::new(EchoBackend))?;
    for spec in &workspace.streams {
        supervisor.add_stream(spec.clone())?;
    }
    let server = SocketServer::start(temp.path(), Arc::clone(&supervisor))?;

    let updated = initial.replace(
        "},
        { \"key\": \"chief\"",
        "},
        { \"key\": \"qa\", \"workdir\": \"/tmp/qa\", \"backend\": \"echo\", \"model\": { \"provider\": \"p\", \"model\": \"m\" } },
        { \"key\": \"chief\"",
    );
    assert_ne!(updated, initial, "the test edit adds a stream");
    std::fs::write(&config_path, updated)?;
    let output = run_orch(&["reload", "--socket", &server.path().to_string_lossy()])?;
    assert!(output.status.success(), "reload failed: {}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8(output.stdout)?;
    assert!(stdout.contains("added: qa"), "the summary names the new stream: {stdout}");
    assert!(supervisor.stream(&key("qa")?).is_ok(), "the new stream is registered live");
    Ok(())
}
