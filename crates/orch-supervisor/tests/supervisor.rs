use std::sync::mpsc::Receiver;
use std::time::Duration;

use orch_core::json::Json;

use orch_core::{
    AgentEvent, AgentUsage, ModelChoice, PermissionAnswer, PermissionRequest, REASONING_BUFFER_CHAR_LIMIT, Status,
    StreamKey,
};
use orch_supervisor::PermissionRules;
use orch_supervisor::fake::{FakeBackend, FakeCall, FakeControl};
use orch_supervisor::{
    ModelCatalog, SendCommand, SendOutcome, StreamSpec, StreamView, Supervisor, SupervisorConfig, SupervisorError,
    SupervisorEvent, TOOL_SERVER_NAME, ToolServer, WorkspaceConfig,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn key(text: &str) -> Result<StreamKey, Box<dyn std::error::Error>> {
    Ok(StreamKey::new(text)?)
}

fn model(name: &str) -> ModelChoice {
    ModelChoice { provider: Some("test-provider".to_owned()), model: name.to_owned() }
}

fn spec(key_text: &str, workdir: &str, model_name: &str) -> Result<StreamSpec, Box<dyn std::error::Error>> {
    Ok(StreamSpec::new(key(key_text)?, workdir, "fake", model(model_name)))
}

fn setup(config: SupervisorConfig) -> Result<(Supervisor, FakeControl), Box<dyn std::error::Error>> {
    for dir in ["/tmp/dev", "/tmp/qa", "/tmp/chief", "/tmp/bad"] {
        std::fs::create_dir_all(dir)?;
    }
    let supervisor = Supervisor::with_config(config)?;
    let (backend, control) = FakeBackend::new();
    supervisor.register_backend("fake", Box::new(backend))?;
    Ok((supervisor, control))
}

fn wait_for_status(
    events: &Receiver<SupervisorEvent>,
    key: &StreamKey,
    expected: Status,
) -> Result<(), SupervisorError> {
    loop {
        match events.recv_timeout(Duration::from_secs(2)) {
            Ok(SupervisorEvent::StatusChanged { key: changed, status }) if &changed == key && status == expected => {
                return Ok(());
            }
            Ok(_) => {}
            Err(_) => {
                return Err(SupervisorError::new(format!(
                    "timed out waiting for stream `{key}` to become {}",
                    expected.word()
                )));
            }
        }
    }
}

fn wait_for_agent_seq(events: &Receiver<SupervisorEvent>, key: &StreamKey, seq: u64) -> Result<(), SupervisorError> {
    loop {
        match events.recv_timeout(Duration::from_secs(2)) {
            Ok(SupervisorEvent::Agent { key: from, seq: got, .. }) if &from == key && got >= seq => return Ok(()),
            Ok(_) => {}
            Err(_) => {
                return Err(SupervisorError::new(format!("timed out waiting for stream `{key}` event {seq}")));
            }
        }
    }
}

fn wait_for_chief_prompt(control: &FakeControl, chief: &StreamKey, needle: &str) -> Result<(), SupervisorError> {
    for _ in 0..400 {
        if control.calls(chief).iter().any(|call| matches!(call, FakeCall::Prompt(text) if text.contains(needle))) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Err(SupervisorError::new(format!("timed out waiting for a chief prompt containing `{needle}`")))
}

fn wait_for_calls(control: &FakeControl, key: &StreamKey, count: usize) -> Result<(), SupervisorError> {
    for _ in 0..400 {
        if control.calls(key).len() >= count {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Err(SupervisorError::new(format!("timed out waiting for {count} calls on stream `{key}`")))
}

fn prompts(control: &FakeControl, key: &StreamKey) -> Vec<String> {
    control
        .calls(key)
        .into_iter()
        .filter_map(|call| match call {
            FakeCall::Prompt(text) => Some(text),
            _ => None,
        })
        .collect()
}

fn temp_journal(name: &str) -> std::path::PathBuf {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.subsec_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!("orch-supervisor-{name}-{}-{unique}", std::process::id())).join("journal.jsonl")
}

fn permission(id: &str, detail: &str) -> PermissionRequest {
    PermissionRequest {
        id: id.to_owned(),
        title: "Run a command?".to_owned(),
        detail: detail.to_owned(),
        options: vec!["Allow once".to_owned(), "Deny".to_owned()],
    }
}

#[test]
fn two_streams_move_independently_through_idle_working_waiting_and_idle() -> TestResult {
    let (supervisor, control) = setup(SupervisorConfig::default())?;
    let events = supervisor.subscribe()?;

    let config = WorkspaceConfig::parse(
        r#"{ "streams": [
            { "key": "dev", "workdir": "/tmp/dev", "label": "development", "backend": "fake", "model": { "provider": "p", "model": "m1" } },
            { "key": "qa", "workdir": "/tmp/qa", "backend": "fake", "model": { "provider": "p", "model": "m2" } }
        ] }"#,
    )?;
    let added = supervisor.add_streams(&config)?;
    assert_eq!(added.len(), 2);
    let dev = key("dev")?;
    let qa = key("qa")?;
    wait_for_agent_seq(&events, &dev, 1)?;
    wait_for_agent_seq(&events, &qa, 1)?;

    let listed = supervisor.list_streams()?;
    assert_eq!(listed.len(), 2);
    assert_eq!(listed.first().map(|view| &view.key), Some(&dev));
    assert_eq!(listed.get(1).map(|view| &view.key), Some(&qa));
    for view in &listed {
        assert_eq!(view.status, Status::Idle);
        assert_eq!(view.backend, "fake");
        assert_eq!(view.exit_code, None);
        assert_eq!(view.pending_prompts, 0);
        assert!(view.open_permissions.is_empty());
    }
    let dev_view = supervisor.stream(&dev)?;
    let StreamView {
        key: _,
        workdir: _,
        label: _,
        group: _,
        backend: _,
        model: _,
        status: _,
        exit_code: _,
        pending_prompts: _,
        open_permissions: _,
        usage: _,
        thinking_level: _,
        resources: _,
        reasoning: _,
        reasoning_finished: _,
    } = dev_view.clone();
    assert_eq!(dev_view.label.as_deref(), Some("development"));
    assert_eq!(dev_view.model, ModelChoice { provider: Some("p".to_owned()), model: "m1".to_owned() });
    assert_eq!(dev_view.workdir, std::path::PathBuf::from("/tmp/dev"));

    // dev starts working while qa stays idle
    assert_eq!(supervisor.send(&dev, SendCommand::Prompt("first".to_owned()))?, SendOutcome::Started);
    assert_eq!(supervisor.stream(&dev)?.status, Status::Working);
    assert_eq!(supervisor.stream(&qa)?.status, Status::Idle);
    assert_eq!(control.calls(&dev), vec![FakeCall::Prompt("first".to_owned())]);
    assert!(control.calls(&qa).is_empty());
    wait_for_status(&events, &dev, Status::Working)?;

    // dev blocks on a permission request; qa keeps moving
    let request = permission("r1", "cargo test");
    assert!(control.emit(&dev, AgentEvent::Permission(request.clone())));
    wait_for_status(&events, &dev, Status::WaitingForPermission)?;
    let dev_waiting = supervisor.stream(&dev)?;
    assert_eq!(dev_waiting.status, Status::WaitingForPermission);
    assert_eq!(dev_waiting.open_permissions, vec![request]);

    assert_eq!(supervisor.send(&qa, SendCommand::Prompt("other".to_owned()))?, SendOutcome::Started);
    assert_eq!(supervisor.stream(&qa)?.status, Status::Working);
    assert_eq!(control.calls(&qa), vec![FakeCall::Prompt("other".to_owned())]);
    assert_eq!(control.calls(&dev), vec![FakeCall::Prompt("first".to_owned())]);

    assert!(control.emit(&qa, AgentEvent::TurnEnded));
    wait_for_status(&events, &qa, Status::Idle)?;
    assert_eq!(supervisor.stream(&qa)?.status, Status::Idle);
    assert_eq!(supervisor.stream(&dev)?.status, Status::WaitingForPermission);

    // answering dev returns it to working and unblocks only dev
    let answer = PermissionAnswer { request_id: "r1".to_owned(), choice: "Allow once".to_owned() };
    supervisor.answer(&dev, answer.clone())?;
    assert_eq!(supervisor.stream(&dev)?.status, Status::Working);
    assert!(supervisor.stream(&dev)?.open_permissions.is_empty());
    assert_eq!(control.calls(&dev), vec![FakeCall::Prompt("first".to_owned()), FakeCall::Answer(answer)]);
    assert_eq!(supervisor.stream(&qa)?.status, Status::Idle);
    wait_for_status(&events, &dev, Status::Working)?;

    assert!(control.emit(&dev, AgentEvent::Message { text: "done".to_owned() }));
    assert!(control.emit(&dev, AgentEvent::TurnEnded));
    wait_for_status(&events, &dev, Status::Idle)?;
    assert_eq!(supervisor.stream(&dev)?.status, Status::Idle);
    let recent = supervisor.recent_events(&dev, None)?;
    assert!(
        recent.iter().any(|logged| logged.event == AgentEvent::Message { text: "done".to_owned() }),
        "message must be in the recent event ring"
    );
    Ok(())
}

#[test]
fn a_prompt_during_a_turn_is_queued_and_steer_and_abort_reach_the_running_turn() -> TestResult {
    let (supervisor, control) = setup(SupervisorConfig::default())?;
    let events = supervisor.subscribe()?;
    let dev = key("dev")?;
    supervisor.add_stream(spec("dev", "/tmp/dev", "m1")?)?;
    wait_for_agent_seq(&events, &dev, 1)?;

    assert_eq!(supervisor.send(&dev, SendCommand::Prompt("first".to_owned()))?, SendOutcome::Started);
    assert_eq!(supervisor.send(&dev, SendCommand::Prompt("second".to_owned()))?, SendOutcome::Queued);
    assert_eq!(supervisor.stream(&dev)?.pending_prompts, 1);
    assert_eq!(supervisor.send(&dev, SendCommand::Steer("hurry".to_owned()))?, SendOutcome::Steered);
    assert_eq!(supervisor.send(&dev, SendCommand::Abort)?, SendOutcome::Aborted);
    let logged_prompts: Vec<AgentEvent> = supervisor
        .recent_events(&dev, None)?
        .into_iter()
        .map(|logged| logged.event)
        .filter(|event| matches!(event, AgentEvent::Prompt { .. }))
        .collect();
    assert_eq!(
        logged_prompts,
        vec![
            AgentEvent::Prompt { sent_by: "person".to_owned(), text: "first".to_owned() },
            AgentEvent::Prompt { sent_by: "person".to_owned(), text: "second".to_owned() },
            AgentEvent::Prompt { sent_by: "person".to_owned(), text: "hurry".to_owned() },
        ],
        "started, queued and steered messages are logged as they are accepted"
    );
    assert_eq!(
        control.calls(&dev),
        vec![FakeCall::Prompt("first".to_owned()), FakeCall::Steer("hurry".to_owned()), FakeCall::Abort,]
    );

    assert!(control.emit(&dev, AgentEvent::TurnEnded));
    wait_for_status(&events, &dev, Status::Idle)?;
    wait_for_status(&events, &dev, Status::Working)?;
    assert_eq!(supervisor.stream(&dev)?.status, Status::Working);
    assert_eq!(supervisor.stream(&dev)?.pending_prompts, 0);
    assert_eq!(
        control.calls(&dev),
        vec![
            FakeCall::Prompt("first".to_owned()),
            FakeCall::Steer("hurry".to_owned()),
            FakeCall::Abort,
            FakeCall::Prompt("second".to_owned()),
        ]
    );

    assert!(control.emit(&dev, AgentEvent::TurnEnded));
    wait_for_status(&events, &dev, Status::Idle)?;
    let queued_logged = supervisor
        .recent_events(&dev, None)?
        .into_iter()
        .filter(|logged| logged.event == AgentEvent::Prompt { sent_by: "person".to_owned(), text: "second".to_owned() })
        .count();
    assert_eq!(queued_logged, 1, "the queued prompt is logged once, not again on delivery");
    assert_eq!(supervisor.send(&dev, SendCommand::Abort)?, SendOutcome::Idle);
    let steer_error =
        supervisor.send(&dev, SendCommand::Steer("late".to_owned())).err().map(|error| error.0).unwrap_or_default();
    assert!(steer_error.contains("idle"), "error must name the idle state: {steer_error}");
    Ok(())
}

#[test]
fn a_crashed_session_reports_its_exit_code_and_restarts() -> TestResult {
    let (supervisor, control) = setup(SupervisorConfig::default())?;
    let events = supervisor.subscribe()?;
    let dev = key("dev")?;
    supervisor.add_stream(spec("dev", "/tmp/dev", "m1")?)?;
    wait_for_agent_seq(&events, &dev, 1)?;
    assert_eq!(control.launches(&dev).len(), 1);

    assert_eq!(supervisor.send(&dev, SendCommand::Prompt("first".to_owned()))?, SendOutcome::Started);
    assert!(control.emit(&dev, AgentEvent::Exited { code: Some(17) }));
    wait_for_status(&events, &dev, Status::Crashed)?;
    let crashed = supervisor.stream(&dev)?;
    assert_eq!(crashed.status, Status::Crashed);
    assert_eq!(crashed.exit_code, Some(17));

    let prompt_error = supervisor
        .send(&dev, SendCommand::Prompt("while dead".to_owned()))
        .err()
        .map(|error| error.0)
        .unwrap_or_default();
    assert!(prompt_error.contains("crashed"), "error must name the crash: {prompt_error}");
    assert_eq!(control.calls(&dev), vec![FakeCall::Prompt("first".to_owned())]);

    let restarted = supervisor.restart(&dev)?;
    assert_eq!(restarted.status, Status::Idle);
    assert_eq!(restarted.exit_code, None);
    assert_eq!(control.launches(&dev).len(), 2);
    wait_for_status(&events, &dev, Status::Idle)?;

    assert_eq!(supervisor.send(&dev, SendCommand::Prompt("again".to_owned()))?, SendOutcome::Started);
    wait_for_status(&events, &dev, Status::Working)?;
    assert_eq!(control.calls(&dev), vec![FakeCall::Prompt("first".to_owned()), FakeCall::Prompt("again".to_owned())]);

    let not_crashed = supervisor.restart(&dev).err().map(|error| error.0).unwrap_or_default();
    assert!(not_crashed.contains("not crashed"), "restart of a live stream is refused: {not_crashed}");
    Ok(())
}

#[test]
fn a_backend_stream_failure_is_logged_and_moves_the_stream_out_of_working() -> TestResult {
    let (supervisor, control) = setup(SupervisorConfig::default())?;
    let events = supervisor.subscribe()?;
    let dev = key("dev")?;
    supervisor.add_stream(spec("dev", "/tmp/dev", "m1")?)?;
    wait_for_agent_seq(&events, &dev, 1)?;
    assert_eq!(supervisor.send(&dev, SendCommand::Prompt("first".to_owned()))?, SendOutcome::Started);
    wait_for_status(&events, &dev, Status::Working)?;

    let message = "pi RPC stream error: a record is larger than 16777216 bytes".to_owned();
    assert!(control.emit(&dev, AgentEvent::Failed { message: message.clone() }));
    assert!(control.emit(&dev, AgentEvent::Exited { code: None }));
    wait_for_status(&events, &dev, Status::Crashed)?;
    let view = supervisor.stream(&dev)?;
    assert_eq!(view.status, Status::Crashed);
    assert_eq!(view.exit_code, None);
    let recent = supervisor.recent_events(&dev, None)?;
    assert!(
        recent
            .iter()
            .any(|logged| matches!(&logged.event, AgentEvent::Failed { message: logged } if logged == &message)),
        "the reader failure is recorded in the stream log: {recent:?}"
    );
    Ok(())
}

#[test]
fn a_stream_with_a_missing_workdir_is_crashed_while_other_streams_run() -> TestResult {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let root = std::env::temp_dir().join(format!("orch-supervisor-missing-{}-{unique}", std::process::id()));
    let ok_dir = root.join("ok");
    let gone_dir = root.join("gone");
    std::fs::create_dir_all(&ok_dir)?;
    let (supervisor, control) = setup(SupervisorConfig::default())?;
    let events = supervisor.subscribe()?;
    let workspace = WorkspaceConfig::parse(&format!(
        r#"{{ "streams": [
            {{ "key": "dev", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m1" }} }},
            {{ "key": "stale", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m2" }} }}
        ] }}"#,
        ok_dir.display(),
        gone_dir.display()
    ))?;
    let added = supervisor.add_streams(&workspace)?;
    assert_eq!(added.len(), 2, "the stale row is added instead of aborting startup");
    let dev = key("dev")?;
    let stale = key("stale")?;
    wait_for_agent_seq(&events, &dev, 1)?;
    assert_eq!(supervisor.stream(&dev)?.status, Status::Idle);
    assert_eq!(supervisor.stream(&stale)?.status, Status::Crashed);
    assert!(control.launches(&stale).is_empty(), "the missing-workdir stream never launches");
    let logged = supervisor.recent_events(&stale, None)?;
    let message = logged
        .iter()
        .find_map(|logged| match &logged.event {
            AgentEvent::Failed { message } => Some(message.clone()),
            _ => None,
        })
        .ok_or("missing workdir must be logged as a Failed event")?;
    assert!(message.contains("stale"), "the failure names the stream: {message}");
    assert!(message.contains(&gone_dir.display().to_string()), "the failure names the missing path: {message}");
    assert!(message.contains("no longer exists"), "the failure is actionable: {message}");

    assert_eq!(supervisor.send(&dev, SendCommand::Prompt("still works".to_owned()))?, SendOutcome::Started);
    assert_eq!(control.calls(&dev), vec![FakeCall::Prompt("still works".to_owned())]);
    let model_error = supervisor.available_models(&stale).err().map(|error| error.0).unwrap_or_default();
    assert!(
        model_error.contains("stale") && model_error.contains(&gone_dir.display().to_string()),
        "listing models reports the missing workdir instead of asking the backend: {model_error}"
    );
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn a_failed_launch_is_a_crashed_stream_that_can_restart() -> TestResult {
    let (supervisor, control) = setup(SupervisorConfig::default())?;
    let events = supervisor.subscribe()?;
    let dev = key("dev")?;
    control.fail_next_launch();
    let view = supervisor.add_stream(spec("dev", "/tmp/dev", "m1")?)?;
    assert_eq!(view.status, Status::Crashed);
    assert_eq!(view.exit_code, None);
    wait_for_status(&events, &dev, Status::Crashed)?;
    let recent = supervisor.recent_events(&dev, None)?;
    assert!(
        recent.iter().any(|logged| matches!(logged.event, AgentEvent::Failed { .. })),
        "the launch failure must be logged"
    );
    assert!(control.launches(&dev).is_empty());

    let restarted = supervisor.restart(&dev)?;
    assert_eq!(restarted.status, Status::Idle);
    assert_eq!(control.launches(&dev).len(), 1);
    wait_for_status(&events, &dev, Status::Idle)?;
    assert_eq!(supervisor.send(&dev, SendCommand::Prompt("hello".to_owned()))?, SendOutcome::Started);
    assert_eq!(control.calls(&dev), vec![FakeCall::Prompt("hello".to_owned())]);
    Ok(())
}

#[test]
fn an_answer_is_validated_before_it_reaches_the_backend() -> TestResult {
    let (supervisor, control) = setup(SupervisorConfig::default())?;
    let events = supervisor.subscribe()?;
    let dev = key("dev")?;
    let qa = key("qa")?;
    supervisor.add_stream(spec("dev", "/tmp/dev", "m1")?)?;
    supervisor.add_stream(spec("qa", "/tmp/qa", "m2")?)?;
    wait_for_agent_seq(&events, &dev, 1)?;
    wait_for_agent_seq(&events, &qa, 1)?;

    assert_eq!(supervisor.send(&dev, SendCommand::Prompt("work".to_owned()))?, SendOutcome::Started);
    assert!(control.emit(&dev, AgentEvent::Permission(permission("r1", "cargo test"))));
    wait_for_status(&events, &dev, Status::WaitingForPermission)?;

    let wrong_option = PermissionAnswer { request_id: "r1".to_owned(), choice: "Always".to_owned() };
    let error = supervisor.answer(&dev, wrong_option).err().map(|error| error.0).unwrap_or_default();
    assert!(error.contains("Always"), "error names the refused option: {error}");

    let wrong_id = PermissionAnswer { request_id: "r9".to_owned(), choice: "Deny".to_owned() };
    let error = supervisor.answer(&dev, wrong_id).err().map(|error| error.0).unwrap_or_default();
    assert!(error.contains("r9"), "error names the unknown request: {error}");

    let wrong_stream = PermissionAnswer { request_id: "r1".to_owned(), choice: "Allow once".to_owned() };
    let error = supervisor.answer(&qa, wrong_stream).err().map(|error| error.0).unwrap_or_default();
    assert!(error.contains("no open permission request"), "error names the missing request: {error}");

    assert_eq!(
        control.calls(&dev),
        vec![FakeCall::Prompt("work".to_owned())],
        "no refused answer may reach the backend"
    );
    assert_eq!(supervisor.stream(&dev)?.status, Status::WaitingForPermission);
    assert_eq!(supervisor.stream(&dev)?.open_permissions.len(), 1);

    let good = PermissionAnswer { request_id: "r1".to_owned(), choice: "Allow once".to_owned() };
    supervisor.answer(&dev, good.clone())?;
    assert_eq!(supervisor.stream(&dev)?.status, Status::Working);
    assert_eq!(control.calls(&dev), vec![FakeCall::Prompt("work".to_owned()), FakeCall::Answer(good.clone())]);

    let stale = supervisor.answer(&dev, good).err().map(|error| error.0).unwrap_or_default();
    assert!(stale.contains("no open permission request"), "a repeated answer is stale: {stale}");
    assert_eq!(control.calls(&dev).iter().filter(|call| matches!(call, FakeCall::Answer(_))).count(), 1);
    Ok(())
}

#[test]
fn set_model_updates_the_record_the_backend_and_the_next_launch() -> TestResult {
    let (supervisor, control) = setup(SupervisorConfig::default())?;
    let events = supervisor.subscribe()?;
    let dev = key("dev")?;
    supervisor.add_stream(spec("dev", "/tmp/dev", "m1")?)?;
    wait_for_agent_seq(&events, &dev, 1)?;
    assert_eq!(control.launches(&dev).first().map(|launch| launch.model.clone()), Some(model("m1")));

    let next = ModelChoice { provider: Some("other-provider".to_owned()), model: "m2".to_owned() };
    supervisor.set_model(&dev, next.clone())?;
    assert_eq!(supervisor.stream(&dev)?.model, next);
    assert_eq!(control.calls(&dev), vec![FakeCall::SetModel(next.clone())]);
    let mut saw_model_changed = false;
    for _ in 0..8 {
        match events.recv_timeout(Duration::from_secs(2)) {
            Ok(SupervisorEvent::ModelChanged { key, model }) if key == dev && model == next => {
                saw_model_changed = true;
                break;
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    assert!(saw_model_changed, "subscribers must see the model change");

    assert!(control.emit(&dev, AgentEvent::Exited { code: Some(1) }));
    wait_for_status(&events, &dev, Status::Crashed)?;
    supervisor.restart(&dev)?;
    wait_for_status(&events, &dev, Status::Idle)?;
    assert_eq!(control.launches(&dev).get(1).map(|launch| launch.model.clone()), Some(next));
    Ok(())
}

#[test]
fn set_thinking_level_updates_the_view_and_agent_events_update_it_too() -> TestResult {
    let (supervisor, control) = setup(SupervisorConfig::default())?;
    let events = supervisor.subscribe()?;
    let dev = key("dev")?;
    supervisor.add_stream(spec("dev", "/tmp/dev", "m1")?)?;
    wait_for_agent_seq(&events, &dev, 1)?;
    assert_eq!(supervisor.stream(&dev)?.thinking_level, None);

    supervisor.set_thinking_level(&dev, "high".to_owned())?;
    assert_eq!(supervisor.stream(&dev)?.thinking_level.as_deref(), Some("high"));
    assert_eq!(control.calls(&dev), vec![FakeCall::SetThinkingLevel("high".to_owned())]);

    assert!(control.emit(&dev, AgentEvent::ThinkingLevelChanged { level: "low".to_owned() }));
    wait_for_agent_seq(&events, &dev, 2)?;
    assert_eq!(supervisor.stream(&dev)?.thinking_level.as_deref(), Some("low"));
    Ok(())
}

#[test]
fn the_event_ring_is_bounded_and_keeps_per_stream_sequence_numbers() -> TestResult {
    let (supervisor, control) =
        setup(SupervisorConfig { event_ring: 3, journal: None, ..SupervisorConfig::default() })?;
    let events = supervisor.subscribe()?;
    let dev = key("dev")?;
    supervisor.add_stream(spec("dev", "/tmp/dev", "m1")?)?;
    wait_for_agent_seq(&events, &dev, 1)?;

    assert!(control.emit(&dev, AgentEvent::Message { text: "one".to_owned() }));
    assert!(control.emit(&dev, AgentEvent::ToolCall { name: "read".to_owned(), summary: "a.rs".to_owned() }));
    assert!(control.emit(&dev, AgentEvent::ToolResult { name: "read".to_owned(), ok: true, summary: "ok".to_owned() }));
    assert!(control.emit(&dev, AgentEvent::Message { text: "two".to_owned() }));
    wait_for_agent_seq(&events, &dev, 5)?;

    let recent = supervisor.recent_events(&dev, None)?;
    assert_eq!(recent.iter().map(|logged| logged.seq).collect::<Vec<_>>(), vec![3, 4, 5]);
    assert!(matches!(&recent.first().map(|logged| &logged.event), Some(AgentEvent::ToolCall { .. })));
    assert_eq!(recent.last().map(|logged| logged.event.clone()), Some(AgentEvent::Message { text: "two".to_owned() }));
    let last_two = supervisor.recent_events(&dev, Some(2))?;
    assert_eq!(last_two.iter().map(|logged| logged.seq).collect::<Vec<_>>(), vec![4, 5]);
    Ok(())
}

#[test]
fn unknown_streams_backends_and_duplicates_are_named_errors() -> TestResult {
    let (supervisor, _control) = setup(SupervisorConfig::default())?;
    let dev = key("dev")?;
    let error = supervisor
        .add_stream(StreamSpec::new(dev.clone(), "/tmp/dev", "missing-backend", model("m")))
        .err()
        .map(|error| error.0)
        .unwrap_or_default();
    assert!(error.contains("missing-backend") && error.contains("dev"), "error names backend and stream: {error}");

    supervisor.add_stream(spec("dev", "/tmp/dev", "m1")?)?;
    let error = supervisor.add_stream(spec("dev", "/tmp/dev", "m1")?).err().map(|error| error.0).unwrap_or_default();
    assert!(error.contains("already exists"), "duplicate stream is refused: {error}");

    let ghost = key("ghost")?;
    let error = supervisor.stream(&ghost).err().map(|error| error.0).unwrap_or_default();
    assert!(error.contains("ghost"), "error names the unknown stream: {error}");
    let error =
        supervisor.send(&ghost, SendCommand::Prompt("hi".to_owned())).err().map(|error| error.0).unwrap_or_default();
    assert!(error.contains("ghost"), "error names the unknown stream: {error}");
    let error = supervisor
        .register_backend("fake", Box::new(FakeBackend::new().0))
        .err()
        .map(|error| error.0)
        .unwrap_or_default();
    assert!(error.contains("already registered"), "duplicate backend is refused: {error}");
    Ok(())
}

#[test]
fn dropping_the_supervisor_shuts_every_session_down() -> TestResult {
    let (supervisor, control) = setup(SupervisorConfig::default())?;
    let dev = key("dev")?;
    supervisor.add_stream(spec("dev", "/tmp/dev", "m1")?)?;
    drop(supervisor);
    assert!(
        control.calls(&dev).iter().any(|call| matches!(call, FakeCall::Shutdown)),
        "dropping the supervisor must shut the session down"
    );
    Ok(())
}

#[test]
fn two_streams_use_their_own_providers_and_models_and_the_catalog_refuses_unknown_profiles() -> TestResult {
    let (supervisor, control) = setup(SupervisorConfig::default())?;
    let catalog = ModelCatalog {
        providers: vec!["p1".to_owned(), "p2".to_owned()],
        models: vec![
            ModelChoice { provider: Some("p1".to_owned()), model: "m1".to_owned() },
            ModelChoice { provider: Some("p2".to_owned()), model: "m2".to_owned() },
        ],
    };
    control.set_catalog(catalog.clone());
    let dev = key("dev")?;
    let qa = key("qa")?;
    let p1m1 = ModelChoice { provider: Some("p1".to_owned()), model: "m1".to_owned() };
    let dev_spec = StreamSpec::new(dev.clone(), "/tmp/dev", "fake", p1m1.clone());
    let qa_spec = StreamSpec::new(
        qa.clone(),
        "/tmp/qa",
        "fake",
        ModelChoice { provider: Some("p2".to_owned()), model: "m2".to_owned() },
    );
    supervisor.add_stream(dev_spec)?;
    supervisor.add_stream(qa_spec)?;
    assert_eq!(control.launches(&dev).first().map(|launch| launch.model.clone()), Some(p1m1.clone()));
    assert_eq!(
        control.launches(&qa).first().map(|launch| launch.model.clone()),
        Some(ModelChoice { provider: Some("p2".to_owned()), model: "m2".to_owned() })
    );
    assert_eq!(supervisor.available_models(&dev)?, catalog);
    let listed = supervisor.list_streams()?;
    assert_eq!(listed.len(), 2);
    assert_eq!(listed.first().map(|view| view.model.clone()), Some(p1m1.clone()));
    assert_eq!(
        listed.get(1).map(|view| view.model.clone()),
        Some(ModelChoice { provider: Some("p2".to_owned()), model: "m2".to_owned() })
    );

    let bad_provider = key("bad-provider")?;
    let error = supervisor
        .add_stream(StreamSpec::new(
            bad_provider.clone(),
            "/tmp/bad",
            "fake",
            ModelChoice { provider: Some("p3".to_owned()), model: "m1".to_owned() },
        ))
        .err()
        .map(|error| error.0)
        .unwrap_or_default();
    assert!(
        error.contains("bad-provider") && error.contains("p3") && error.contains("provider"),
        "config error names the stream and provider: {error}"
    );
    let bad_model = key("bad-model")?;
    let error = supervisor
        .add_stream(StreamSpec::new(
            bad_model.clone(),
            "/tmp/bad",
            "fake",
            ModelChoice { provider: Some("p1".to_owned()), model: "m9".to_owned() },
        ))
        .err()
        .map(|error| error.0)
        .unwrap_or_default();
    assert!(
        error.contains("bad-model") && error.contains("m9") && error.contains("model"),
        "config error names the stream and model: {error}"
    );
    Ok(())
}

#[test]
fn a_refused_model_switch_returns_the_backend_reason_and_keeps_the_old_model() -> TestResult {
    let (supervisor, control) = setup(SupervisorConfig::default())?;
    let dev = key("dev")?;
    supervisor.add_stream(spec("dev", "/tmp/dev", "m1")?)?;
    control.fail_set_model("Model not found: p/m9");
    let next = ModelChoice { provider: Some("p".to_owned()), model: "m9".to_owned() };
    let error = supervisor.set_model(&dev, next).err().map(|error| error.0).unwrap_or_default();
    assert!(error.contains("dev") && error.contains("Model not found: p/m9"), "got `{error}`");
    assert_eq!(supervisor.stream(&dev)?.model, model("m1"), "the old model stays in effect");
    Ok(())
}

#[test]
fn only_the_chief_stream_receives_the_supervisor_tool_server() -> TestResult {
    let chief = key("chief")?;
    let server = ToolServer {
        name: TOOL_SERVER_NAME.to_owned(),
        command: std::path::PathBuf::from("/usr/local/bin/orch"),
        args: vec!["mcp".to_owned(), "--socket".to_owned(), "/tmp/orch.sock".to_owned()],
    };
    let config = SupervisorConfig {
        chief: Some(chief.clone()),
        tool_server: Some(server.clone()),
        chief_instructions: Some("You are the chief.".to_owned()),
        ..SupervisorConfig::default()
    };
    let (supervisor, control) = setup(config)?;
    let dev = key("dev")?;
    supervisor.add_stream(spec("dev", "/tmp/dev", "m1")?)?;
    supervisor.add_stream(spec("chief", "/tmp/chief", "m2")?)?;
    let chief_launch = control.launches(&chief).into_iter().next().ok_or("chief did not launch")?;
    assert_eq!(chief_launch.tool_server, Some(server), "chief gets the supervisor tool server");
    assert_eq!(chief_launch.instructions.as_deref(), Some("You are the chief."), "chief gets its role prompt");
    assert!(control.launches(&dev).is_empty(), "a non-chief stream starts sleeping without launching");
    assert_eq!(supervisor.stream(&dev)?.status, Status::Sleeping);
    supervisor.start_stream(&dev)?;
    let dev_launch = control.launches(&dev).into_iter().next().ok_or("dev did not launch after start")?;
    assert_eq!(dev_launch.tool_server, None, "ordinary streams do not get the tool server");
    assert_eq!(dev_launch.instructions, None, "ordinary streams do not get the chief prompt");
    Ok(())
}

#[test]
fn new_session_resets_usage_events_and_refuses_busy_streams() -> TestResult {
    let (supervisor, control) = setup(SupervisorConfig::default())?;
    let dev = key("dev")?;
    supervisor.add_stream(spec("dev", "/tmp/dev", "m1")?)?;
    assert!(control.emit(&dev, AgentEvent::Message { text: "old context".to_owned() }));
    assert!(control.emit(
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
    for _ in 0..200 {
        if supervisor.stream(&dev).is_ok_and(|view| view.usage.context_tokens == 500_000) {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!supervisor.recent_events(&dev, None)?.is_empty());
    supervisor.new_session(&dev)?;
    assert_eq!(control.calls(&dev).last(), Some(&FakeCall::NewSession));
    assert!(supervisor.recent_events(&dev, None)?.is_empty(), "new session clears the transcript events");
    let view = supervisor.stream(&dev)?;
    assert_eq!(view.usage.context_tokens, 0);
    assert_eq!(view.usage.input, 0);
    assert_eq!(view.status, Status::Idle);

    assert_eq!(supervisor.send(&dev, SendCommand::Prompt("work".to_owned()))?, SendOutcome::Started);
    let error = supervisor.new_session(&dev).err().map(|error| error.0).unwrap_or_default();
    assert!(error.contains("busy") && error.contains("working"), "busy stream is refused: {error}");
    assert_eq!(control.calls(&dev).iter().filter(|call| matches!(call, FakeCall::NewSession)).count(), 1);
    Ok(())
}

#[test]
fn the_supervisor_wakes_the_chief_on_worker_turn_end_permission_and_crash() -> TestResult {
    let chief = key("chief")?;
    let dev = key("dev")?;
    let journal_path = temp_journal("wake");
    let config = SupervisorConfig {
        chief: Some(chief.clone()),
        journal: Some(journal_path.clone()),
        ..SupervisorConfig::default()
    };
    let (supervisor, control) = setup(config)?;
    let events = supervisor.subscribe()?;
    let workspace = WorkspaceConfig::parse(
        r#"{ "streams": [
            { "key": "dev", "workdir": "/tmp/dev", "label": "development", "backend": "fake", "model": { "provider": "p", "model": "m1" } },
            { "key": "chief", "workdir": "/tmp/chief", "label": "chief agent", "backend": "fake", "model": { "provider": "p", "model": "m2" } }
        ] }"#,
    )?;
    supervisor.add_streams(&workspace)?;
    wait_for_agent_seq(&events, &chief, 1)?;
    assert!(prompts(&control, &chief).is_empty(), "launching streams does not wake the chief");

    assert_eq!(supervisor.send(&dev, SendCommand::Prompt("work".to_owned()))?, SendOutcome::Started);
    assert!(control.emit(&dev, AgentEvent::Permission(permission("r1", "cargo test"))));
    wait_for_chief_prompt(&control, &chief, "waiting for a permission request `r1`")?;
    let first = prompts(&control, &chief).into_iter().next().unwrap_or_default();
    assert!(first.contains("stream `dev` (development)"), "wake names the stream and label: {first}");
    assert!(first.contains("Run a command?"), "wake names the request title: {first}");
    assert!(first.contains("end your turn"), "wake tells the chief to settle: {first}");
    assert_eq!(supervisor.stream(&chief)?.status, Status::Working, "the wake prompt starts the chief's turn");
    assert_eq!(control.calls(&dev), vec![FakeCall::Prompt("work".to_owned())], "the worker is not disturbed");
    let journal = std::fs::read_to_string(&journal_path)?;
    let record = Json::parse(journal.lines().next().ok_or("missing journal record")?)?;
    assert_eq!(record.get("sent_by").and_then(Json::as_str), Some("supervisor"), "wakes are journaled as supervisor");
    assert_eq!(record.get("stream").and_then(Json::as_str), Some("chief"));
    assert_eq!(record.get("action").and_then(Json::as_str), Some("prompt"));

    assert!(control.emit(&chief, AgentEvent::TurnEnded));
    wait_for_status(&events, &chief, Status::Idle)?;
    assert_eq!(prompts(&control, &chief).len(), 1, "the chief's own turn end wakes nobody");

    supervisor.answer(&dev, PermissionAnswer { request_id: "r1".to_owned(), choice: "Allow once".to_owned() })?;
    assert!(control.emit(&dev, AgentEvent::TurnEnded));
    wait_for_chief_prompt(&control, &chief, "finished its turn and is idle")?;
    let second = prompts(&control, &chief).get(1).cloned().unwrap_or_default();
    assert!(second.contains("stream `dev` (development)"), "turn-end wake names the stream: {second}");
    assert!(control.emit(&chief, AgentEvent::TurnEnded));
    wait_for_status(&events, &chief, Status::Idle)?;

    assert_eq!(supervisor.send(&chief, SendCommand::Prompt("owner question".to_owned()))?, SendOutcome::Started);
    wait_for_calls(&control, &chief, 3)?;
    assert!(control.emit(&dev, AgentEvent::Exited { code: Some(7) }));
    wait_for_status(&events, &dev, Status::Crashed)?;
    assert_eq!(supervisor.stream(&chief)?.pending_prompts, 0, "wakes are held apart from queued prompts");
    assert_eq!(prompts(&control, &chief).len(), 3, "the held wake waits for the turn to end");
    assert!(control.emit(&chief, AgentEvent::TurnEnded));
    wait_for_chief_prompt(&control, &chief, "crashed: the agent process exited with code 7")?;
    assert_eq!(prompts(&control, &chief).len(), 4, "the held wake goes out once when the chief settles");
    assert!(control.emit(&chief, AgentEvent::TurnEnded));
    wait_for_status(&events, &chief, Status::Idle)?;

    let before = prompts(&control, &chief).len();
    assert!(control.emit(&chief, AgentEvent::Permission(permission("r9", "chief command"))));
    wait_for_status(&events, &chief, Status::WaitingForPermission)?;
    assert_eq!(prompts(&control, &chief).len(), before, "the chief is not woken about its own events");

    if let Some(dir) = journal_path.parent() {
        let _ = std::fs::remove_dir_all(dir);
    }
    Ok(())
}

#[test]
fn a_turn_that_starts_a_queued_prompt_does_not_wake_the_chief() -> TestResult {
    let chief = key("chief")?;
    let dev = key("dev")?;
    let config = SupervisorConfig { chief: Some(chief.clone()), ..SupervisorConfig::default() };
    let (supervisor, control) = setup(config)?;
    let events = supervisor.subscribe()?;
    supervisor.add_stream(spec("dev", "/tmp/dev", "m1")?)?;
    supervisor.add_stream(spec("chief", "/tmp/chief", "m2")?)?;
    wait_for_agent_seq(&events, &chief, 1)?;

    assert_eq!(supervisor.send(&dev, SendCommand::Prompt("first".to_owned()))?, SendOutcome::Started);
    assert_eq!(supervisor.send(&dev, SendCommand::Prompt("second".to_owned()))?, SendOutcome::Queued);
    assert!(control.emit(&dev, AgentEvent::TurnEnded));
    wait_for_calls(&control, &dev, 2)?;
    assert_eq!(supervisor.stream(&dev)?.status, Status::Working, "the queued prompt keeps the turn going");
    assert!(prompts(&control, &chief).is_empty(), "an intermediate turn end does not wake the chief");
    assert!(control.emit(&dev, AgentEvent::TurnEnded));
    wait_for_chief_prompt(&control, &chief, "finished its turn and is idle")?;
    let wake = prompts(&control, &chief).into_iter().next().unwrap_or_default();
    assert!(wake.contains("stream `dev`"), "the settled turn wakes the chief once: {wake}");
    Ok(())
}

#[test]
fn wakes_queued_while_the_chief_is_busy_are_coalesced_into_one_prompt() -> TestResult {
    let chief = key("chief")?;
    let dev = key("dev")?;
    let qa = key("qa")?;
    let config = SupervisorConfig { chief: Some(chief.clone()), ..SupervisorConfig::default() };
    let (supervisor, control) = setup(config)?;
    let events = supervisor.subscribe()?;
    supervisor.add_stream(spec("dev", "/tmp/dev", "m1")?)?;
    supervisor.add_stream(spec("qa", "/tmp/qa", "m2")?)?;
    supervisor.add_stream(spec("chief", "/tmp/chief", "m3")?)?;
    wait_for_agent_seq(&events, &chief, 1)?;

    assert_eq!(supervisor.send(&chief, SendCommand::Prompt("owner question".to_owned()))?, SendOutcome::Started);
    wait_for_calls(&control, &chief, 1)?;
    assert_eq!(supervisor.send(&dev, SendCommand::Prompt("work".to_owned()))?, SendOutcome::Started);
    assert_eq!(supervisor.send(&qa, SendCommand::Prompt("work".to_owned()))?, SendOutcome::Started);
    assert!(control.emit(&dev, AgentEvent::TurnEnded));
    assert!(control.emit(&qa, AgentEvent::Permission(permission("r1", "cargo test"))));
    wait_for_status(&events, &qa, Status::WaitingForPermission)?;
    assert_eq!(prompts(&control, &chief).len(), 1, "no wake interrupts the chief's running turn");
    assert_eq!(supervisor.stream(&chief)?.pending_prompts, 0, "wakes are held outside the prompt queue");

    assert!(control.emit(&chief, AgentEvent::TurnEnded));
    wait_for_chief_prompt(&control, &chief, "waiting for a permission request `r1`")?;
    let chief_prompts = prompts(&control, &chief);
    assert_eq!(chief_prompts.len(), 2, "busy-time wakes become one prompt: {chief_prompts:?}");
    let merged = chief_prompts.get(1).cloned().unwrap_or_default();
    assert!(merged.contains("stream `dev` finished its turn"), "the settle event is merged: {merged}");
    assert!(
        merged.contains("stream `qa` is waiting for a permission request `r1`"),
        "the permission event is merged: {merged}"
    );
    assert!(merged.starts_with("[supervisor]"), "the merged prompt is a supervisor wake: {merged}");
    Ok(())
}

#[test]
fn samples_and_pushes_process_resources() -> TestResult {
    let config =
        SupervisorConfig { resource_sample_interval: Duration::from_millis(20), ..SupervisorConfig::default() };
    let supervisor = Supervisor::with_config(config)?;
    let (backend, control) = FakeBackend::new();
    let dev = key("dev")?;
    control.set_process_id(&dev, std::process::id());
    supervisor.register_backend("fake", Box::new(backend))?;
    let events = supervisor.subscribe()?;
    supervisor.add_stream(spec("dev", "/tmp/dev", "m1")?)?;
    wait_for_agent_seq(&events, &dev, 1)?;
    let mut memory_seen = false;
    let mut cpu_seen = false;
    for _ in 0..100 {
        if let Ok(SupervisorEvent::ResourcesChanged { key, resources }) = events.recv_timeout(Duration::from_millis(50))
            && key == dev
            && let Some(resources) = resources
        {
            if resources.memory_bytes > 0 {
                memory_seen = true;
            }
            if resources.cpu_tenths.is_some() {
                cpu_seen = true;
            }
        }
        if let Some(resources) = supervisor.stream(&dev)?.resources {
            if resources.memory_bytes > 0 {
                memory_seen = true;
            }
            if resources.cpu_tenths.is_some() {
                cpu_seen = true;
            }
        }
        if memory_seen && cpu_seen {
            break;
        }
    }
    assert!(memory_seen, "the resources event carries the process memory");
    assert!(cpu_seen, "a later sample carries the CPU percentage");
    Ok(())
}

#[test]
fn non_chief_streams_sleep_until_woken_and_manual_stop_keeps_resume_token() -> TestResult {
    let chief = key("chief")?;
    let dev = key("dev")?;
    let (supervisor, control) = setup(SupervisorConfig { chief: Some(chief.clone()), ..SupervisorConfig::default() })?;
    control.enable_resume();
    let events = supervisor.subscribe()?;
    supervisor.add_stream(spec("dev", "/tmp/dev", "m1")?)?;
    supervisor.add_stream(spec("chief", "/tmp/chief", "m2")?)?;
    wait_for_agent_seq(&events, &chief, 1)?;
    assert_eq!(supervisor.stream(&dev)?.status, Status::Sleeping);
    assert!(control.launches(&dev).is_empty(), "a non-chief stream starts without a process");

    assert_eq!(supervisor.send(&dev, SendCommand::Prompt("hello".to_owned()))?, SendOutcome::Started);
    assert_eq!(control.launches(&dev).len(), 1, "the first prompt wakes the stream");
    assert_eq!(control.calls(&dev).first(), Some(&FakeCall::Prompt("hello".to_owned())));
    assert!(control.emit(&dev, AgentEvent::TurnEnded));
    wait_for_status(&events, &dev, Status::Idle)?;

    let stopped = supervisor.stop_stream(&dev)?;
    assert_eq!(stopped.status, Status::Sleeping);
    assert!(control.calls(&dev).iter().any(|call| matches!(call, FakeCall::Shutdown)), "stop shuts the session down");
    let error = supervisor.stop_stream(&dev).err().map(|error| error.0).unwrap_or_default();
    assert!(error.contains("already sleeping"), "stopping a sleeping stream is refused: {error}");

    let started = supervisor.start_stream_by(&dev, "chief-agent")?;
    assert_eq!(started.status, Status::Idle);
    let launches = control.launches(&dev);
    assert_eq!(launches.len(), 2);
    assert_eq!(
        launches.get(1).and_then(|launch| launch.resume.clone()).as_deref(),
        Some("fake:dev"),
        "starting a stopped stream resumes its session"
    );
    let error = supervisor.start_stream(&dev).err().map(|error| error.0).unwrap_or_default();
    assert!(error.contains("already running"), "starting a running stream is refused: {error}");

    let error = supervisor.stop_stream(&chief).err().map(|error| error.0).unwrap_or_default();
    assert!(error.contains("chief stream always stays running"), "the chief cannot be stopped: {error}");
    assert_ne!(supervisor.stream(&chief)?.status, Status::Sleeping, "the chief never sleeps");

    assert_eq!(supervisor.send(&dev, SendCommand::Prompt("work".to_owned()))?, SendOutcome::Started);
    let error = supervisor.stop_stream(&dev).err().map(|error| error.0).unwrap_or_default();
    assert!(error.contains("busy"), "a working stream cannot be stopped: {error}");
    assert_eq!(supervisor.send(&dev, SendCommand::Abort)?, SendOutcome::Aborted);
    assert!(control.emit(&dev, AgentEvent::TurnEnded));
    wait_for_status(&events, &dev, Status::Idle)?;
    let launches_before_command = control.launches(&dev).len();
    let stopped_for_command = supervisor.stop_stream(&dev)?;
    assert_eq!(stopped_for_command.status, Status::Sleeping);
    supervisor.run_command(&dev, "echo hi".to_owned(), false)?;
    assert_eq!(control.launches(&dev).len(), launches_before_command + 1, "a terminal command wakes the stream");
    assert!(control.calls(&dev).iter().any(|call| {
        matches!(call, FakeCall::RunCommand { command, exclude_from_context } if command == "echo hi" && !exclude_from_context)
    }));
    Ok(())
}

#[test]
fn idle_non_chief_streams_sleep_after_the_timeout_while_the_chief_stays() -> TestResult {
    let chief = key("chief")?;
    let dev = key("dev")?;
    let config = SupervisorConfig {
        chief: Some(chief.clone()),
        resource_sample_interval: Duration::from_millis(20),
        stream_idle_sleep: Duration::from_millis(80),
        ..SupervisorConfig::default()
    };
    let (supervisor, control) = setup(config)?;
    let events = supervisor.subscribe()?;
    supervisor.add_stream(spec("dev", "/tmp/dev", "m1")?)?;
    supervisor.add_stream(spec("chief", "/tmp/chief", "m2")?)?;
    wait_for_agent_seq(&events, &chief, 1)?;
    supervisor.start_stream(&dev)?;
    wait_for_status(&events, &dev, Status::Idle)?;
    let mut slept = false;
    for _ in 0..200 {
        if supervisor.stream(&dev)?.status == Status::Sleeping {
            slept = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(slept, "the idle non-chief stream falls asleep after the timeout");
    assert!(control.calls(&dev).iter().any(|call| matches!(call, FakeCall::Shutdown)), "sleep stops the process");
    assert_eq!(supervisor.stream(&chief)?.status, Status::Idle, "the chief stays awake");
    assert_eq!(supervisor.send(&dev, SendCommand::Prompt("wake".to_owned()))?, SendOutcome::Started);
    assert_eq!(supervisor.stream(&dev)?.status, Status::Working, "a prompt wakes a sleeping stream");
    Ok(())
}

#[test]
fn reasoning_is_bounded_ephemeral_and_marked_finished_at_turn_end() -> TestResult {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.subsec_nanos())
        .unwrap_or(0);
    let state_dir = std::env::temp_dir().join(format!("orch-supervisor-reasoning-{}-{unique}", std::process::id()));
    let config = SupervisorConfig { state_dir: Some(state_dir.clone()), ..SupervisorConfig::default() };
    let (supervisor, control) = setup(config)?;
    let events = supervisor.subscribe()?;
    let dev = key("dev")?;
    supervisor.add_stream(spec("dev", "/tmp/dev", "m1")?)?;
    wait_for_agent_seq(&events, &dev, 1)?;
    assert_eq!(supervisor.send(&dev, SendCommand::Prompt("think".to_owned()))?, SendOutcome::Started);

    assert!(control.emit(&dev, AgentEvent::Reasoning { text: "first step\n".to_owned() }));
    assert!(control.emit(&dev, AgentEvent::Reasoning { text: "second step".to_owned() }));
    let mut saw_reasoning = false;
    for _ in 0..40 {
        if let Ok(SupervisorEvent::Reasoning { key, reasoning, finished }) =
            events.recv_timeout(Duration::from_millis(50))
            && key == dev
            && reasoning.as_deref() == Some("first step\nsecond step")
        {
            assert!(!finished, "live reasoning is not finished yet");
            saw_reasoning = true;
            break;
        }
    }
    assert!(saw_reasoning, "the supervisor pushes the accumulated reasoning buffer");
    let view = supervisor.stream(&dev)?;
    assert_eq!(view.reasoning.as_deref(), Some("first step\nsecond step"));
    assert!(!view.reasoning_finished);

    let huge = "z".repeat(REASONING_BUFFER_CHAR_LIMIT + 1000);
    assert!(control.emit(&dev, AgentEvent::Reasoning { text: huge }));
    let bounded = supervisor.stream(&dev)?.reasoning.unwrap_or_default();
    assert_eq!(bounded.chars().count(), REASONING_BUFFER_CHAR_LIMIT, "the reasoning buffer is bounded");
    assert!(bounded.ends_with("zzz"), "the buffer keeps the newest reasoning");

    // Ephemeral: reasoning is not in the logged event ring, snapshot or event log.
    let recent = supervisor.recent_events(&dev, None)?;
    assert!(
        !recent.iter().any(|logged| matches!(logged.event, AgentEvent::Reasoning { .. })),
        "reasoning stays out of the log ring"
    );
    let snapshot = std::fs::read_to_string(state_dir.join("streams/dev.json")).unwrap_or_default();
    let log = std::fs::read_to_string(state_dir.join("logs/dev.jsonl")).unwrap_or_default();
    assert!(
        !snapshot.contains("zzz") && !snapshot.contains("reasoning"),
        "reasoning is not in the snapshot: {snapshot}"
    );
    assert!(!log.contains("zzz") && !log.contains("reasoning"), "reasoning is not in the durable event log: {log}");

    assert!(control.emit(&dev, AgentEvent::TurnEnded));
    let mut finished = false;
    let mut status_idle = false;
    for _ in 0..40 {
        match events.recv_timeout(Duration::from_millis(50)) {
            Ok(SupervisorEvent::Reasoning { key, reasoning, finished: done }) if key == dev && done => {
                assert!(reasoning.is_some());
                finished = true;
            }
            Ok(SupervisorEvent::StatusChanged { key, status: Status::Idle }) if key == dev => status_idle = true,
            Ok(_) => {}
            Err(_) => break,
        }
        if finished && status_idle {
            break;
        }
    }
    assert!(finished, "turn end marks the reasoning finished");
    let ended = supervisor.stream(&dev)?;
    assert!(ended.reasoning_finished && ended.status == Status::Idle);

    supervisor.new_session(&dev)?;
    let reset = supervisor.stream(&dev)?;
    assert_eq!(reset.reasoning, None, "a new session clears reasoning");
    assert!(!reset.reasoning_finished);
    let _ = std::fs::remove_dir_all(&state_dir);
    Ok(())
}

#[test]
fn chief_access_reports_policy_rules_overrides_builtin_rules_and_shadowed_allows() -> TestResult {
    let chief = key("chief")?;
    let builtin = PermissionRules {
        allow_paths: vec!["*".to_owned(), "**/.env.example".to_owned()],
        deny_paths: vec!["**/.ssh/**".to_owned()],
        allow_commands: vec!["*".to_owned()],
        deny_commands: vec!["sudo *".to_owned()],
    };
    let overrides = PermissionRules {
        allow_paths: vec!["/var/tmp/*".to_owned(), "**/.ssh/**".to_owned()],
        deny_paths: vec!["**/custom-secret/**".to_owned()],
        allow_commands: vec!["cargo *".to_owned(), "sudo *".to_owned()],
        deny_commands: vec!["curl *".to_owned()],
    };
    let config = SupervisorConfig {
        chief: Some(chief.clone()),
        chief_permission_policy: orch_supervisor::ChiefPermissionPolicy::Auto,
        chief_permission_rules: vec!["never touch ~/.ssh".to_owned()],
        chief_permissions: overrides.clone(),
        config_path: Some(std::path::PathBuf::from("/tmp/orch.json")),
        ..SupervisorConfig::default()
    };
    let (supervisor, control) = setup(config)?;
    control.set_chief_permission_rules(builtin.clone());
    supervisor.add_stream(spec("chief", "/tmp/chief", "m1")?)?;
    let access = supervisor.chief_access()?;
    assert_eq!(access.chief.as_deref(), Some("chief"));
    assert_eq!(access.policy, "auto");
    assert_eq!(access.rules, vec!["never touch ~/.ssh".to_owned()]);
    assert_eq!(access.overrides, overrides);
    assert_eq!(access.builtin, builtin);
    assert_eq!(access.config_path.as_deref(), Some("/tmp/orch.json"));
    let rule = |kind: &str, action: &str, pattern: &str, source: &str| -> Option<bool> {
        access
            .effective
            .iter()
            .find(|rule| rule.kind == kind && rule.action == action && rule.pattern == pattern && rule.source == source)
            .map(|rule| rule.shadowed)
    };
    assert_eq!(rule("path", "allow", "*", "built-in"), Some(false));
    assert_eq!(rule("path", "deny", "**/.ssh/**", "built-in"), Some(false));
    assert_eq!(rule("path", "allow", "**/.ssh/**", "orch.json"), Some(true), "a deny shadows the same-pattern allow");
    assert_eq!(rule("path", "allow", "/var/tmp/*", "orch.json"), Some(false));
    assert_eq!(rule("path", "deny", "**/custom-secret/**", "orch.json"), Some(false));
    assert_eq!(rule("command", "allow", "*", "built-in"), Some(false));
    assert_eq!(
        rule("command", "allow", "sudo *", "orch.json"),
        Some(true),
        "a deny shadows the same-pattern command allow"
    );
    assert_eq!(rule("command", "deny", "curl *", "orch.json"), Some(false));
    assert_eq!(rule("command", "allow", "cargo *", "orch.json"), Some(false));
    Ok(())
}
