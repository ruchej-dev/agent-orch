use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use orch_core::json::Json;
use orch_supervisor::{Supervisor, SupervisorConfig, SupervisorEvent, Task, TaskStatus, TaskUpdate};

type TestResult = Result<(), Box<dyn Error>>;

static NEXT: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(name: &str) -> Result<Self, Box<dyn Error>> {
        let unique = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("orch-tasks-{name}-{}-{unique}", std::process::id()));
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

fn drain_events(receiver: &std::sync::mpsc::Receiver<SupervisorEvent>) -> Vec<Task> {
    let mut last = Vec::new();
    while let Ok(event) = receiver.try_recv() {
        if let SupervisorEvent::Tasks { tasks } = event {
            last = tasks;
        }
    }
    last
}

#[test]
fn the_chief_task_list_round_trips_order_persists_and_journals() -> TestResult {
    let temp = TempDir::new("roundtrip")?;
    let state_dir = temp.path().join(".orch");
    let journal_path = state_dir.join("journal.jsonl");
    let config = SupervisorConfig {
        state_dir: Some(state_dir.clone()),
        journal: Some(journal_path.clone()),
        ..SupervisorConfig::default()
    };
    let supervisor = Supervisor::with_config(config.clone())?;
    assert!(supervisor.list_tasks()?.is_empty());
    let events = supervisor.subscribe()?;

    let list =
        supervisor.add_task("chief-agent", "U234", "First task", Some("dev".to_owned()), TaskStatus::Queued, None)?;
    assert_eq!(list.len(), 1);
    assert_eq!(list.first().map(|task| task.id.as_str()), Some("U234"));
    assert_eq!(list.first().and_then(|task| task.stream.as_deref()), Some("dev"));

    let list = supervisor.add_task("chief-agent", "I32", "Second task", None, TaskStatus::Queued, Some(0))?;
    assert_eq!(
        list.iter().map(|task| task.id.as_str()).collect::<Vec<_>>(),
        vec!["I32", "U234"],
        "an explicit position inserts at the top"
    );

    let list =
        supervisor.add_task("chief-agent", "J3", "Third task", Some("dev".to_owned()), TaskStatus::Queued, None)?;
    assert_eq!(list.iter().map(|task| task.id.as_str()).collect::<Vec<_>>(), vec!["I32", "U234", "J3"]);

    let list = supervisor.update_task(
        "chief-agent",
        "U234",
        TaskUpdate { status: Some(TaskStatus::Active), ..TaskUpdate::default() },
    )?;
    let active = list.iter().find(|task| task.id == "U234").ok_or("missing U234")?;
    assert_eq!(active.status, TaskStatus::Active, "a task can be marked active while its stream works");

    let list = supervisor.update_task(
        "chief-agent",
        "U234",
        TaskUpdate { status: Some(TaskStatus::Done), ..TaskUpdate::default() },
    )?;
    let done = list.iter().find(|task| task.id == "U234").ok_or("missing U234")?;
    assert_eq!(done.status, TaskStatus::Done);

    let list =
        supervisor.update_task("chief-agent", "J3", TaskUpdate { position: Some(0), ..TaskUpdate::default() })?;
    assert_eq!(
        list.iter().map(|task| task.id.as_str()).collect::<Vec<_>>(),
        vec!["J3", "I32", "U234"],
        "moving to position zero puts the task on top"
    );

    let list = supervisor.update_task(
        "chief-agent",
        "I32",
        TaskUpdate {
            title: Some("Second task edited".to_owned()),
            stream: Some(Some("qa".to_owned())),
            status: Some(TaskStatus::Cancelled),
            ..TaskUpdate::default()
        },
    )?;
    let edited = list.iter().find(|task| task.id == "I32").ok_or("missing I32")?;
    assert_eq!(
        edited,
        &Task {
            id: "I32".to_owned(),
            title: "Second task edited".to_owned(),
            status: TaskStatus::Cancelled,
            stream: Some("qa".to_owned()),
        }
    );

    let list = supervisor.remove_task("chief-agent", "J3")?;
    assert_eq!(list.iter().map(|task| task.id.as_str()).collect::<Vec<_>>(), vec!["I32", "U234"]);
    assert_eq!(supervisor.list_tasks()?, list);
    assert_eq!(drain_events(&events), list, "every mutation pushes the whole ordered list");

    let stored = Json::parse(&std::fs::read_to_string(state_dir.join("tasks.json"))?)?;
    let stored_tasks = stored.get("tasks").and_then(Json::as_array).ok_or("tasks.json has no tasks array")?;
    assert_eq!(stored_tasks.len(), 2, "the task list is persisted on disk");
    assert_eq!(stored_tasks.first().and_then(|task| task.get("id")).and_then(Json::as_str), Some("I32"));
    assert_eq!(stored_tasks.first().and_then(|task| task.get("status")).and_then(Json::as_str), Some("cancelled"));

    let records = journal_records(&journal_path)?;
    assert_eq!(records.len(), 8, "three adds, four updates and one remove are journaled");
    for record in &records {
        assert_eq!(record.get("type").and_then(Json::as_str), Some("task"));
        assert_eq!(record.get("actor").and_then(Json::as_str), Some("chief-agent"));
    }
    let actions: Vec<&str> = records.iter().filter_map(|record| record.get("action").and_then(Json::as_str)).collect();
    assert_eq!(actions, vec!["add", "add", "add", "update", "update", "update", "update", "remove"]);

    drop(supervisor);
    let reopened = Supervisor::with_config(config)?;
    let restored = reopened.list_tasks()?;
    assert_eq!(restored, list, "the ordered list survives a supervisor restart");
    assert_eq!(restored.first().map(|task| task.title.as_str()), Some("Second task edited"));
    Ok(())
}

