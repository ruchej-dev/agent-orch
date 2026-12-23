use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use orch_core::json::Json;
use orch_core::{AgentEvent, PermissionRequest, Status, StreamKey};
use orch_mcp::{DEFAULT_ACTOR, McpServer};
use orch_supervisor::fake::{FakeBackend, FakeCall};
use orch_supervisor::{SocketServer, Supervisor, SupervisorConfig, WorkspaceConfig};

type TestResult = Result<(), Box<dyn Error>>;

static NEXT: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(name: &str) -> Result<Self, Box<dyn Error>> {
        for workdir in ["/tmp/dev", "/tmp/chief"] {
            std::fs::create_dir_all(workdir)?;
        }
        let unique = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("orch-mcp-{name}-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn call(server: &mut McpServer, request: Json) -> Result<Json, Box<dyn Error>> {
    let line = request.to_json_string();
    let response = server.handle_line(&line).ok_or("the MCP server returned no response")?;
    Ok(Json::parse(&response)?)
}

fn tool_call(server: &mut McpServer, name: &str, arguments: Json) -> Result<(String, bool), Box<dyn Error>> {
    let response = call(
        server,
        Json::object(vec![
            ("jsonrpc", Json::string("2.0")),
            ("id", Json::string("t1")),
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

fn journal_records(path: &Path) -> Result<Vec<Json>, Box<dyn Error>> {
    let text = std::fs::read_to_string(path)?;
    let mut records = Vec::new();
    for line in text.lines() {
        records.push(Json::parse(line)?);
    }
    Ok(records)
}

fn wait_for<F: Fn() -> bool>(condition: F, what: &str) -> Result<(), Box<dyn Error>> {
    for _ in 0..400 {
        if condition() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Err(std::io::Error::other(format!("timed out waiting for {what}")).into())
}

#[test]
fn a_scripted_chief_watches_the_board_and_acts_only_after_confirmation() -> TestResult {
    let temp = TempDir::new("board")?;
    let journal_path = temp.path().join(".orch/journal.jsonl");
    let config = SupervisorConfig { journal: Some(journal_path.clone()), ..SupervisorConfig::default() };
    let supervisor = Arc::new(Supervisor::with_config(config)?);
    let (backend, control) = FakeBackend::new();
    supervisor.register_backend("fake", Box::new(backend))?;
    let workspace = WorkspaceConfig::parse(
        r#"{ "streams": [
            { "key": "dev", "workdir": "/tmp/dev", "label": "development", "backend": "fake", "model": { "provider": "p", "model": "m1" } },
            { "key": "chief", "workdir": "/tmp/chief", "label": "chief agent", "backend": "fake", "model": { "provider": "p", "model": "m2" } }
        ] }"#,
    )?;
    supervisor.add_streams(&workspace)?;
    let dev = StreamKey::new("dev")?;
    let chief = StreamKey::new("chief")?;
    wait_for(|| supervisor.stream(&dev).is_ok_and(|view| view.status == Status::Idle), "dev idle")?;
    wait_for(|| supervisor.stream(&chief).is_ok_and(|view| view.status == Status::Idle), "chief idle")?;
    assert_eq!(control.launches(&chief).len(), 1, "the chief agent is an ordinary stream launched through a backend");
    assert_eq!(author_label(&supervisor, &chief)?, Some("chief agent".to_owned()));

    let server = SocketServer::start(temp.path().join("orch.sock"), Arc::clone(&supervisor))?;
    let mut mcp = McpServer::new(server.path(), DEFAULT_ACTOR);

    let initialized = call(
        &mut mcp,
        Json::object(vec![
            ("jsonrpc", Json::string("2.0")),
            ("id", Json::string("i1")),
            ("method", Json::string("initialize")),
            ("params", Json::object(vec![("protocolVersion", Json::string("2024-11-05"))])),
        ]),
    )?;
    assert_eq!(
        initialized
            .get("result")
            .and_then(|result| result.get("serverInfo"))
            .and_then(|info| info.get("name"))
            .and_then(Json::as_str),
        Some("orch")
    );
    let listed = call(
        &mut mcp,
        Json::object(vec![
            ("jsonrpc", Json::string("2.0")),
            ("id", Json::string("l1")),
            ("method", Json::string("tools/list")),
        ]),
    )?;
    let tools: Vec<&str> = listed
        .get("result")
        .and_then(|result| result.get("tools"))
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter_map(|tool| tool.get("name").and_then(Json::as_str))
        .collect();
    assert!(!tools.contains(&"wait_for_change"), "polling tool is gone: {tools:?}");
    for required in [
        "list_streams",
        "get_stream_status",
        "get_stream_log",
        "get_last_message",
        "list_tasks",
        "add_task",
        "update_task",
        "remove_task",
        "notify_owner",
        "send_prompt",
        "new_session",
        "start_stream",
        "stop_stream",
        "answer_permission",
        "shutdown_host",
    ] {
        assert!(tools.contains(&required), "tool `{required}` is listed: {tools:?}");
    }

    let (board_text, is_error) = tool_call(&mut mcp, "list_streams", Json::object(Vec::new()))?;
    assert!(!is_error, "list_streams is read-only: {board_text}");
    let board = Json::parse(&board_text)?;
    let streams = board.get("streams").and_then(Json::as_array).ok_or("missing streams")?;
    assert_eq!(streams.len(), 2);
    let explanation: Vec<String> = streams
        .iter()
        .map(|stream| {
            format!(
                "{} ({}) is {} on {}",
                stream.get("key").and_then(Json::as_str).unwrap_or("?"),
                stream.get("label").and_then(Json::as_str).unwrap_or("-"),
                stream.get("status").and_then(Json::as_str).unwrap_or("?"),
                stream.get("model").and_then(|model| model.get("model")).and_then(Json::as_str).unwrap_or("?")
            )
        })
        .collect();
    assert_eq!(
        explanation,
        vec!["dev (development) is idle on m1".to_owned(), "chief (chief agent) is idle on m2".to_owned()],
        "a scripted chief explains the board"
    );

    let (status_text, is_error) =
        tool_call(&mut mcp, "get_stream_status", Json::object(vec![("stream", Json::string("dev"))]))?;
    assert!(!is_error, "get_stream_status is read-only: {status_text}");
    let status = Json::parse(&status_text)?;
    assert_eq!(status.get("key").and_then(Json::as_str), Some("dev"));
    assert_eq!(status.get("status").and_then(Json::as_str), Some("idle"));
    let (log_text, is_error) = tool_call(
        &mut mcp,
        "get_stream_log",
        Json::object(vec![("stream", Json::string("dev")), ("limit", Json::integer(1))]),
    )?;
    assert!(!is_error, "get_stream_log is read-only: {log_text}");
    let log = Json::parse(&log_text)?;
    assert_eq!(log.get("events").and_then(Json::as_array).map(<[Json]>::len), Some(1));

    let (refused, is_error) = tool_call(
        &mut mcp,
        "send_prompt",
        Json::object(vec![
            ("stream", Json::string("dev")),
            ("text", Json::string("hello")),
            ("confirmed", Json::Bool(false)),
        ]),
    )?;
    assert!(is_error, "send_prompt without confirmation is refused: {refused}");
    assert!(refused.contains("confirmation"), "refusal says what is missing: {refused}");
    assert!(control.calls(&dev).is_empty(), "a refused prompt never reaches the backend");
    assert!(journal_records(&journal_path).is_err(), "a refusal writes no journal record");

    let (sent, is_error) = tool_call(
        &mut mcp,
        "send_prompt",
        Json::object(vec![
            ("stream", Json::string("dev")),
            ("text", Json::string("hello")),
            ("confirmed", Json::Bool(true)),
        ]),
    )?;
    assert!(!is_error, "a confirmed prompt passes: {sent}");
    assert_eq!(control.calls(&dev), vec![FakeCall::Prompt("hello".to_owned())]);
    let records = journal_records(&journal_path)?;
    assert_eq!(records.len(), 1);
    assert_eq!(records.first().and_then(|record| record.get("sent_by")).and_then(Json::as_str), Some(DEFAULT_ACTOR));
    assert_eq!(records.first().and_then(|record| record.get("action")).and_then(Json::as_str), Some("prompt"));

    let request = PermissionRequest {
        id: "r1".to_owned(),
        title: "Run a command?".to_owned(),
        detail: "cargo test".to_owned(),
        options: vec!["Allow once".to_owned(), "Deny".to_owned()],
    };
    assert!(control.emit(&dev, AgentEvent::Permission(request)));
    wait_for(|| supervisor.open_permissions().is_ok_and(|queue| queue.len() == 1), "dev request in queue")?;
    let (refused, is_error) = tool_call(
        &mut mcp,
        "answer_permission",
        Json::object(vec![
            ("stream", Json::string("dev")),
            ("request_id", Json::string("r1")),
            ("choice", Json::string("Allow once")),
        ]),
    )?;
    assert!(is_error, "answer_permission without confirmation is refused: {refused}");
    assert_eq!(journal_records(&journal_path)?.len(), 1, "a refusal writes no journal record");
    assert_eq!(supervisor.open_permissions()?.len(), 1);

    let (answered, is_error) = tool_call(
        &mut mcp,
        "answer_permission",
        Json::object(vec![
            ("stream", Json::string("dev")),
            ("request_id", Json::string("r1")),
            ("choice", Json::string("Allow once")),
            ("confirmed", Json::Bool(true)),
        ]),
    )?;
    assert!(!is_error, "a confirmed answer passes: {answered}");
    assert_eq!(supervisor.open_permissions()?.len(), 0);
    assert_eq!(
        control.calls(&dev).last(),
        Some(&FakeCall::Answer(orch_core::PermissionAnswer {
            request_id: "r1".to_owned(),
            choice: "Allow once".to_owned(),
        }))
    );
    let records = journal_records(&journal_path)?;
    assert_eq!(records.len(), 2);
    let answer_record = records.get(1).ok_or("missing answer record")?;
    assert_eq!(answer_record.get("type").and_then(Json::as_str), Some("permission_answer"));
    assert_eq!(answer_record.get("answered_by").and_then(Json::as_str), Some(DEFAULT_ACTOR));

    assert!(control.emit(&dev, AgentEvent::Message { text: "stream core finished".to_owned() }));
    wait_for(
        || {
            supervisor.recent_events(&dev, None).is_ok_and(|events| {
                events
                    .iter()
                    .any(|logged| logged.event == AgentEvent::Message { text: "stream core finished".to_owned() })
            })
        },
        "dev final message",
    )?;
    let (last_message, is_error) =
        tool_call(&mut mcp, "get_last_message", Json::object(vec![("stream", Json::string("dev"))]))?;
    assert!(!is_error, "get_last_message works: {last_message}");
    assert_eq!(last_message, "stream core finished");

    let (unknown, is_error) =
        tool_call(&mut mcp, "wait_for_change", Json::object(vec![("timeout_ms", Json::integer(0))]))?;
    assert!(is_error && unknown.contains("unknown tool"), "wait_for_change is no longer a tool: {unknown}");

    let (notified, is_error) =
        tool_call(&mut mcp, "notify_owner", Json::object(vec![("message", Json::string("core has no tasks"))]))?;
    assert!(!is_error, "notify_owner succeeds: {notified}");
    let records = journal_records(&journal_path)?;
    assert_eq!(records.len(), 3);
    let notice = records.get(2).ok_or("missing notice record")?;
    assert_eq!(notice.get("type").and_then(Json::as_str), Some("notice"));
    assert_eq!(notice.get("from").and_then(Json::as_str), Some(DEFAULT_ACTOR));
    assert_eq!(notice.get("message").and_then(Json::as_str), Some("core has no tasks"));

    let mut strict = McpServer::new(server.path(), DEFAULT_ACTOR).with_allow_answers(false);
    let (refused, is_error) = tool_call(
        &mut strict,
        "answer_permission",
        Json::object(vec![
            ("stream", Json::string("dev")),
            ("request_id", Json::string("r1")),
            ("choice", Json::string("Allow once")),
            ("confirmed", Json::Bool(true)),
        ]),
    )?;
    assert!(is_error, "ask policy refuses self-answering: {refused}");
    assert!(refused.contains("permission_policy"), "refusal names the policy: {refused}");
    assert_eq!(journal_records(&journal_path)?.len(), 3, "a refused answer writes no journal record");

    assert!(control.emit(&dev, AgentEvent::TurnEnded));
    wait_for(|| supervisor.stream(&dev).is_ok_and(|view| view.status == Status::Idle), "dev idle before new_session")?;
    let (refused, is_error) = tool_call(
        &mut mcp,
        "new_session",
        Json::object(vec![("stream", Json::string("dev")), ("confirmed", Json::Bool(false))]),
    )?;
    assert!(is_error && refused.contains("confirmation"), "unconfirmed new_session is refused: {refused}");
    let (started, is_error) = tool_call(
        &mut mcp,
        "new_session",
        Json::object(vec![("stream", Json::string("dev")), ("confirmed", Json::Bool(true))]),
    )?;
    assert!(!is_error, "confirmed new_session passes: {started}");
    assert_eq!(control.calls(&dev).last(), Some(&FakeCall::NewSession));
    let records = journal_records(&journal_path)?;
    assert_eq!(records.len(), 4);
    let reset = records.get(3).ok_or("missing new_session journal record")?;
    assert_eq!(reset.get("action").and_then(Json::as_str), Some("new_session"));
    assert_eq!(reset.get("sent_by").and_then(Json::as_str), Some(DEFAULT_ACTOR));
    Ok(())
}

fn author_label(supervisor: &Supervisor, key: &StreamKey) -> Result<Option<String>, Box<dyn Error>> {
    Ok(supervisor.stream(key)?.label)
}

#[test]
fn chief_can_start_and_stop_stream_processes_with_confirmation() -> TestResult {
    let temp = TempDir::new("control")?;
    let journal_path = temp.path().join(".orch/journal.jsonl");
    let chief = StreamKey::new("chief")?;
    let config = SupervisorConfig {
        journal: Some(journal_path.clone()),
        chief: Some(chief.clone()),
        ..SupervisorConfig::default()
    };
    let supervisor = Arc::new(Supervisor::with_config(config)?);
    let (backend, control) = FakeBackend::new();
    supervisor.register_backend("fake", Box::new(backend))?;
    let workspace = WorkspaceConfig::parse(
        r#"{ "streams": [
            { "key": "dev", "workdir": "/tmp/dev", "label": "development", "backend": "fake", "model": { "provider": "p", "model": "m1" } },
            { "key": "chief", "workdir": "/tmp/chief", "label": "chief agent", "backend": "fake", "model": { "provider": "p", "model": "m2" } }
        ] }"#,
    )?;
    supervisor.add_streams(&workspace)?;
    let dev = StreamKey::new("dev")?;
    wait_for(|| supervisor.stream(&dev).is_ok_and(|view| view.status == Status::Sleeping), "dev sleeping")?;
    wait_for(|| supervisor.stream(&chief).is_ok_and(|view| view.status == Status::Idle), "chief idle")?;
    assert!(control.launches(&dev).is_empty(), "dev has no process while sleeping");
    assert_eq!(control.launches(&chief).len(), 1, "the chief starts immediately");

    let server = SocketServer::start(temp.path().join("orch.sock"), Arc::clone(&supervisor))?;
    let mut mcp = McpServer::new(server.path(), DEFAULT_ACTOR);
    let (refused, is_error) = tool_call(
        &mut mcp,
        "start_stream",
        Json::object(vec![("stream", Json::string("dev")), ("confirmed", Json::Bool(false))]),
    )?;
    assert!(is_error && refused.contains("confirmation"), "unconfirmed start_stream is refused: {refused}");
    assert!(control.launches(&dev).is_empty());

    let (started, is_error) = tool_call(
        &mut mcp,
        "start_stream",
        Json::object(vec![("stream", Json::string("dev")), ("confirmed", Json::Bool(true))]),
    )?;
    assert!(!is_error, "confirmed start_stream passes: {started}");
    assert_eq!(supervisor.stream(&dev)?.status, Status::Idle);
    assert_eq!(control.launches(&dev).len(), 1);
    let records = journal_records(&journal_path)?;
    let start_record = records.last().ok_or("missing start_stream journal record")?;
    assert_eq!(start_record.get("action").and_then(Json::as_str), Some("start_stream"));
    assert_eq!(start_record.get("sent_by").and_then(Json::as_str), Some(DEFAULT_ACTOR));

    let (refused, is_error) = tool_call(
        &mut mcp,
        "stop_stream",
        Json::object(vec![("stream", Json::string("dev")), ("confirmed", Json::Bool(false))]),
    )?;
    assert!(is_error && refused.contains("confirmation"), "unconfirmed stop_stream is refused: {refused}");
    let (stopped, is_error) = tool_call(
        &mut mcp,
        "stop_stream",
        Json::object(vec![("stream", Json::string("dev")), ("confirmed", Json::Bool(true))]),
    )?;
    assert!(!is_error, "confirmed stop_stream passes: {stopped}");
    assert_eq!(supervisor.stream(&dev)?.status, Status::Sleeping);
    assert!(control.calls(&dev).iter().any(|call| matches!(call, FakeCall::Shutdown)));
    let records = journal_records(&journal_path)?;
    let stop_record = records.last().ok_or("missing stop_stream journal record")?;
    assert_eq!(stop_record.get("action").and_then(Json::as_str), Some("stop_stream"));
    assert_eq!(stop_record.get("sent_by").and_then(Json::as_str), Some(DEFAULT_ACTOR));

    let (chief_error, is_error) = tool_call(
        &mut mcp,
        "stop_stream",
        Json::object(vec![("stream", Json::string("chief")), ("confirmed", Json::Bool(true))]),
    )?;
    assert!(
        is_error && chief_error.contains("chief stream always stays running"),
        "chief stop is refused: {chief_error}"
    );
    assert_eq!(supervisor.stream(&chief)?.status, Status::Idle);
    Ok(())
}

#[test]
fn chief_shutdown_host_requires_confirmation_runs_the_configured_command_and_journals_actor() -> TestResult {
    let temp = TempDir::new("shutdown")?;
    let journal_path = temp.path().join("journal.jsonl");
    let marker = temp.path().join("powered-off");
    let script = format!("printf off > '{}'", marker.display());
    let config = SupervisorConfig {
        journal: Some(journal_path.clone()),
        poweroff_command: Some(vec!["sh".to_owned(), "-c".to_owned(), script]),
        ..SupervisorConfig::default()
    };
    let supervisor = Arc::new(Supervisor::with_config(config)?);
    let server = SocketServer::start(temp.path().join("orch.sock"), Arc::clone(&supervisor))?;
    let mut mcp = McpServer::new(server.path(), DEFAULT_ACTOR);

    let (refused, is_error) = tool_call(&mut mcp, "shutdown_host", Json::object(Vec::new()))?;
    assert!(is_error && refused.contains("confirmation"), "unconfirmed shutdown_host is refused: {refused}");
    assert!(!marker.exists(), "a refused shutdown runs no command");
    assert!(journal_records(&journal_path).is_err(), "a refused shutdown writes no journal record");

    let (done, is_error) = tool_call(&mut mcp, "shutdown_host", Json::object(vec![("confirmed", Json::Bool(true))]))?;
    assert!(!is_error, "a confirmed shutdown_host passes: {done}");
    assert_eq!(std::fs::read_to_string(&marker)?, "off", "the configured poweroff command ran");
    let records = journal_records(&journal_path)?;
    let record = records.last().ok_or("missing shutdown_host journal record")?;
    assert_eq!(record.get("type").and_then(Json::as_str), Some("action"));
    assert_eq!(record.get("action").and_then(Json::as_str), Some("shutdown_host"));
    assert_eq!(record.get("actor").and_then(Json::as_str), Some(DEFAULT_ACTOR));
    Ok(())
}

#[test]
fn chief_maintains_the_ordered_task_list_with_confirmed_tools() -> TestResult {
    let temp = TempDir::new("tasks")?;
    let journal_path = temp.path().join("journal.jsonl");
    let config = SupervisorConfig { journal: Some(journal_path.clone()), ..SupervisorConfig::default() };
    let supervisor = Arc::new(Supervisor::with_config(config)?);
    let server = SocketServer::start(temp.path().join("orch.sock"), Arc::clone(&supervisor))?;
    let mut mcp = McpServer::new(server.path(), DEFAULT_ACTOR);

    let (listed, is_error) = tool_call(&mut mcp, "list_tasks", Json::object(Vec::new()))?;
    assert!(!is_error, "list_tasks is read-only: {listed}");
    assert_eq!(Json::parse(&listed)?.get("tasks").and_then(Json::as_array).map(<[Json]>::len), Some(0));
    assert!(journal_records(&journal_path).is_err(), "a read writes no journal record");

    let (refused, is_error) = tool_call(
        &mut mcp,
        "add_task",
        Json::object(vec![("id", Json::string("U234")), ("title", Json::string("First task"))]),
    )?;
    assert!(is_error && refused.contains("confirmation"), "unconfirmed add_task is refused: {refused}");
    assert!(supervisor.list_tasks()?.is_empty(), "a refused add does not change the list");
    assert!(journal_records(&journal_path).is_err(), "a refused add writes no journal record");

    let (added, is_error) = tool_call(
        &mut mcp,
        "add_task",
        Json::object(vec![
            ("id", Json::string("U234")),
            ("title", Json::string("First task")),
            ("stream", Json::string("dev")),
            ("status", Json::string("queued")),
            ("confirmed", Json::Bool(true)),
        ]),
    )?;
    assert!(!is_error, "a confirmed add_task passes: {added}");
    let added = Json::parse(&added)?;
    let tasks = added.get("tasks").and_then(Json::as_array).ok_or("missing tasks")?;
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks.first().and_then(|task| task.get("id")).and_then(Json::as_str), Some("U234"));
    assert_eq!(tasks.first().and_then(|task| task.get("stream")).and_then(Json::as_str), Some("dev"));
    assert_eq!(tasks.first().and_then(|task| task.get("status")).and_then(Json::as_str), Some("queued"));

    let (added, is_error) = tool_call(
        &mut mcp,
        "add_task",
        Json::object(vec![
            ("id", Json::string("I32")),
            ("title", Json::string("Second task")),
            ("stream", Json::Null),
            ("position", Json::integer(0)),
            ("confirmed", Json::Bool(true)),
        ]),
    )?;
    assert!(!is_error, "a task can be inserted at a position with no stream group: {added}");
    let added = Json::parse(&added)?;
    let ids: Vec<&str> = added
        .get("tasks")
        .and_then(Json::as_array)
        .into_iter()
        .flatten()
        .filter_map(|task| task.get("id").and_then(Json::as_str))
        .collect();
    assert_eq!(ids, vec!["I32", "U234"], "the ordered list puts I32 on top");

    let (refused, is_error) = tool_call(
        &mut mcp,
        "update_task",
        Json::object(vec![
            ("id", Json::string("U234")),
            ("status", Json::string("done")),
            ("confirmed", Json::Bool(false)),
        ]),
    )?;
    assert!(is_error && refused.contains("confirmation"), "unconfirmed update_task is refused: {refused}");

    let (active, is_error) = tool_call(
        &mut mcp,
        "update_task",
        Json::object(vec![
            ("id", Json::string("U234")),
            ("status", Json::string("active")),
            ("confirmed", Json::Bool(true)),
        ]),
    )?;
    assert!(!is_error, "a task can be marked active: {active}");
    let active = Json::parse(&active)?;
    let active_status = active
        .get("tasks")
        .and_then(Json::as_array)
        .and_then(|tasks| tasks.iter().find(|task| task.get("id").and_then(Json::as_str) == Some("U234")))
        .and_then(|task| task.get("status"))
        .and_then(Json::as_str);
    assert_eq!(active_status, Some("active"), "the active status round-trips through MCP");

    let (updated, is_error) = tool_call(
        &mut mcp,
        "update_task",
        Json::object(vec![
            ("id", Json::string("U234")),
            ("title", Json::string("First task done")),
            ("status", Json::string("done")),
            ("position", Json::integer(0)),
            ("confirmed", Json::Bool(true)),
        ]),
    )?;
    assert!(!is_error, "a confirmed update_task passes: {updated}");
    let updated = Json::parse(&updated)?;
    let tasks = updated.get("tasks").and_then(Json::as_array).ok_or("missing tasks")?;
    assert_eq!(tasks.first().and_then(|task| task.get("id")).and_then(Json::as_str), Some("U234"));
    assert_eq!(tasks.first().and_then(|task| task.get("title")).and_then(Json::as_str), Some("First task done"));
    assert_eq!(tasks.first().and_then(|task| task.get("status")).and_then(Json::as_str), Some("done"));

    let (cleared, is_error) = tool_call(
        &mut mcp,
        "update_task",
        Json::object(vec![("id", Json::string("U234")), ("stream", Json::Null), ("confirmed", Json::Bool(true))]),
    )?;
    assert!(!is_error, "stream null clears the group: {cleared}");
    let cleared = Json::parse(&cleared)?;
    assert_eq!(
        cleared
            .get("tasks")
            .and_then(Json::as_array)
            .and_then(|tasks| tasks.first())
            .and_then(|task| task.get("stream")),
        Some(&Json::Null),
        "a null stream clears the group"
    );

    let (refused, is_error) = tool_call(&mut mcp, "remove_task", Json::object(vec![("id", Json::string("I32"))]))?;
    assert!(is_error && refused.contains("confirmation"), "unconfirmed remove_task is refused: {refused}");
    let (removed, is_error) = tool_call(
        &mut mcp,
        "remove_task",
        Json::object(vec![("id", Json::string("I32")), ("confirmed", Json::Bool(true))]),
    )?;
    assert!(!is_error, "a confirmed remove_task passes: {removed}");
    assert_eq!(supervisor.list_tasks()?.len(), 1);

    let records = journal_records(&journal_path)?;
    assert_eq!(records.len(), 6, "add, add, three updates and remove are journaled");
    for record in &records {
        assert_eq!(record.get("type").and_then(Json::as_str), Some("task"));
        assert_eq!(record.get("actor").and_then(Json::as_str), Some(DEFAULT_ACTOR));
    }
    Ok(())
}
