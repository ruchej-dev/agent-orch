use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use orch_core::json::Json;
use orch_core::{Status, StreamKey};
use orch_mcp::AssistantServer;
use orch_supervisor::fake::{FakeBackend, FakeCall};
use orch_supervisor::{SocketServer, Supervisor, SupervisorConfig, WorkspaceConfig};

type TestResult = Result<(), Box<dyn Error>>;

static NEXT: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(name: &str) -> Result<Self, Box<dyn Error>> {
        let unique = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("orch-mcp-assistant-{name}-{}-{unique}", std::process::id()));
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

fn call(server: &mut AssistantServer, request: Json) -> Result<Json, Box<dyn Error>> {
    let line = request.to_json_string();
    let response = server.handle_line(&line).ok_or("the MCP server returned no response")?;
    Ok(Json::parse(&response)?)
}

fn tool_call(server: &mut AssistantServer, name: &str, arguments: Json) -> Result<(String, bool), Box<dyn Error>> {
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
fn assistant_mcp_exposes_only_confirmed_send_to_chief_and_journals_the_handoff() -> TestResult {
    let temp = TempDir::new("handoff")?;
    let chief_dir = temp.path().join("chief");
    let assistant_dir = temp.path().join("assistant");
    std::fs::create_dir_all(&chief_dir)?;
    std::fs::create_dir_all(&assistant_dir)?;
    let journal = temp.path().join("journal.jsonl");
    let chief = StreamKey::new("chief")?;
    let config =
        SupervisorConfig { journal: Some(journal.clone()), chief: Some(chief.clone()), ..SupervisorConfig::default() };
    let supervisor = Arc::new(Supervisor::with_config(config)?);
    let (backend, control) = FakeBackend::new();
    supervisor.register_backend("fake", Box::new(backend))?;
    let workspace = WorkspaceConfig::parse(&format!(
        r#"{{ "streams": [
            {{ "key": "chief", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m1" }} }},
            {{ "key": "assistant", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m2" }} }}
        ] }}"#,
        chief_dir.display(),
        assistant_dir.display()
    ))?;
    supervisor.add_streams(&workspace)?;
    wait_for(|| supervisor.stream(&chief).is_ok_and(|view| view.status == Status::Idle), "chief idle")?;
    let server = SocketServer::start(temp.path().join("orch.sock"), Arc::clone(&supervisor))?;
    let mut mcp = AssistantServer::new(server.path(), "chief", "assistant");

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
    assert_eq!(tools, vec!["send_to_chief"], "the assistant sees only its handoff tool");

    let (refused, is_error) = tool_call(
        &mut mcp,
        "send_to_chief",
        Json::object(vec![("text", Json::string("an idea")), ("confirmed", Json::Bool(false))]),
    )?;
    assert!(is_error && refused.contains("confirmation"), "unconfirmed handoff is refused: {refused}");
    assert!(!control.calls(&chief).iter().any(|call| matches!(call, FakeCall::Prompt(text) if text == "an idea")));
    assert!(!journal.exists(), "a refused handoff writes no journal record");

    let (sent, is_error) = tool_call(
        &mut mcp,
        "send_to_chief",
        Json::object(vec![("text", Json::string("an idea")), ("confirmed", Json::Bool(true))]),
    )?;
    assert!(!is_error, "a confirmed handoff passes: {sent}");
    assert!(
        control.calls(&chief).iter().any(|call| matches!(call, FakeCall::Prompt(text) if text == "an idea")),
        "the brief reaches the chief prompt"
    );
    let text = std::fs::read_to_string(&journal)?;
    assert!(text.contains("\"sent_by\":\"assistant\""), "the handoff is journaled under the assistant: {text}");

    let (unknown, is_error) = tool_call(&mut mcp, "list_streams", Json::object(Vec::new()))?;
    assert!(is_error && unknown.contains("unknown tool"), "the assistant cannot inspect streams: {unknown}");
    Ok(())
}