#[test]
fn invalid_task_changes_are_refused_without_touching_the_list() -> TestResult {
    let temp = TempDir::new("invalid")?;
    let journal_path = temp.path().join(".orch/journal.jsonl");
    let config = SupervisorConfig {
        state_dir: Some(temp.path().join(".orch")),
        journal: Some(journal_path.clone()),
        ..SupervisorConfig::default()
    };
    let supervisor = Supervisor::with_config(config)?;
    let list = supervisor.add_task("chief-agent", "U234", "First task", None, TaskStatus::Queued, None)?;
    assert_eq!(list.len(), 1);

    let error = supervisor
        .add_task("chief-agent", "U234", "Duplicate", None, TaskStatus::Queued, None)
        .err()
        .map(|error| error.0)
        .unwrap_or_default();
    assert!(error.contains("already exists"), "duplicate id is named: {error}");

    let error = supervisor
        .add_task("chief-agent", "X1", "line\nbreak", None, TaskStatus::Queued, None)
        .err()
        .map(|error| error.0)
        .unwrap_or_default();
    assert!(error.contains("single line"), "control characters are refused: {error}");

    let error = supervisor
        .update_task("chief-agent", "missing", TaskUpdate { status: Some(TaskStatus::Done), ..TaskUpdate::default() })
        .err()
        .map(|error| error.0)
        .unwrap_or_default();
    assert!(error.contains("does not exist"), "missing task is named: {error}");

    let error = supervisor
        .update_task("chief-agent", "U234", TaskUpdate { position: Some(5), ..TaskUpdate::default() })
        .err()
        .map(|error| error.0)
        .unwrap_or_default();
    assert!(error.contains("out of range"), "out-of-range position is refused: {error}");

    let error = supervisor
        .update_task("chief-agent", "U234", TaskUpdate::default())
        .err()
        .map(|error| error.0)
        .unwrap_or_default();
    assert!(error.contains("at least one"), "empty update is refused: {error}");

    let error = supervisor.remove_task("chief-agent", "missing").err().map(|error| error.0).unwrap_or_default();
    assert!(error.contains("does not exist"), "missing remove is named: {error}");

    assert_eq!(supervisor.list_tasks()?.len(), 1, "a refused change leaves the list untouched");
    assert_eq!(journal_records(&journal_path)?.len(), 1, "a refused change writes no journal record");
    Ok(())
}

#[test]
fn a_malformed_task_file_is_a_named_startup_error() -> TestResult {
    let temp = TempDir::new("malformed")?;
    let state_dir = temp.path().join(".orch");
    std::fs::create_dir_all(&state_dir)?;
    std::fs::write(
        state_dir.join("tasks.json"),
        r#"{ "tasks": [ { "id": "U1", "title": "x", "status": "bogus" } ] }"#,
    )?;
    let config = SupervisorConfig { state_dir: Some(state_dir), ..SupervisorConfig::default() };
    let error = Supervisor::with_config(config).err().map(|error| error.0).unwrap_or_default();
    assert!(error.contains("invalid task list"), "malformed file is a named error: {error}");
    assert!(error.contains("bogus"), "the error names the bad status: {error}");
    Ok(())
}
