use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use orch_backend::{LaunchSpec, PermissionProfile};
use orch_core::{AgentEvent, ModelChoice, Status, StreamKey};
use orch_supervisor::fake::{FakeBackend, FakeCall};
use orch_supervisor::{
    SendCommand, Supervisor, SupervisorConfig, ToolServer, WorkspaceConfig, assistant_system_prompt, ensure_assistant,
};

type TestResult = Result<(), Box<dyn Error>>;

static NEXT: AtomicU64 = AtomicU64::new(0);

struct TempRoot {
    path: PathBuf,
}

impl TempRoot {
    fn new(name: &str) -> Result<Self, Box<dyn Error>> {
        let unique = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("orch-assistant-{name}-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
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

fn model(name: &str) -> ModelChoice {
    ModelChoice { provider: Some("p".to_owned()), model: name.to_owned() }
}

#[test]
fn ensure_assistant_creates_its_workdir_and_scratch_and_prompt_covers_the_role() -> TestResult {
    let temp = TempRoot::new("ensure")?;
    let mut workspace = WorkspaceConfig::parse(
        r#"{ "streams": [
            { "key": "dev", "workdir": "/tmp/dev", "backend": "fake", "model": { "provider": "p", "model": "m1" } }
        ] }"#,
    )?;
    let key = ensure_assistant(&mut workspace, temp.path())?;
    assert_eq!(key.as_str(), "assistant");
    assert_eq!(workspace.assistant, Some(key.clone()));
    let spec = workspace.streams.iter().find(|spec| spec.key == key).ok_or("missing assistant stream")?;
    assert_eq!(spec.backend, "fake");
    assert_eq!(spec.model, model("m1"));
    assert_eq!(spec.label, None);
    assert!(spec.workdir.starts_with(temp.path()));
    assert!(spec.workdir.join("tmp").is_dir(), "the scratch directory exists");
    let before = workspace.streams.len();
    assert_eq!(ensure_assistant(&mut workspace, temp.path())?, key);
    assert_eq!(workspace.streams.len(), before, "the assistant stream is added once");

    let prompt = assistant_system_prompt(&workspace, temp.path());
    assert!(prompt.contains("assistant"), "role is named: {prompt}");
    assert!(prompt.contains("send_to_chief"), "handoff tool is named: {prompt}");
    assert!(prompt.contains("never modify"), "read-only project rule is stated: {prompt}");
    assert!(prompt.contains("tmp"), "scratch directory is named: {prompt}");
    assert!(prompt.contains("know nothing about other streams"), "isolation is stated: {prompt}");
    Ok(())
}

#[test]
fn assistant_stream_gets_its_tool_server_prompt_and_profile_and_does_not_wake_the_chief() -> TestResult {
    let temp = TempRoot::new("wake")?;
    let dev_dir = temp.path().join("dev");
    let chief_dir = temp.path().join("chief");
    let assistant_dir = temp.path().join("assistant");
    for dir in [&dev_dir, &chief_dir, &assistant_dir] {
        std::fs::create_dir_all(dir)?;
    }
    let journal = temp.path().join("journal.jsonl");
    let chief = StreamKey::new("chief")?;
    let dev = StreamKey::new("dev")?;
    let assistant = StreamKey::new("assistant")?;
    let tool_server = ToolServer {
        name: "orch".to_owned(),
        command: PathBuf::from("/usr/local/bin/orch"),
        args: vec!["mcp".to_owned()],
    };
    let assistant_server = ToolServer {
        name: "orch".to_owned(),
        command: PathBuf::from("/usr/local/bin/orch"),
        args: vec!["mcp".to_owned(), "--assistant".to_owned(), "--chief".to_owned(), "chief".to_owned()],
    };
    let config = SupervisorConfig {
        chief: Some(chief.clone()),
        assistant: Some(assistant.clone()),
        tool_server: Some(tool_server.clone()),
        assistant_tool_server: Some(assistant_server.clone()),
        assistant_instructions: Some("assistant role".to_owned()),
        chief_instructions: Some("chief role".to_owned()),
        journal: Some(journal.clone()),
        ..SupervisorConfig::default()
    };
    let supervisor = Supervisor::with_config(config)?;
    let (backend, control) = FakeBackend::new();
    supervisor.register_backend("fake", Box::new(backend))?;
    let workspace = WorkspaceConfig::parse(&format!(
        r#"{{ "streams": [
            {{ "key": "dev", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m1" }} }},
            {{ "key": "chief", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m2" }} }},
            {{ "key": "assistant", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m3" }} }}
        ] }}"#,
        dev_dir.display(),
        chief_dir.display(),
        assistant_dir.display()
    ))?;
    supervisor.add_streams(&workspace)?;
    wait_for(|| supervisor.stream(&chief).is_ok_and(|view| view.status == Status::Idle), "chief idle")?;
    wait_for(|| supervisor.stream(&dev).is_ok_and(|view| view.status == Status::Sleeping), "dev sleeping")?;
    assert_eq!(supervisor.stream(&assistant)?.status, Status::Sleeping, "assistant starts asleep");
    let chief_launch: LaunchSpec = control.launches(&chief).first().cloned().ok_or("chief launch")?;
    assert_eq!(chief_launch.permission_profile, PermissionProfile::Chief);
    assert_eq!(chief_launch.tool_server, Some(tool_server));

    assert_eq!(
        supervisor.send(&assistant, SendCommand::Prompt("think about it".to_owned()))?,
        orch_supervisor::SendOutcome::Started
    );
    let launch: LaunchSpec = control.launches(&assistant).first().cloned().ok_or("assistant launch")?;
    assert_eq!(launch.tool_server, Some(assistant_server), "assistant gets its restricted tool server");
    assert_eq!(launch.instructions.as_deref(), Some("assistant role"));
    assert_eq!(launch.permission_profile, PermissionProfile::Assistant);
    assert_eq!(control.calls(&assistant), vec![FakeCall::Prompt("think about it".to_owned())]);

    let chief_calls_before = control.calls(&chief).len();
    assert!(control.emit(&assistant, AgentEvent::TurnEnded));
    wait_for(|| supervisor.stream(&assistant).is_ok_and(|view| view.status == Status::Idle), "assistant idle")?;
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(control.calls(&chief).len(), chief_calls_before, "the assistant's turn does not wake the chief");

    assert_eq!(supervisor.send(&dev, SendCommand::Prompt("work".to_owned()))?, orch_supervisor::SendOutcome::Started);
    let dev_calls_before = control.calls(&chief).len();
    assert!(control.emit(&dev, AgentEvent::TurnEnded));
    wait_for(|| control.calls(&chief).len() > dev_calls_before, "chief woken by dev turn end")?;
    Ok(())
}

#[test]
fn assistant_handoff_prompts_the_chief_and_journals_the_assistant_actor() -> TestResult {
    let temp = TempRoot::new("handoff")?;
    let chief_dir = temp.path().join("chief");
    let assistant_dir = temp.path().join("assistant");
    for dir in [&chief_dir, &assistant_dir] {
        std::fs::create_dir_all(dir)?;
    }
    let journal = temp.path().join("journal.jsonl");
    let chief = StreamKey::new("chief")?;
    let assistant = StreamKey::new("assistant")?;
    let config = SupervisorConfig {
        chief: Some(chief.clone()),
        assistant: Some(assistant.clone()),
        journal: Some(journal.clone()),
        ..SupervisorConfig::default()
    };
    let supervisor = Supervisor::with_config(config)?;
    let (backend, control) = FakeBackend::new();
    supervisor.register_backend("fake", Box::new(backend))?;
    let workspace = WorkspaceConfig::parse(&format!(
        r#"{{ "streams": [
            {{ "key": "chief", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m2" }} }},
            {{ "key": "assistant", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m3" }} }}
        ] }}"#,
        chief_dir.display(),
        assistant_dir.display()
    ))?;
    supervisor.add_streams(&workspace)?;
    wait_for(|| supervisor.stream(&chief).is_ok_and(|view| view.status == Status::Idle), "chief idle")?;
    supervisor.send_by(&chief, "assistant", SendCommand::Prompt("idea brief".to_owned()))?;
    assert!(
        control.calls(&chief).iter().any(|call| matches!(call, FakeCall::Prompt(text) if text == "idea brief")),
        "the handoff reaches the chief"
    );
    let text = std::fs::read_to_string(&journal)?;
    assert!(text.contains("\"sent_by\":\"assistant\""), "the handoff is journaled under the assistant: {text}");
    Ok(())
}
