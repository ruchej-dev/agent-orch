use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use orch_core::json::Json;
use orch_core::{AgentEvent, ModelChoice, PermissionAnswer, PermissionRequest, Status, StreamKey};
use orch_supervisor::fake::{FakeBackend, FakeCall, FakeControl};
use orch_supervisor::protocol::{open_permission_from_json, open_permission_to_json};
use orch_supervisor::{SendCommand, SendOutcome, SocketClient, SocketServer, StreamSpec, Supervisor, SupervisorConfig};

type TestResult = Result<(), Box<dyn Error>>;

static NEXT: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(name: &str) -> Result<Self, Box<dyn Error>> {
        let unique = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("orch-perm-{name}-{}-{unique}", std::process::id()));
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

fn key(name: &str) -> Result<StreamKey, Box<dyn Error>> {
    Ok(StreamKey::new(name)?)
}

fn model(name: &str) -> ModelChoice {
    ModelChoice { provider: Some("p".to_owned()), model: name.to_owned() }
}

fn permission(id: &str) -> PermissionRequest {
    PermissionRequest {
        id: id.to_owned(),
        title: "Run a command?".to_owned(),
        detail: format!("detail for {id}"),
        options: vec!["Allow once".to_owned(), "Deny".to_owned()],
    }
}

fn answer(id: &str, choice: &str) -> PermissionAnswer {
    PermissionAnswer { request_id: id.to_owned(), choice: choice.to_owned() }
}

fn setup_with(journal: Option<PathBuf>) -> Result<(Supervisor, FakeControl), Box<dyn Error>> {
    let config = SupervisorConfig { journal, ..SupervisorConfig::default() };
    let supervisor = Supervisor::with_config(config)?;
    let (backend, control) = FakeBackend::new();
    supervisor.register_backend("fake", Box::new(backend))?;
    Ok((supervisor, control))
}

