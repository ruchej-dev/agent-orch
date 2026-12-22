use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use orch_core::json::Json;
use orch_core::{AgentEvent, AgentUsage, ModelChoice, PermissionRequest, Status, StreamKey};
use orch_supervisor::fake::{FakeBackend, FakeCall};
use orch_supervisor::{
    SendCommand, SendOutcome, SocketServer, StreamSpec, Supervisor, SupervisorConfig, WorkspaceConfig,
};

type TestResult = Result<(), Box<dyn Error>>;

static NEXT: AtomicU64 = AtomicU64::new(0);

struct TempRoot {
    path: PathBuf,
}

impl TempRoot {
    fn new(name: &str) -> Result<Self, Box<dyn Error>> {
        let unique = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("orch-restart-{name}-{}-{unique}", std::process::id()));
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

fn key(text: &str) -> Result<StreamKey, Box<dyn Error>> {
    Ok(StreamKey::new(text)?)
}

fn model(provider: &str, name: &str) -> ModelChoice {
    ModelChoice { provider: Some(provider.to_owned()), model: name.to_owned() }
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

fn wait_status(supervisor: &Supervisor, key: &StreamKey, expected: Status) -> Result<(), Box<dyn Error>> {
    wait_for(
        || supervisor.stream(key).is_ok_and(|view| view.status == expected),
        &format!("stream `{key}` to become {}", expected.word()),
    )
}

fn wait_started(supervisor: &Supervisor, key: &StreamKey) -> Result<(), Box<dyn Error>> {
    wait_for(
        || {
            supervisor
                .recent_events(key, None)
                .is_ok_and(|events| events.iter().any(|logged| matches!(logged.event, AgentEvent::Started { .. })))
        },
        &format!("stream `{key}` to start"),
    )
}

fn journal_records(path: &Path) -> Result<Vec<Json>, Box<dyn Error>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut records = Vec::new();
    for line in text.lines() {
        records.push(Json::parse(line)?);
    }
    Ok(records)
}

fn permission(id: &str) -> PermissionRequest {
    PermissionRequest {
        id: id.to_owned(),
        title: "Run a command?".to_owned(),
        detail: "cargo test".to_owned(),
        options: vec!["Allow once".to_owned(), "Deny".to_owned()],
    }
}

#[test]
fn two_streams_survive_a_restart_with_labels_models_logs_and_resume_or_relaunch() -> TestResult {
    let temp = TempRoot::new("survive")?;
    let dev_dir = temp.path().join("dev");
    let qa_dir = temp.path().join("qa");
    std::fs::create_dir_all(&dev_dir)?;
    std::fs::create_dir_all(&qa_dir)?;
    let state_dir = temp.path().join(".orch");
    let journal_path = state_dir.join("journal.jsonl");
    let dev = key("dev")?;
    let qa = key("qa")?;

    let config = SupervisorConfig {
        state_dir: Some(state_dir.clone()),
        journal: Some(journal_path.clone()),
        ..SupervisorConfig::default()
    };
    let first = Supervisor::with_config(config.clone())?;
    let (resuming_backend, resuming_control) = FakeBackend::new();
    resuming_control.enable_resume();
    let (plain_backend, plain_control) = FakeBackend::new();
    first.register_backend("resuming", Box::new(resuming_backend))?;
    first.register_backend("plain", Box::new(plain_backend))?;
    first.add_stream(StreamSpec::new(dev.clone(), &dev_dir, "resuming", model("p", "m1")).with_label("development"))?;
    first.add_stream(StreamSpec::new(qa.clone(), &qa_dir, "plain", model("q", "m2")).with_label("qa work"))?;
    wait_started(&first, &dev)?;
    wait_started(&first, &qa)?;

    let switched = ModelChoice { provider: Some("r".to_owned()), model: "m3".to_owned() };
    first.set_model(&dev, switched.clone())?;
    assert_eq!(first.stream(&dev)?.model, switched);

    assert_eq!(first.send(&dev, SendCommand::Prompt("work".to_owned()))?, SendOutcome::Started);
    assert!(resuming_control.emit(&dev, AgentEvent::Permission(permission("r1"))));
    wait_for(|| first.open_permissions().is_ok_and(|queue| queue.len() == 1), "dev permission in queue")?;
    first.answer(&dev, orch_core::PermissionAnswer { request_id: "r1".to_owned(), choice: "Allow once".to_owned() })?;
    assert!(resuming_control.emit(&dev, AgentEvent::TurnEnded));
    wait_status(&first, &dev, Status::Idle)?;
    assert!(resuming_control.emit(&dev, AgentEvent::Message { text: "dev log line".to_owned() }));
    assert!(plain_control.emit(&qa, AgentEvent::Message { text: "qa log line".to_owned() }));
    wait_for(
        || {
            first.recent_events(&dev, None).is_ok_and(|events| {
                events.iter().any(|logged| logged.event == AgentEvent::Message { text: "dev log line".to_owned() })
            })
        },
        "dev log line persisted",
    )?;
    wait_for(
        || {
            first.recent_events(&qa, None).is_ok_and(|events| {
                events.iter().any(|logged| logged.event == AgentEvent::Message { text: "qa log line".to_owned() })
            })
        },
        "qa log line persisted",
    )?;
    assert!(resuming_control.emit(
        &dev,
        AgentEvent::Usage(AgentUsage {
            input: 1_000,
            output: 2_000,
            cache_read: 9_000,
            cache_write: 0,
            total_tokens: 500_000,
            cost_micros: 389_000,
            context_window: Some(1_000_000),
            auto_compact: Some(true),
        })
    ));
    wait_for(|| first.stream(&dev).is_ok_and(|view| view.usage.context_tokens == 500_000), "dev usage persisted")?;
    assert_eq!(journal_records(&journal_path)?.len(), 1, "the permission answer is journaled");
    let dev_log_path = state_dir.join("logs/dev.jsonl");
    let dev_snapshot_path = state_dir.join("streams/dev.json");
    let qa_snapshot_path = state_dir.join("streams/qa.json");
    assert!(dev_snapshot_path.is_file() && qa_snapshot_path.is_file(), "each stream has a config snapshot");
    let log_before = std::fs::read_to_string(&dev_log_path)?;
    assert!(log_before.contains("dev log line"), "the event log is on disk");
    drop(first);

    let second = Supervisor::with_config(config)?;
    let restored = second.list_streams()?;
    assert_eq!(restored.len(), 2, "both streams are rebuilt before any backend is registered");
    let restored_dev = restored.first().ok_or("missing dev")?;
    let restored_qa = restored.get(1).ok_or("missing qa")?;
    assert_eq!(restored_dev.key, dev);
    assert_eq!(restored_dev.label.as_deref(), Some("development"));
    assert_eq!(restored_dev.model, switched);
    assert_eq!(restored_dev.status, Status::Resuming);
    assert_eq!(restored_dev.usage.input, 1_000);
    assert_eq!(restored_dev.usage.output, 2_000);
    assert_eq!(restored_dev.usage.cache_read, 9_000);
    assert_eq!(restored_dev.usage.cache_hit_tenths, Some(900));
    assert_eq!(restored_dev.usage.context_tokens, 500_000);
    assert_eq!(restored_dev.usage.context_window, Some(1_000_000));
    assert!(restored_dev.usage.auto_compact);
    assert_eq!(restored_dev.usage.cost_micros, 389_000);
    assert_eq!(restored_qa.key, qa);
    assert_eq!(restored_qa.label.as_deref(), Some("qa work"));
    assert_eq!(restored_qa.model, model("q", "m2"));
    assert_eq!(restored_qa.status, Status::Resuming);
    let restored_log = second.recent_events(&dev, None)?;
    assert!(
        restored_log.iter().any(|logged| logged.event == AgentEvent::Message { text: "dev log line".to_owned() }),
        "the stream log is rebuilt from disk"
    );
    assert!(
        restored_log
            .iter()
            .any(|logged| logged.event == AgentEvent::Prompt { sent_by: "person".to_owned(), text: "work".to_owned() }),
        "the person's prompt survives the restart"
    );
    assert!(
        second
            .recent_events(&qa, None)?
            .iter()
            .any(|logged| logged.event == AgentEvent::Message { text: "qa log line".to_owned() }),
        "the second stream log is rebuilt too"
    );

    let (resuming_backend2, resuming_control2) = FakeBackend::new();
    resuming_control2.enable_resume();
    let (plain_backend2, plain_control2) = FakeBackend::new();
    second.register_backend("resuming", Box::new(resuming_backend2))?;
    second.register_backend("plain", Box::new(plain_backend2))?;
    wait_status(&second, &dev, Status::Idle)?;
    wait_status(&second, &qa, Status::Idle)?;
    let dev_launches = resuming_control2.launches(&dev);
    assert_eq!(dev_launches.len(), 1, "the resuming stream relaunches once");
    let dev_launch = dev_launches.first().ok_or("missing dev launch")?;
    assert_eq!(dev_launch.resume.as_deref(), Some("fake:dev"), "a resume-capable backend gets its session reference");
    assert_eq!(dev_launch.model, switched, "the stored model profile is passed at launch");
    let qa_launches = plain_control2.launches(&qa);
    assert_eq!(qa_launches.len(), 1, "the non-resuming stream relaunches once");
    let qa_launch = qa_launches.first().ok_or("missing qa launch")?;
    assert_eq!(qa_launch.resume, None, "a backend without resume support is relaunched fresh");
    assert_eq!(qa_launch.model, model("q", "m2"));
    let log_after = std::fs::read_to_string(&dev_log_path)?;
    assert!(log_after.starts_with(&log_before), "the event log is append-only across the restart");
    assert!(
        second
            .recent_events(&dev, None)?
            .iter()
            .any(|logged| logged.event == AgentEvent::Message { text: "dev log line".to_owned() }),
        "old events stay in the ring after the relaunch"
    );

    let records = journal_records(&journal_path)?;
    assert_eq!(records.len(), 1, "the permission journal survives the restart");
    let record = records.first().ok_or("missing journal record")?;
    assert_eq!(record.get("request_id").and_then(Json::as_str), Some("r1"));
    assert_eq!(record.get("choice").and_then(Json::as_str), Some("Allow once"));

    assert_eq!(second.send(&qa, SendCommand::Prompt("after restart".to_owned()))?, SendOutcome::Started);
    assert_eq!(plain_control2.calls(&qa).first(), Some(&FakeCall::Prompt("after restart".to_owned())));
    assert!(plain_control2.emit(&qa, AgentEvent::Permission(permission("r2"))));
    wait_for(|| second.open_permissions().is_ok_and(|queue| queue.len() == 1), "qa permission after restart")?;
    second.answer_by(
        &qa,
        "chief-agent",
        orch_core::PermissionAnswer { request_id: "r2".to_owned(), choice: "Deny".to_owned() },
    )?;
    let records = journal_records(&journal_path)?;
    assert_eq!(records.len(), 2, "new decisions append to the same journal");
    assert_eq!(records.get(1).and_then(|record| record.get("answered_by")).and_then(Json::as_str), Some("chief-agent"));
    Ok(())
}

#[test]
fn a_missing_workdir_is_a_named_error_while_the_other_streams_work() -> TestResult {
    let temp = TempRoot::new("missing-dir")?;
    let ok_dir = temp.path().join("ok");
    let gone_dir = temp.path().join("gone");
    std::fs::create_dir_all(&ok_dir)?;
    std::fs::create_dir_all(&gone_dir)?;
    let state_dir = temp.path().join(".orch");
    let config = SupervisorConfig { state_dir: Some(state_dir), ..SupervisorConfig::default() };
    let dev = key("dev")?;
    let gone = key("gone")?;
    {
        let first = Supervisor::with_config(config.clone())?;
        let (backend, control) = FakeBackend::new();
        first.register_backend("fake", Box::new(backend))?;
        first.add_stream(StreamSpec::new(dev.clone(), &ok_dir, "fake", model("p", "m1")))?;
        first.add_stream(StreamSpec::new(gone.clone(), &gone_dir, "fake", model("p", "m2")))?;
        wait_started(&first, &dev)?;
        wait_started(&first, &gone)?;
        assert!(control.emit(&gone, AgentEvent::Message { text: "before deletion".to_owned() }));
        wait_for(
            || {
                first.recent_events(&gone, None).is_ok_and(|events| {
                    events
                        .iter()
                        .any(|logged| logged.event == AgentEvent::Message { text: "before deletion".to_owned() })
                })
            },
            "gone stream log written",
        )?;
    }
    std::fs::remove_dir(&gone_dir)?;

    let second = Supervisor::with_config(config)?;
    let (backend, control) = FakeBackend::new();
    second.register_backend("fake", Box::new(backend))?;
    wait_status(&second, &dev, Status::Idle)?;
    wait_status(&second, &gone, Status::Crashed)?;
    let listed = second.list_streams()?;
    assert_eq!(listed.len(), 2, "the stream with the missing workdir is not dropped silently");
    let gone_view = second.stream(&gone)?;
    assert_eq!(gone_view.status, Status::Crashed);
    let errors = second.recent_events(&gone, None)?;
    let message = errors
        .iter()
        .find_map(|logged| match &logged.event {
            AgentEvent::Failed { message } => Some(message.clone()),
            _ => None,
        })
        .ok_or("missing workdir must be reported as a Failed event")?;
    assert!(
        message.contains("gone")
            && message.contains("no longer exists")
            && message.contains(&gone_dir.display().to_string()),
        "the error names the stream and the missing workdir: {message}"
    );
    assert!(
        errors.iter().any(|logged| logged.event == AgentEvent::Message { text: "before deletion".to_owned() }),
        "the failed stream keeps its previous log"
    );
    let restart_error = second.restart(&gone).err().map(|error| error.0).unwrap_or_default();
    assert!(
        restart_error.contains("gone")
            && restart_error.contains("no longer exists")
            && restart_error.contains(&gone_dir.display().to_string()),
        "restarting a missing-workdir stream names the stream and path: {restart_error}"
    );
    assert_eq!(second.stream(&gone)?.status, Status::Crashed);
    assert_eq!(second.send(&dev, SendCommand::Prompt("still works".to_owned()))?, SendOutcome::Started);
    assert_eq!(control.calls(&dev), vec![FakeCall::Prompt("still works".to_owned())]);
    second.set_model(&dev, ModelChoice { provider: Some("p".to_owned()), model: "m9".to_owned() })?;
    assert_eq!(second.stream(&dev)?.model, model("p", "m9"));
    Ok(())
}

#[test]
fn the_snapshot_state_works_with_the_socket_and_workspace_config() -> TestResult {
    let temp = TempRoot::new("socket")?;
    let workdir = temp.path().join("work");
    std::fs::create_dir_all(&workdir)?;
    let state_dir = temp.path().join(".orch");
    let config = SupervisorConfig { state_dir: Some(state_dir), ..SupervisorConfig::default() };
    let supervisor = Arc::new(Supervisor::with_config(config)?);
    let (backend, control) = FakeBackend::new();
    supervisor.register_backend("fake", Box::new(backend))?;
    let workspace = WorkspaceConfig::parse(&format!(
        "{{ \"streams\": [ {{ \"key\": \"dev\", \"workdir\": \"{}\", \"label\": \"development\", \"backend\": \"fake\", \"model\": {{ \"provider\": \"p\", \"model\": \"m1\" }} }} ] }}",
        workdir.display()
    ))?;
    supervisor.add_streams(&workspace)?;
    let dev = key("dev")?;
    wait_started(&supervisor, &dev)?;
    let server = SocketServer::start(temp.path().join("orch.sock"), Arc::clone(&supervisor))?;
    let mut client = orch_supervisor::SocketClient::connect(server.path())?;
    let listed = client
        .request(Json::object(vec![("command", Json::string("get_stream_status")), ("stream", Json::string("dev"))]))?;
    assert_eq!(listed.get("status").and_then(Json::as_str), Some("idle"));
    assert!(control.calls(&dev).is_empty());
    Ok(())
}

#[test]
fn non_chief_streams_restore_sleeping_while_the_chief_restores_running() -> TestResult {
    let temp = TempRoot::new("sleep-restore")?;
    let state_dir = temp.path().join(".orch");
    let chief = key("chief")?;
    let dev = key("dev")?;
    let config = SupervisorConfig {
        state_dir: Some(state_dir.clone()),
        chief: Some(chief.clone()),
        ..SupervisorConfig::default()
    };
    let dev_dir = temp.path().join("dev");
    let chief_dir = temp.path().join("chief");
    std::fs::create_dir_all(&dev_dir)?;
    std::fs::create_dir_all(&chief_dir)?;
    let first = Supervisor::with_config(config.clone())?;
    let (first_backend, first_control) = FakeBackend::new();
    first.register_backend("fake", Box::new(first_backend))?;
    first.add_stream(StreamSpec::new(dev.clone(), &dev_dir, "fake", model("p", "m1")))?;
    first.add_stream(StreamSpec::new(chief.clone(), &chief_dir, "fake", model("p", "m2")))?;
    wait_status(&first, &chief, Status::Idle)?;
    assert_eq!(first.stream(&dev)?.status, Status::Sleeping);
    assert!(first_control.launches(&dev).is_empty(), "dev starts without a process");
    assert_eq!(first_control.launches(&chief).len(), 1, "the chief launches immediately");
    drop(first);

    let second = Supervisor::with_config(config)?;
    assert_eq!(second.stream(&dev)?.status, Status::Sleeping, "the restored non-chief stream stays sleeping");
    assert_eq!(second.stream(&chief)?.status, Status::Resuming, "the restored chief resumes");
    let (backend, control) = FakeBackend::new();
    control.enable_resume();
    second.register_backend("fake", Box::new(backend))?;
    wait_status(&second, &chief, Status::Idle)?;
    assert!(control.launches(&dev).is_empty(), "registering the backend does not wake sleeping streams");
    assert_eq!(control.launches(&chief).len(), 1, "only the chief relaunches on restore");
    assert_eq!(second.send(&dev, SendCommand::Prompt("wake".to_owned()))?, SendOutcome::Started);
    assert_eq!(control.launches(&dev).len(), 1, "the first prompt wakes the restored sleeping stream");
    Ok(())
}
