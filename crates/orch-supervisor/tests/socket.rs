use std::error::Error;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use orch_core::json::Json;
use orch_core::jsonl::JsonlReader;
use orch_core::{AgentEvent, ModelChoice, PermissionAnswer, PermissionRequest, Status, StreamKey};
use orch_supervisor::fake::{FakeBackend, FakeCall, FakeControl};
use orch_supervisor::protocol::{agent_event_from_json, stream_view_from_json};
use orch_supervisor::{
    ChiefAccessUpdate, ChiefPermissionPolicy, PermissionRules, SocketClient, SocketServer, StreamSpec, Supervisor,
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
        for workdir in ["/tmp/dev", "/tmp/qa", "/tmp/chief", "/tmp/dev2"] {
            std::fs::create_dir_all(workdir)?;
        }
        let unique = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("orch-socket-{name}-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("orch.sock");
        Ok(Self { dir, path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempSocket {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn key(name: &str) -> Result<StreamKey, Box<dyn Error>> {
    Ok(StreamKey::new(name)?)
}

fn model(name: &str) -> ModelChoice {
    ModelChoice { provider: Some("p".to_owned()), model: name.to_owned() }
}

fn setup_with(name: &str) -> Result<(Arc<Supervisor>, FakeControl, StreamKey), Box<dyn Error>> {
    let supervisor = Arc::new(Supervisor::new()?);
    let (backend, control) = FakeBackend::new();
    supervisor.register_backend("fake", Box::new(backend))?;
    let dev = key(name)?;
    supervisor.add_stream(StreamSpec::new(dev.clone(), "/tmp/dev", "fake", model("m1")))?;
    Ok((supervisor, control, dev))
}

fn wait_started(supervisor: &Supervisor, key: &StreamKey) -> Result<(), Box<dyn Error>> {
    for _ in 0..400 {
        let events = supervisor.recent_events(key, None)?;
        if events.iter().any(|logged| matches!(logged.event, AgentEvent::Started { .. })) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Err(std::io::Error::other(format!("timed out waiting for the started event of `{key}`")).into())
}

fn next_agent_event(client: &mut SocketClient, want_kind: &str) -> Result<(String, u64, AgentEvent), Box<dyn Error>> {
    for _ in 0..100 {
        let record = client.next_event()?;
        if record.get("kind").and_then(Json::as_str) != Some("agent") {
            continue;
        }
        let stream = record.get("stream").and_then(Json::as_str).unwrap_or_default().to_owned();
        let seq = record
            .get("seq")
            .and_then(Json::as_i64)
            .and_then(|value| u64::try_from(value).ok())
            .ok_or("agent event has no seq")?;
        let event_json = record.get("event").ok_or("agent event record has no event")?;
        let event = agent_event_from_json(event_json).map_err(|error| std::io::Error::other(error.0))?;
        let current = match &event {
            AgentEvent::Started { .. } => "started",
            AgentEvent::Message { .. } => "message",
            AgentEvent::Prompt { .. } => "prompt",
            AgentEvent::ToolCall { .. } => "tool_call",
            AgentEvent::ToolResult { .. } => "tool_result",
            AgentEvent::Permission(_) => "permission",
            AgentEvent::TurnEnded => "turn_ended",
            AgentEvent::Usage(_) => "usage",
            AgentEvent::ThinkingLevelChanged { .. } => "thinking_level_changed",
            AgentEvent::Image { .. } => "image",
            AgentEvent::Command { .. } => "command",
            AgentEvent::CommandOutput { .. } => "command_output",
            AgentEvent::CommandFinished { .. } => "command_finished",
            AgentEvent::Failed { .. } => "failed",
            AgentEvent::Exited { .. } => "exited",
            AgentEvent::Reasoning { .. } => "reasoning",
        };
        if want_kind.is_empty() || current == want_kind {
            return Ok((stream, seq, event));
        }
    }
    Err(std::io::Error::other(format!("timed out waiting for agent event `{want_kind}`")).into())
}

#[test]
fn a_client_lists_streams_and_runs_every_command() -> TestResult {
    let temp = TempSocket::new("commands")?;
    let (supervisor, control, dev) = setup_with("dev")?;
    wait_started(&supervisor, &dev)?;
    let server = SocketServer::start(temp.path(), Arc::clone(&supervisor))?;
    let mut client = SocketClient::connect(server.path())?;

    let listed = client.request(Json::object(vec![("command", Json::string("list_streams"))]))?;
    let streams = listed.get("streams").and_then(Json::as_array).ok_or("missing streams")?;
    assert_eq!(streams.len(), 1);
    let view = stream_view_from_json(streams.first().ok_or("missing first stream")?)
        .map_err(|error| std::io::Error::other(error.0))?;
    assert_eq!(view.key, dev);
    assert_eq!(view.status, Status::Idle);
    assert_eq!(view.model, model("m1"));
    assert_eq!(view.backend, "fake");

    client.subscribe()?;
    let prompt = client.request(Json::object(vec![
        ("command", Json::string("prompt")),
        ("stream", Json::string(dev.as_str())),
        ("text", Json::string("hello")),
    ]))?;
    assert_eq!(prompt.get("outcome").and_then(Json::as_str), Some("started"));
    assert_eq!(control.calls(&dev).first(), Some(&FakeCall::Prompt("hello".to_owned())));
    let (_, seq, event) = next_agent_event(&mut client, "prompt")?;
    assert_eq!(seq, 2, "the person's prompt is logged and pushed");
    assert_eq!(event, AgentEvent::Prompt { sent_by: "person".to_owned(), text: "hello".to_owned() });

    assert!(control.emit(&dev, AgentEvent::Message { text: "hi back".to_owned() }));
    let (stream, seq, event) = next_agent_event(&mut client, "message")?;
    assert_eq!(stream, "dev");
    assert_eq!(seq, 3);
    assert_eq!(event, AgentEvent::Message { text: "hi back".to_owned() });

    let steer = client.request(Json::object(vec![
        ("command", Json::string("steer")),
        ("stream", Json::string(dev.as_str())),
        ("text", Json::string("be careful")),
    ]))?;
    assert_eq!(steer.get("outcome").and_then(Json::as_str), Some("steered"));
    let (_, seq, event) = next_agent_event(&mut client, "prompt")?;
    assert_eq!(seq, 4, "the steering message is logged and pushed");
    assert_eq!(event, AgentEvent::Prompt { sent_by: "person".to_owned(), text: "be careful".to_owned() });
    let abort = client
        .request(Json::object(vec![("command", Json::string("abort")), ("stream", Json::string(dev.as_str()))]))?;
    assert_eq!(abort.get("outcome").and_then(Json::as_str), Some("aborted"));

    let changed = client.request(Json::object(vec![
        ("command", Json::string("set_model")),
        ("stream", Json::string(dev.as_str())),
        ("provider", Json::string("other")),
        ("model", Json::string("m2")),
    ]))?;
    assert_eq!(changed.get("model").and_then(|item| item.get("model")).and_then(Json::as_str), Some("m2"));
    assert_eq!(
        supervisor.stream(&dev)?.model,
        ModelChoice { provider: Some("other".to_owned()), model: "m2".to_owned() }
    );

    let thinking = client.request(Json::object(vec![
        ("command", Json::string("set_thinking_level")),
        ("stream", Json::string(dev.as_str())),
        ("level", Json::string("high")),
    ]))?;
    assert_eq!(thinking.get("level").and_then(Json::as_str), Some("high"));
    assert_eq!(supervisor.stream(&dev)?.thinking_level.as_deref(), Some("high"));
    assert_eq!(control.calls(&dev).last(), Some(&FakeCall::SetThinkingLevel("high".to_owned())));

    let request = PermissionRequest {
        id: "r1".to_owned(),
        title: "Run?".to_owned(),
        detail: "cargo test".to_owned(),
        options: vec!["Allow once".to_owned(), "Deny".to_owned()],
    };
    assert!(control.emit(&dev, AgentEvent::Permission(request.clone())));
    let (_, seq, event) = next_agent_event(&mut client, "permission")?;
    assert_eq!(seq, 5);
    assert_eq!(event, AgentEvent::Permission(request));
    let answer = PermissionAnswer { request_id: "r1".to_owned(), choice: "Allow once".to_owned() };
    client.request(Json::object(vec![
        ("command", Json::string("answer_permission")),
        ("stream", Json::string(dev.as_str())),
        ("request_id", Json::string("r1")),
        ("choice", Json::string("Allow once")),
    ]))?;
    assert_eq!(control.calls(&dev).last(), Some(&FakeCall::Answer(answer)));

    let log = client.request(Json::object(vec![
        ("command", Json::string("get_log")),
        ("stream", Json::string(dev.as_str())),
        ("limit", Json::integer(2)),
    ]))?;
    let events = log.get("events").and_then(Json::as_array).ok_or("missing events")?;
    assert_eq!(events.len(), 2);
    let last = events.last().ok_or("missing last event")?;
    assert_eq!(last.get("seq").and_then(Json::as_i64), Some(5));
    assert!(last.get("event").is_some());
    Ok(())
}

#[test]
fn a_client_runs_a_terminal_command_through_the_backend() -> TestResult {
    let temp = TempSocket::new("command")?;
    let (supervisor, control, dev) = setup_with("dev")?;
    wait_started(&supervisor, &dev)?;
    let server = SocketServer::start(temp.path(), Arc::clone(&supervisor))?;
    let mut client = SocketClient::connect(server.path())?;
    client.subscribe()?;
    let reply = client.request(Json::object(vec![
        ("command", Json::string("run_command")),
        ("stream", Json::string(dev.as_str())),
        ("text", Json::string("ls -la")),
        ("exclude_from_context", Json::Bool(true)),
    ]))?;
    assert_eq!(reply.get("outcome").and_then(Json::as_str), Some("started"));
    assert_eq!(
        control.calls(&dev).last(),
        Some(&FakeCall::RunCommand { command: "ls -la".to_owned(), exclude_from_context: true })
    );
    let (stream, _, event) = next_agent_event(&mut client, "command")?;
    assert_eq!(stream, "dev");
    assert_eq!(event, AgentEvent::Command { command: "ls -la".to_owned(), exclude_from_context: true });
    assert!(control.emit(&dev, AgentEvent::CommandOutput { text: "total 48".to_owned() }));
    assert!(control.emit(&dev, AgentEvent::CommandFinished { exit_code: Some(0), cancelled: false }));
    let (_, _, output) = next_agent_event(&mut client, "command_output")?;
    assert_eq!(output, AgentEvent::CommandOutput { text: "total 48".to_owned() });
    let (_, _, finished) = next_agent_event(&mut client, "command_finished")?;
    assert_eq!(finished, AgentEvent::CommandFinished { exit_code: Some(0), cancelled: false });
    let error = client
        .request(Json::object(vec![
            ("command", Json::string("run_command")),
            ("stream", Json::string(dev.as_str())),
            ("text", Json::string("   ")),
        ]))
        .err();
    assert!(error.is_some(), "an empty terminal command is refused");
    Ok(())
}

#[test]
fn two_clients_watch_one_stream_in_order_and_bad_records_keep_the_server_up() -> TestResult {
    let temp = TempSocket::new("watch")?;
    let (supervisor, control, dev) = setup_with("dev")?;
    wait_started(&supervisor, &dev)?;
    let server = SocketServer::start(temp.path(), Arc::clone(&supervisor))?;
    let mut first = SocketClient::connect(server.path())?;
    let mut second = SocketClient::connect(server.path())?;
    first.subscribe()?;
    second.subscribe()?;

    assert!(control.emit(&dev, AgentEvent::Message { text: "one".to_owned() }));
    assert!(control.emit(&dev, AgentEvent::ToolCall { name: "read".to_owned(), summary: "a.rs".to_owned() }));
    assert!(control.emit(&dev, AgentEvent::TurnEnded));

    let expected = vec![
        AgentEvent::Message { text: "one".to_owned() },
        AgentEvent::ToolCall { name: "read".to_owned(), summary: "a.rs".to_owned() },
        AgentEvent::TurnEnded,
    ];
    for event in &expected {
        let (stream, _, got_first) = next_agent_event(&mut first, "")?;
        assert_eq!(stream, "dev");
        assert_eq!(&got_first, event);
    }
    for event in &expected {
        let (stream, _, got_second) = next_agent_event(&mut second, "")?;
        assert_eq!(stream, "dev");
        assert_eq!(&got_second, event);
    }

    // A raw client can send garbage and unknown commands; the server answers each with a named
    // error and keeps serving both that connection and the others.
    let stream = UnixStream::connect(server.path())?;
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    let mut writer = stream.try_clone()?;
    let mut reader = JsonlReader::new(stream);
    writer.write_all(b"not json\n")?;
    writer.flush()?;
    let malformed = read_json(&mut reader)?;
    assert_eq!(malformed.get("ok").and_then(Json::as_bool), Some(false));
    assert!(malformed.get("id").is_some_and(|id| matches!(id, Json::Null)));
    assert!(
        malformed.get("error").and_then(Json::as_str).is_some_and(|text| text.contains("malformed JSON")),
        "error names the malformed JSON: {malformed:?}"
    );

    writer.write_all(b"{\"id\":\"x1\",\"command\":\"launch_rocket\"}\n")?;
    writer.flush()?;
    let unknown = read_json(&mut reader)?;
    assert_eq!(unknown.get("id").and_then(Json::as_str), Some("x1"));
    assert!(
        unknown
            .get("error")
            .and_then(Json::as_str)
            .is_some_and(|text| text.contains("unknown command `launch_rocket`")),
        "error names the unknown command: {unknown:?}"
    );

    writer.write_all(b"{\"id\":\"x2\"}\n")?;
    writer.flush()?;
    let missing = read_json(&mut reader)?;
    assert_eq!(missing.get("id").and_then(Json::as_str), Some("x2"));
    assert!(
        missing.get("error").and_then(Json::as_str).is_some_and(|text| text.contains("missing a string `command`")),
        "error names the missing command: {missing:?}"
    );

    writer.write_all(b"{\"id\":\"x3\",\"command\":\"list_streams\"}\n")?;
    writer.flush()?;
    let ok = read_json(&mut reader)?;
    assert_eq!(ok.get("ok").and_then(Json::as_bool), Some(true));
    assert_eq!(ok.get("id").and_then(Json::as_str), Some("x3"));
    Ok(())
}

fn read_json<R: std::io::Read>(reader: &mut JsonlReader<R>) -> Result<Json, Box<dyn Error>> {
    let line = reader
        .next_record()
        .map_err(|error| std::io::Error::other(error.to_string()))?
        .ok_or("connection closed before a response arrived")?;
    Ok(Json::parse(&line)?)
}

#[test]
fn a_missing_socket_names_orch_serve_and_reconnect_resubscribes() -> TestResult {
    let temp = TempSocket::new("reconnect")?;
    let missing = SocketClient::connect(temp.path()).err().map(|error| error.0).unwrap_or_default();
    assert!(missing.contains("no supervisor is listening"), "got `{missing}`");
    assert!(missing.contains("orch serve"), "got `{missing}`");

    let (supervisor, control, dev) = setup_with("dev")?;
    wait_started(&supervisor, &dev)?;
    let server = SocketServer::start(temp.path(), Arc::clone(&supervisor))?;
    let mut client = SocketClient::connect(server.path())?;
    client.subscribe()?;

    assert!(control.emit(&dev, AgentEvent::Message { text: "before".to_owned() }));
    let (_, _, event) = next_agent_event(&mut client, "message")?;
    assert_eq!(event, AgentEvent::Message { text: "before".to_owned() });

    let second_supervisor = Arc::new(Supervisor::new()?);
    let already =
        SocketServer::start(temp.path(), Arc::clone(&second_supervisor)).err().map(|error| error.0).unwrap_or_default();
    assert!(already.contains("already served"), "got `{already}`");

    drop(server);
    let (backend, control2) = FakeBackend::new();
    second_supervisor.register_backend("fake", Box::new(backend))?;
    let dev2 = key("dev")?;
    second_supervisor.add_stream(StreamSpec::new(dev2.clone(), "/tmp/dev2", "fake", model("m2")))?;
    wait_started(&second_supervisor, &dev2)?;
    let server2 = SocketServer::start(temp.path(), Arc::clone(&second_supervisor))?;
    client.reconnect()?;
    assert!(client.is_subscribed());
    assert!(control2.emit(&dev2, AgentEvent::Message { text: "after".to_owned() }));
    let (stream, seq, event) = next_agent_event(&mut client, "message")?;
    assert_eq!(stream, "dev");
    assert_eq!(seq, 2);
    assert_eq!(event, AgentEvent::Message { text: "after".to_owned() });
    drop(server2);
    Ok(())
}

#[test]
fn workspace_config_streams_can_be_added_to_a_socket_server() -> TestResult {
    let temp = TempSocket::new("config")?;
    let supervisor = Arc::new(Supervisor::new()?);
    let (backend, control) = FakeBackend::new();
    supervisor.register(Box::new(backend))?;
    let config = WorkspaceConfig::parse(
        r#"{ "streams": [
            { "key": "dev", "workdir": "/tmp/dev", "backend": "fake", "model": { "provider": "p", "model": "m1" } },
            { "key": "qa", "workdir": "/tmp/qa", "backend": "fake", "model": { "provider": "p", "model": "m2" } }
        ] }"#,
    )?;
    supervisor.add_streams(&config)?;
    wait_started(&supervisor, &key("dev")?)?;
    wait_started(&supervisor, &key("qa")?)?;
    let server = SocketServer::start(temp.path(), Arc::clone(&supervisor))?;
    let mut client = SocketClient::connect(server.path())?;
    let listed = client.request(Json::object(vec![("command", Json::string("list_streams"))]))?;
    let streams = listed.get("streams").and_then(Json::as_array).ok_or("missing streams")?;
    assert_eq!(streams.len(), 2);
    assert!(control.launches(&key("dev")?).len() == 1);
    Ok(())
}

#[test]
fn the_socket_lists_models_and_refuses_an_unavailable_switch_with_the_backend_reason() -> TestResult {
    let temp = TempSocket::new("models")?;
    let (supervisor, control, dev) = setup_with("dev")?;
    control.set_catalog(orch_supervisor::ModelCatalog {
        providers: vec!["p".to_owned(), "q".to_owned()],
        models: vec![
            ModelChoice { provider: Some("p".to_owned()), model: "m1".to_owned() },
            ModelChoice { provider: Some("q".to_owned()), model: "m2".to_owned() },
        ],
    });
    wait_started(&supervisor, &dev)?;
    let server = SocketServer::start(temp.path(), Arc::clone(&supervisor))?;
    let mut client = SocketClient::connect(server.path())?;
    let listed = client.request(Json::object(vec![
        ("command", Json::string("list_models")),
        ("stream", Json::string(dev.as_str())),
    ]))?;
    let catalog =
        orch_supervisor::protocol::model_catalog_from_json(&listed).map_err(|error| std::io::Error::other(error.0))?;
    assert_eq!(catalog.providers, vec!["p".to_owned(), "q".to_owned()]);
    assert_eq!(catalog.models.len(), 2);

    control.fail_set_model("Model not found: q/m9");
    let error = client
        .request(Json::object(vec![
            ("command", Json::string("set_model")),
            ("stream", Json::string(dev.as_str())),
            ("provider", Json::string("q")),
            ("model", Json::string("m9")),
        ]))
        .err()
        .map(|error| error.0)
        .unwrap_or_default();
    assert!(error.contains("Model not found: q/m9"), "backend reason is surfaced: {error}");
    assert_eq!(supervisor.stream(&dev)?.model, model("m1"));
    Ok(())
}

#[test]
fn shutdown_command_answers_then_stops_the_server_and_releases_the_socket() -> TestResult {
    let temp = TempSocket::new("shutdown")?;
    let supervisor = Arc::new(Supervisor::new()?);
    let server = SocketServer::start(temp.path(), Arc::clone(&supervisor))?;
    let shutdown = server.shutdown_handle();
    assert!(!shutdown.load(Ordering::Relaxed));
    let mut client = SocketClient::connect(server.path())?;
    let reply = client.request(Json::object(vec![("command", Json::string("shutdown"))]))?;
    assert_eq!(reply.get("shutdown").and_then(Json::as_bool), Some(true), "shutdown acknowledges first");
    for _ in 0..100 {
        if shutdown.load(Ordering::Relaxed) {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(shutdown.load(Ordering::Relaxed), "shutdown sets the serve loop flag");
    drop(server);
    assert!(!temp.path().exists(), "dropping the server releases the socket file");
    let server = SocketServer::start(temp.path(), Arc::clone(&supervisor))?;
    assert!(SocketClient::connect(server.path()).is_ok(), "a new server can bind the released path");
    Ok(())
}

#[test]
fn chief_access_round_trips_over_the_socket_with_builtin_and_config_sources() -> TestResult {
    let temp = TempSocket::new("access")?;
    let chief = key("chief")?;
    let builtin = PermissionRules {
        allow_paths: vec!["*".to_owned()],
        deny_paths: vec!["**/.ssh/**".to_owned()],
        allow_commands: vec!["*".to_owned()],
        deny_commands: vec!["sudo *".to_owned()],
    };
    let overrides = PermissionRules {
        allow_paths: vec!["/var/tmp/*".to_owned()],
        deny_paths: vec!["**/secret/**".to_owned()],
        allow_commands: vec!["cargo *".to_owned(), "sudo *".to_owned()],
        deny_commands: vec!["sudo *".to_owned()],
    };
    let supervisor = Arc::new(Supervisor::with_config(SupervisorConfig {
        chief: Some(chief.clone()),
        chief_permission_policy: ChiefPermissionPolicy::Auto,
        chief_permission_rules: vec!["never read .env".to_owned()],
        chief_permissions: overrides.clone(),
        config_path: Some(PathBuf::from("/tmp/orch.json")),
        ..SupervisorConfig::default()
    })?);
    let (backend, control) = FakeBackend::new();
    control.set_chief_permission_rules(builtin.clone());
    supervisor.register_backend("fake", Box::new(backend))?;
    supervisor.add_stream(StreamSpec::new(chief.clone(), "/tmp/chief", "fake", model("m1")))?;
    let server = SocketServer::start(temp.path(), Arc::clone(&supervisor))?;
    let mut client = SocketClient::connect(server.path())?;
    let access = client.chief_access().map_err(|error| std::io::Error::other(error.0))?;
    assert_eq!(access.policy, "auto");
    assert_eq!(access.chief.as_deref(), Some("chief"));
    assert_eq!(access.rules, vec!["never read .env".to_owned()]);
    assert_eq!(access.overrides, overrides);
    assert_eq!(access.builtin, builtin);
    assert_eq!(access.config_path.as_deref(), Some("/tmp/orch.json"));
    assert!(access.effective.iter().any(|rule| {
        rule.kind == "command"
            && rule.action == "allow"
            && rule.pattern == "sudo *"
            && rule.source == "orch.json"
            && rule.shadowed
    }));
    Ok(())
}

#[test]
fn update_chief_access_over_the_socket_validates_saves_reloads_and_journals_actor() -> TestResult {
    let temp = TempSocket::new("access-edit")?;
    let config_path = temp.dir.join("orch.json");
    let chief = key("chief")?;
    let initial = r#"{ "streams": [{ "key": "chief", "workdir": "/tmp/chief", "backend": "fake", "model": { "provider": "p", "model": "m1" } }], "chief": { "stream": "chief", "permission_policy": "ask" } }"#;
    std::fs::write(&config_path, initial)?;
    let supervisor = Arc::new(Supervisor::with_config(SupervisorConfig {
        chief: Some(chief.clone()),
        config_path: Some(config_path.clone()),
        journal: Some(temp.dir.join("journal.jsonl")),
        ..SupervisorConfig::default()
    })?);
    let (backend, _control) = FakeBackend::new();
    supervisor.register_backend("fake", Box::new(backend))?;
    supervisor.add_stream(StreamSpec::new(chief.clone(), "/tmp/chief", "fake", model("m1")))?;
    let server = SocketServer::start(temp.path(), Arc::clone(&supervisor))?;
    let mut client = SocketClient::connect(server.path())?;

    let update = ChiefAccessUpdate {
        policy: Some(ChiefPermissionPolicy::Auto),
        permission_rules: Some(vec!["ask before network".to_owned()]),
        overrides: Some(PermissionRules {
            allow_paths: vec!["/var/tmp/*".to_owned()],
            deny_paths: vec!["**/secrets/**".to_owned()],
            allow_commands: vec!["cargo *".to_owned()],
            deny_commands: vec!["curl *".to_owned()],
        }),
    };
    let access = client.update_chief_access("chief-agent", &update).map_err(|error| std::io::Error::other(error.0))?;
    assert_eq!(access.policy, "auto");
    assert_eq!(access.rules, vec!["ask before network".to_owned()]);
    assert_eq!(access.overrides, update.overrides.clone().unwrap_or_default());
    let saved = WorkspaceConfig::load(&config_path)?;
    assert_eq!(saved.chief_permission_policy, ChiefPermissionPolicy::Auto);
    let journal = std::fs::read_to_string(temp.dir.join("journal.jsonl"))?;
    assert!(journal.contains("\"actor\":\"chief-agent\""), "socket update journals the actor: {journal}");

    let error = client
        .request(Json::object(vec![
            ("command", Json::string("update_chief_access")),
            ("actor", Json::string("person")),
            ("policy", Json::string("sometimes")),
        ]))
        .err()
        .map(|error| error.0)
        .unwrap_or_default();
    assert!(error.contains("`ask` or `auto`"), "invalid policy is refused readably: {error}");
    let error = client
        .request(Json::object(vec![("command", Json::string("update_chief_access")), ("actor", Json::string(""))]))
        .err()
        .map(|error| error.0)
        .unwrap_or_default();
    assert!(error.contains("`actor` must not be empty"), "empty actor is refused: {error}");
    Ok(())
}

#[test]
fn shutdown_host_over_the_socket_requires_confirmation_journals_actor_and_runs_the_command() -> TestResult {
    let temp = TempSocket::new("shutdown")?;
    let marker = temp.dir.join("powered-off");
    let script = format!("printf off > '{}'", marker.display());
    let journal_path = temp.dir.join("journal.jsonl");
    let supervisor = Arc::new(Supervisor::with_config(SupervisorConfig {
        journal: Some(journal_path.clone()),
        poweroff_command: Some(vec!["sh".to_owned(), "-c".to_owned(), script]),
        ..SupervisorConfig::default()
    })?);
    let server = SocketServer::start(temp.path(), Arc::clone(&supervisor))?;
    let mut client = SocketClient::connect(server.path())?;

    let error = client
        .request(Json::object(vec![("command", Json::string("shutdown_host")), ("actor", Json::string("chief-agent"))]))
        .err()
        .map(|error| error.0)
        .unwrap_or_default();
    assert!(error.contains("confirmed: true"), "shutdown_host without confirmation is refused: {error}");
    assert!(!marker.exists(), "a refused shutdown runs no command");

    let reply = client.request(Json::object(vec![
        ("command", Json::string("shutdown_host")),
        ("actor", Json::string("chief-agent")),
        ("confirmed", Json::Bool(true)),
    ]))?;
    assert_eq!(reply.get("shutdown").and_then(Json::as_bool), Some(true));
    assert_eq!(std::fs::read_to_string(&marker)?, "off", "the configured poweroff command ran");
    let journal = std::fs::read_to_string(&journal_path)?;
    let record = Json::parse(journal.lines().last().ok_or("journal is empty")?)?;
    assert_eq!(record.get("action").and_then(Json::as_str), Some("shutdown_host"));
    assert_eq!(record.get("actor").and_then(Json::as_str), Some("chief-agent"));
    Ok(())
}

#[test]
fn set_group_over_the_socket_returns_the_view_and_saves_the_config() -> TestResult {
    let temp = TempSocket::new("set-group")?;
    let dev_dir = temp.dir.join("dev");
    std::fs::create_dir_all(&dev_dir)?;
    let config_path = temp.dir.join("orch.json");
    let text = format!(
        r#"{{ "streams": [{{ "key": "dev", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m1" }} }}] }}"#,
        dev_dir.display()
    );
    std::fs::write(&config_path, &text)?;
    let workspace = WorkspaceConfig::parse(&text)?;
    let supervisor = Arc::new(Supervisor::with_config(SupervisorConfig {
        config_path: Some(config_path.clone()),
        state_dir: Some(temp.dir.join(".orch")),
        ..SupervisorConfig::default()
    })?);
    let (backend, _control) = FakeBackend::new();
    supervisor.register_backend("fake", Box::new(backend))?;
    for spec in workspace.streams {
        supervisor.add_stream(spec)?;
    }
    let server = SocketServer::start(temp.path(), Arc::clone(&supervisor))?;
    let mut client = SocketClient::connect(server.path())?;
    let dev = key("dev")?;
    let view = client.set_group(&dev, Some("icons")).map_err(|error| std::io::Error::other(error.0))?;
    assert_eq!(view.group.as_deref(), Some("icons"));
    let saved = std::fs::read_to_string(&config_path)?;
    assert!(saved.contains("\"group\":\"icons\""), "the socket command saves the group: {saved}");

    let cleared = client.set_group(&dev, None).map_err(|error| std::io::Error::other(error.0))?;
    assert_eq!(cleared.group, None);
    let saved = std::fs::read_to_string(&config_path)?;
    assert!(!saved.contains("\"group\""), "clearing removes the field from the file: {saved}");

    let error = client.set_group(&dev, Some("  ")).err().map(|error| error.0).unwrap_or_default();
    assert!(error.contains("group name"), "an empty group name is refused over the socket: {error}");
    Ok(())
}