fn add_stream(supervisor: &Supervisor, name: &str) -> Result<StreamKey, Box<dyn Error>> {
    let stream = key(name)?;
    let workdir = format!("/tmp/{name}");
    std::fs::create_dir_all(&workdir)?;
    supervisor.add_stream(StreamSpec::new(stream.clone(), workdir, "fake", model("m1")))?;
    Ok(stream)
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

fn wait_permission(supervisor: &Supervisor, stream: &StreamKey, id: &str) -> Result<(), Box<dyn Error>> {
    wait_for(
        || {
            supervisor
                .stream(stream)
                .ok()
                .is_some_and(|view| view.open_permissions.iter().any(|request| request.id == id))
        },
        &format!("permission `{id}` on `{stream}`"),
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

#[test]
fn the_queue_lists_two_streams_and_answers_only_the_matching_request() -> TestResult {
    let temp = TempDir::new("queue")?;
    let journal_path = temp.path().join("nested/.orch/journal.jsonl");
    let (supervisor, control) = setup_with(Some(journal_path.clone()))?;
    let dev = add_stream(&supervisor, "dev")?;
    let qa = add_stream(&supervisor, "qa")?;
    assert_eq!(supervisor.send(&dev, SendCommand::Prompt("work".to_owned()))?, SendOutcome::Started);
    assert_eq!(supervisor.send(&qa, SendCommand::Prompt("check".to_owned()))?, SendOutcome::Started);
    assert!(control.emit(&dev, AgentEvent::Permission(permission("r1"))));
    assert!(control.emit(&qa, AgentEvent::Permission(permission("r2"))));
    wait_permission(&supervisor, &dev, "r1")?;
    wait_permission(&supervisor, &qa, "r2")?;

    let queue = supervisor.open_permissions()?;
    assert_eq!(queue.len(), 2);
    assert_eq!(queue.first().map(|entry| entry.stream.clone()), Some(dev.clone()));
    assert_eq!(queue.first().map(|entry| entry.request.id.clone()), Some("r1".to_owned()));
    assert_eq!(queue.get(1).map(|entry| entry.stream.clone()), Some(qa.clone()));
    assert_eq!(queue.get(1).map(|entry| entry.request.id.clone()), Some("r2".to_owned()));

    let wrong_stream =
        supervisor.answer(&qa, answer("r1", "Allow once")).err().map(|error| error.0).unwrap_or_default();
    assert!(wrong_stream.contains("no open permission request `r1`"), "got `{wrong_stream}`");
    let wrong_id = supervisor.answer(&dev, answer("r9", "Deny")).err().map(|error| error.0).unwrap_or_default();
    assert!(wrong_id.contains("r9"), "got `{wrong_id}`");
    let invented = supervisor.answer(&dev, answer("r1", "Always")).err().map(|error| error.0).unwrap_or_default();
    assert!(invented.contains("Always"), "got `{invented}`");
    assert_eq!(supervisor.open_permissions()?.len(), 2, "refused answers change nothing");
    assert_eq!(
        control.calls(&dev),
        vec![FakeCall::Prompt("work".to_owned())],
        "no refused answer reaches dev's backend"
    );
    assert_eq!(
        control.calls(&qa),
        vec![FakeCall::Prompt("check".to_owned())],
        "no refused answer reaches qa's backend"
    );
    assert!(journal_records(&journal_path)?.is_empty(), "refusals write no journal record");

    supervisor.answer(&dev, answer("r1", "Allow once"))?;
    assert_eq!(supervisor.stream(&dev)?.status, Status::Working);
    assert_eq!(supervisor.stream(&qa)?.status, Status::WaitingForPermission);
    assert_eq!(supervisor.open_permissions()?.len(), 1);
    assert_eq!(control.calls(&dev).last(), Some(&FakeCall::Answer(answer("r1", "Allow once"))));
    let records = journal_records(&journal_path)?;
    assert_eq!(records.len(), 1);
    let first = records.first().ok_or("missing journal record")?;
    assert_eq!(first.get("type").and_then(Json::as_str), Some("permission_answer"));
    assert_eq!(first.get("stream").and_then(Json::as_str), Some("dev"));
    assert_eq!(first.get("request_id").and_then(Json::as_str), Some("r1"));
    assert_eq!(first.get("choice").and_then(Json::as_str), Some("Allow once"));
    assert_eq!(first.get("answered_by").and_then(Json::as_str), Some("person"));
    let time = first.get("time").and_then(Json::as_str).unwrap_or_default();
    assert!(time.contains('T') && time.ends_with('Z'), "time is UTC ISO: `{time}`");

    supervisor.answer_by(&qa, "chief-agent", answer("r2", "Deny"))?;
    assert_eq!(supervisor.open_permissions()?.len(), 0);
    assert_eq!(supervisor.stream(&qa)?.status, Status::Working);
    let records = journal_records(&journal_path)?;
    assert_eq!(records.len(), 2);
    let second = records.get(1).ok_or("missing second journal record")?;
    assert_eq!(second.get("stream").and_then(Json::as_str), Some("qa"));
    assert_eq!(second.get("choice").and_then(Json::as_str), Some("Deny"));
    assert_eq!(second.get("answered_by").and_then(Json::as_str), Some("chief-agent"));

    let stale = supervisor.answer(&dev, answer("r1", "Allow once")).err().map(|error| error.0).unwrap_or_default();
    assert!(stale.contains("stale") && stale.contains("already answered"), "got `{stale}`");
    assert_eq!(
        control.calls(&dev).iter().filter(|call| matches!(call, FakeCall::Answer(_))).count(),
        1,
        "a repeated answer does not reach the backend again"
    );
    assert_eq!(journal_records(&journal_path)?.len(), 2, "a stale answer adds no journal record");
    Ok(())
}

#[test]
fn a_journal_failure_leaves_the_request_open_and_the_backend_blocked() -> TestResult {
    let temp = TempDir::new("journal-fail")?;
    let blocker = temp.path().join("blocker");
    std::fs::write(&blocker, b"not a directory")?;
    let journal_path = blocker.join("journal.jsonl");
    let (supervisor, control) = setup_with(Some(journal_path))?;
    let dev = add_stream(&supervisor, "dev")?;
    assert_eq!(supervisor.send(&dev, SendCommand::Prompt("work".to_owned()))?, SendOutcome::Started);
    assert!(control.emit(&dev, AgentEvent::Permission(permission("r1"))));
    wait_permission(&supervisor, &dev, "r1")?;

    let error = supervisor.answer(&dev, answer("r1", "Allow once")).err().map(|error| error.0).unwrap_or_default();
    assert!(error.contains("journal"), "error names the journal: `{error}`");
    assert_eq!(
        control.calls(&dev),
        vec![FakeCall::Prompt("work".to_owned())],
        "the backend is not unblocked without a journal record"
    );
    assert_eq!(supervisor.stream(&dev)?.status, Status::WaitingForPermission);
    let queue = supervisor.open_permissions()?;
    assert_eq!(queue.len(), 1);
    assert_eq!(queue.first().map(|entry| entry.request.id.clone()), Some("r1".to_owned()));
    Ok(())
}

#[test]
fn abort_cancels_open_requests_and_they_are_refused_as_stale() -> TestResult {
    let (supervisor, control) = setup_with(None)?;
    let dev = add_stream(&supervisor, "dev")?;
    assert_eq!(supervisor.send(&dev, SendCommand::Prompt("work".to_owned()))?, SendOutcome::Started);
    assert!(control.emit(&dev, AgentEvent::Permission(permission("r1"))));
    wait_permission(&supervisor, &dev, "r1")?;
    assert_eq!(supervisor.send(&dev, SendCommand::Abort)?, SendOutcome::Aborted);
    assert_eq!(supervisor.open_permissions()?.len(), 0);
    assert_eq!(supervisor.stream(&dev)?.status, Status::Working);
    let stale = supervisor.answer(&dev, answer("r1", "Allow once")).err().map(|error| error.0).unwrap_or_default();
    assert!(stale.contains("stale") && stale.contains("cancelled by abort"), "got `{stale}`");
    assert_eq!(
        control.calls(&dev),
        vec![FakeCall::Prompt("work".to_owned()), FakeCall::Abort],
        "the cancelled request never reaches the backend as an answer"
    );

    assert!(control.emit(&dev, AgentEvent::TurnEnded));
    wait_for(|| supervisor.stream(&dev).is_ok_and(|view| view.status == Status::Idle), "dev idle")?;
    assert_eq!(supervisor.send(&dev, SendCommand::Prompt("again".to_owned()))?, SendOutcome::Started);
    assert!(control.emit(&dev, AgentEvent::Permission(permission("r2"))));
    wait_permission(&supervisor, &dev, "r2")?;
    assert!(control.emit(&dev, AgentEvent::TurnEnded));
    wait_for(|| supervisor.stream(&dev).is_ok_and(|view| view.status == Status::Idle), "dev idle after turn end")?;
    assert_eq!(supervisor.open_permissions()?.len(), 0);
    let stale_turn = supervisor.answer(&dev, answer("r2", "Deny")).err().map(|error| error.0).unwrap_or_default();
    assert!(stale_turn.contains("stale") && stale_turn.contains("turn ended without an answer"), "got `{stale_turn}`");
    Ok(())
}

#[test]
fn a_crash_clears_requests_with_the_exit_reason_and_restart_keeps_them_stale() -> TestResult {
    let (supervisor, control) = setup_with(None)?;
    let dev = add_stream(&supervisor, "dev")?;
    assert_eq!(supervisor.send(&dev, SendCommand::Prompt("work".to_owned()))?, SendOutcome::Started);
    assert!(control.emit(&dev, AgentEvent::Permission(permission("r1"))));
    wait_permission(&supervisor, &dev, "r1")?;
    assert!(control.emit(&dev, AgentEvent::Exited { code: Some(9) }));
    wait_for(|| supervisor.stream(&dev).is_ok_and(|view| view.status == Status::Crashed), "dev crashed")?;
    assert_eq!(supervisor.open_permissions()?.len(), 0);
    let stale = supervisor.answer(&dev, answer("r1", "Allow once")).err().map(|error| error.0).unwrap_or_default();
    assert!(stale.contains("stale") && stale.contains("exited with code 9"), "got `{stale}`");
    assert_eq!(control.calls(&dev).iter().filter(|call| matches!(call, FakeCall::Answer(_))).count(), 0);

    supervisor.restart(&dev)?;
    assert_eq!(supervisor.stream(&dev)?.status, Status::Idle);
    let after_restart =
        supervisor.answer(&dev, answer("r1", "Allow once")).err().map(|error| error.0).unwrap_or_default();
    assert!(after_restart.contains("stale") && after_restart.contains("exited with code 9"));

    assert_eq!(supervisor.send(&dev, SendCommand::Prompt("new turn".to_owned()))?, SendOutcome::Started);
    assert!(control.emit(&dev, AgentEvent::Permission(permission("r1"))));
    wait_permission(&supervisor, &dev, "r1")?;
    supervisor.answer(&dev, answer("r1", "Deny"))?;
    assert_eq!(
        control.calls(&dev).iter().filter(|call| matches!(call, FakeCall::Answer(_))).count(),
        1,
        "a fresh request may reuse an old id after a restart"
    );
    Ok(())
}

#[test]
fn two_streams_show_in_one_socket_permission_list_and_answer_by_is_recorded() -> TestResult {
    let temp = TempDir::new("socket-queue")?;
    let socket_path = temp.path().join("orch.sock");
    let journal_path = temp.path().join(".orch/journal.jsonl");
    let (supervisor, control) = setup_with(Some(journal_path.clone()))?;
    let dev = add_stream(&supervisor, "dev")?;
    let qa = add_stream(&supervisor, "qa")?;
    assert_eq!(supervisor.send(&dev, SendCommand::Prompt("work".to_owned()))?, SendOutcome::Started);
    assert_eq!(supervisor.send(&qa, SendCommand::Prompt("check".to_owned()))?, SendOutcome::Started);
    assert!(control.emit(&dev, AgentEvent::Permission(permission("r1"))));
    assert!(control.emit(&qa, AgentEvent::Permission(permission("r2"))));
    wait_permission(&supervisor, &dev, "r1")?;
    wait_permission(&supervisor, &qa, "r2")?;
    let supervisor = Arc::new(supervisor);
    let server = SocketServer::start(&socket_path, Arc::clone(&supervisor))?;
    let mut client = SocketClient::connect(server.path())?;

    let listed = client.request(Json::object(vec![("command", Json::string("list_permissions"))]))?;
    let permissions = listed.get("permissions").and_then(Json::as_array).ok_or("missing permissions")?;
    assert_eq!(permissions.len(), 2);
    let first = open_permission_from_json(permissions.first().ok_or("missing first permission")?)
        .map_err(|error| std::io::Error::other(error.0))?;
    let second = open_permission_from_json(permissions.get(1).ok_or("missing second permission")?)
        .map_err(|error| std::io::Error::other(error.0))?;
    assert_eq!(first.stream, dev);
    assert_eq!(first.request.id, "r1");
    assert_eq!(second.stream, qa);
    assert_eq!(second.request.id, "r2");
    let round_trip =
        open_permission_from_json(&open_permission_to_json(&first)).map_err(|error| std::io::Error::other(error.0))?;
    assert_eq!(round_trip, first);

    client.request(Json::object(vec![
        ("command", Json::string("answer_permission")),
        ("stream", Json::string("qa")),
        ("request_id", Json::string("r2")),
        ("choice", Json::string("Deny")),
        ("answered_by", Json::string("chief-agent")),
    ]))?;
    let records = journal_records(&journal_path)?;
    assert_eq!(records.len(), 1);
    assert_eq!(
        records.first().and_then(|record| record.get("answered_by")).and_then(Json::as_str),
        Some("chief-agent")
    );
    let listed = client.request(Json::object(vec![("command", Json::string("list_permissions"))]))?;
    let permissions = listed.get("permissions").and_then(Json::as_array).ok_or("missing permissions")?;
    assert_eq!(permissions.len(), 1);
    let remaining = open_permission_from_json(permissions.first().ok_or("missing remaining permission")?)
        .map_err(|error| std::io::Error::other(error.0))?;
    assert_eq!(remaining.stream, dev);
    assert_eq!(remaining.request.id, "r1");

    let error = client
        .request(Json::object(vec![
            ("command", Json::string("answer_permission")),
            ("stream", Json::string("dev")),
            ("request_id", Json::string("r1")),
            ("choice", Json::string("Always")),
        ]))
        .err()
        .map(|error| error.0)
        .unwrap_or_default();
    assert!(error.contains("Always"), "got `{error}`");
    assert_eq!(supervisor.open_permissions()?.len(), 1);
    Ok(())
}
