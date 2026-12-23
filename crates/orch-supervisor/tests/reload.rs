use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use orch_core::{AgentEvent, AgentUsage, ModelChoice, Status, StreamKey};
use orch_supervisor::fake::{FakeBackend, FakeCall};
use orch_supervisor::{
    ChiefAccessUpdate, ChiefPermissionPolicy, PermissionRules, Supervisor, SupervisorConfig, WorkspaceConfig,
    chief_system_prompt,
};

type TestResult = Result<(), Box<dyn Error>>;

static NEXT: AtomicU64 = AtomicU64::new(0);

struct TempRoot {
    path: PathBuf,
}

impl TempRoot {
    fn new(name: &str) -> Result<Self, Box<dyn Error>> {
        let unique = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("orch-reload-{name}-{}-{unique}", std::process::id()));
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

fn model(name: &str) -> ModelChoice {
    ModelChoice { provider: Some("p".to_owned()), model: name.to_owned() }
}

fn write_config(path: &Path, text: &str) -> Result<(), Box<dyn Error>> {
    std::fs::write(path, text)?;
    Ok(())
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

fn start_supervisor(
    temp: &TempRoot,
    config_path: &Path,
    text: &str,
    poll_interval: Duration,
) -> Result<(Supervisor, orch_supervisor::fake::FakeControl), Box<dyn Error>> {
    write_config(config_path, text)?;
    let workspace = WorkspaceConfig::parse(text)?;
    let state_dir = temp.path().join(".orch");
    let config = SupervisorConfig {
        chief: workspace.chief.clone(),
        chief_instructions: Some(chief_system_prompt(&workspace)),
        config_path: Some(config_path.to_path_buf()),
        state_dir: Some(state_dir),
        journal: Some(temp.path().join(".orch/journal.jsonl")),
        resource_sample_interval: poll_interval,
        ..SupervisorConfig::default()
    };
    let supervisor = Supervisor::with_config(config)?;
    let (backend, control) = FakeBackend::new();
    supervisor.register_backend("fake", Box::new(backend))?;
    for spec in &workspace.streams {
        supervisor.add_stream(spec.clone())?;
    }
    let chief = key("chief")?;
    wait_for(
        || {
            supervisor
                .recent_events(&chief, None)
                .is_ok_and(|events| events.iter().any(|logged| matches!(logged.event, AgentEvent::Started { .. })))
        },
        "chief started",
    )?;
    Ok((supervisor, control))
}

fn config_text(
    extra_stream: Option<&str>,
    dev_model: &str,
    dev_label: &str,
    dev_workdir: &Path,
    chief_dir: &Path,
    chief_instructions: &str,
) -> String {
    let extra = extra_stream.map(|stream| format!(",\n        {stream}")).unwrap_or_default();
    format!(
        r#"{{ "streams": [
        {{ "key": "dev", "workdir": "{}", "label": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "{}" }} }},
        {{ "key": "chief", "workdir": "{}", "label": "chief agent", "backend": "fake", "model": {{ "provider": "p", "model": "m3" }} }}{extra}
    ], "chief": {{ "stream": "chief", "permission_policy": "ask", "instructions": "{}" }} }}"#,
        dev_workdir.display(),
        dev_label,
        dev_model,
        chief_dir.display(),
        chief_instructions
    )
}

#[test]
fn reload_adds_updates_and_removes_streams_while_keeping_unchanged_runtime_state() -> TestResult {
    let temp = TempRoot::new("live")?;
    let config_path = temp.path().join("orch.json");
    let dev_dir = temp.path().join("dev");
    let qa_dir = temp.path().join("qa");
    let feat_dir = temp.path().join("feat");
    let dev_dir_two = temp.path().join("dev-two");
    for dir in [&dev_dir, &qa_dir, &feat_dir, &dev_dir_two] {
        std::fs::create_dir_all(dir)?;
    }
    let chief_dir = temp.path().join("chief");
    std::fs::create_dir_all(&chief_dir)?;
    let initial = format!(
        r#"{{ "streams": [
        {{ "key": "dev", "workdir": "{}", "label": "old label", "backend": "fake", "model": {{ "provider": "p", "model": "m1" }} }},
        {{ "key": "qa", "workdir": "{}", "label": "qa", "backend": "fake", "model": {{ "provider": "p", "model": "m2" }} }},
        {{ "key": "chief", "workdir": "{}", "label": "chief agent", "backend": "fake", "model": {{ "provider": "p", "model": "m3" }} }}
    ], "chief": {{ "stream": "chief", "permission_policy": "ask", "instructions": "initial" }} }}"#,
        dev_dir.display(),
        qa_dir.display(),
        chief_dir.display()
    );
    let (supervisor, control) = start_supervisor(&temp, &config_path, &initial, Duration::from_secs(1))?;
    control.enable_resume();
    let dev = key("dev")?;
    let qa = key("qa")?;
    let chief = key("chief")?;
    let feat = key("feat")?;
    assert_eq!(supervisor.stream(&dev)?.status, Status::Sleeping, "dev starts sleeping under a chief");
    supervisor.start_stream(&dev)?;
    wait_for(|| supervisor.stream(&dev).is_ok_and(|view| view.status == Status::Idle), "dev idle")?;
    assert!(control.emit(&dev, AgentEvent::Message { text: "kept line".to_owned() }));
    assert!(control.emit(
        &dev,
        AgentEvent::Usage(AgentUsage {
            input: 10,
            output: 20,
            cache_read: 0,
            cache_write: 0,
            total_tokens: 50,
            cost_micros: 7,
            context_window: Some(100),
            auto_compact: Some(true),
        })
    ));
    wait_for(|| supervisor.stream(&dev).is_ok_and(|view| view.usage.context_tokens == 50), "dev usage recorded")?;
    let dev_launches_before = control.launches(&dev).len();
    let chief_launches_before = control.launches(&chief).len();
    let qa_snapshot = temp.path().join(".orch/streams/qa.json");
    assert!(qa_snapshot.is_file(), "qa has a snapshot before removal");

    let extra = format!(
        "{{ \"key\": \"feat\", \"workdir\": \"{}\", \"label\": \"feature\", \"backend\": \"fake\", \"model\": {{ \"provider\": \"p\", \"model\": \"m4\" }} }}",
        feat_dir.display()
    );
    let updated = config_text(Some(&extra), "m1-new", "new label", &dev_dir, &chief_dir, "initial");
    write_config(&config_path, &updated)?;
    let summary = supervisor.reload()?;
    assert_eq!(summary.added, vec![feat.clone()]);
    assert_eq!(summary.removed, vec![qa.clone()]);
    assert_eq!(summary.updated, vec![dev.clone()]);
    let listed: Vec<StreamKey> = supervisor.list_streams()?.into_iter().map(|view| view.key).collect();
    assert_eq!(listed, vec![dev.clone(), chief.clone(), feat.clone()], "order follows the reloaded config");
    assert!(supervisor.stream(&qa).is_err(), "removed stream is gone from the supervisor");
    assert!(!qa_snapshot.is_file(), "removed stream snapshot is deleted");
    assert!(control.launches(&qa).is_empty());

    let dev_view = supervisor.stream(&dev)?;
    assert_eq!(dev_view.label.as_deref(), Some("new label"));
    assert_eq!(dev_view.model, model("m1-new"));
    assert_eq!(dev_view.status, Status::Idle, "dev's turn is not interrupted");
    assert_eq!(dev_view.usage.context_tokens, 50, "usage survives the reload");
    assert_eq!(control.launches(&dev).len(), dev_launches_before, "model change does not relaunch the session");
    assert!(
        control.calls(&dev).iter().any(|call| matches!(call, FakeCall::SetModel(next) if next == &model("m1-new"))),
        "the live session receives the new model"
    );
    assert!(
        supervisor
            .recent_events(&dev, None)?
            .iter()
            .any(|logged| logged.event == AgentEvent::Message { text: "kept line".to_owned() }),
        "the transcript survives the reload"
    );
    assert_eq!(supervisor.stream(&feat)?.status, Status::Sleeping, "new streams start sleeping");
    assert!(control.launches(&feat).is_empty());
    assert_eq!(control.launches(&chief).len(), chief_launches_before, "unchanged chief stays live");
    assert_eq!(supervisor.stream(&chief)?.status, Status::Idle);

    let moved = config_text(Some(&extra), "m1-new", "new label", &dev_dir_two, &chief_dir, "initial");
    write_config(&config_path, &moved)?;
    let summary = supervisor.reload()?;
    assert_eq!(summary.updated, vec![dev.clone()]);
    assert_eq!(supervisor.stream(&dev)?.workdir, dev_dir_two);
    assert!(control.launches(&dev).len() > dev_launches_before, "workdir change relaunches an idle stream");
    let launch = control.launches(&dev).last().cloned().ok_or("dev launched")?;
    assert_eq!(launch.workdir, dev_dir_two);
    assert_eq!(launch.resume.as_deref(), Some("fake:dev"), "the resumed session keeps its token");
    assert_eq!(supervisor.stream(&dev)?.usage.context_tokens, 50, "usage still survives the relaunch");
    assert_eq!(supervisor.stream(&chief)?.status, Status::Idle);
    Ok(())
}

#[test]
fn reload_refuses_changes_to_busy_streams_with_a_readable_sentence() -> TestResult {
    let temp = TempRoot::new("busy")?;
    let config_path = temp.path().join("orch.json");
    let dev_dir = temp.path().join("dev");
    let other_dir = temp.path().join("other");
    let chief_dir = temp.path().join("chief");
    for dir in [&dev_dir, &other_dir, &chief_dir] {
        std::fs::create_dir_all(dir)?;
    }
    let initial = format!(
        r#"{{ "streams": [
        {{ "key": "dev", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m1" }} }},
        {{ "key": "chief", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m3" }} }}
    ], "chief": {{ "stream": "chief", "permission_policy": "ask", "instructions": "initial" }} }}"#,
        dev_dir.display(),
        chief_dir.display()
    );
    let (supervisor, control) = start_supervisor(&temp, &config_path, &initial, Duration::from_secs(1))?;
    let dev = key("dev")?;
    let chief = key("chief")?;
    supervisor.start_stream(&dev)?;
    wait_for(|| supervisor.stream(&dev).is_ok_and(|view| view.status == Status::Idle), "dev idle")?;
    supervisor.send(&dev, orch_supervisor::SendCommand::Prompt("work".to_owned()))?;
    wait_for(|| supervisor.stream(&dev).is_ok_and(|view| view.status == Status::Working), "dev working")?;

    let moved = format!(
        r#"{{ "streams": [
        {{ "key": "dev", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m1" }} }},
        {{ "key": "chief", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m3" }} }}
    ], "chief": {{ "stream": "chief", "permission_policy": "ask", "instructions": "initial" }} }}"#,
        other_dir.display(),
        chief_dir.display()
    );
    write_config(&config_path, &moved)?;
    let error = supervisor.reload().err().map(|error| error.0).unwrap_or_default();
    assert!(error.contains("dev") && error.contains("working"), "busy refusal names stream and status: {error}");
    assert_eq!(supervisor.stream(&dev)?.workdir, dev_dir, "the refused change is not applied");

    let without_dev = format!(
        r#"{{ "streams": [
        {{ "key": "chief", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m3" }} }}
    ], "chief": {{ "stream": "chief", "permission_policy": "ask", "instructions": "initial" }} }}"#,
        chief_dir.display()
    );
    write_config(&config_path, &without_dev)?;
    let error = supervisor.reload().err().map(|error| error.0).unwrap_or_default();
    assert!(error.contains("remove stream `dev`") && error.contains("working"), "removal refusal is readable: {error}");
    assert!(supervisor.stream(&dev).is_ok(), "the busy stream stays registered");

    assert!(control.emit(&dev, AgentEvent::TurnEnded));
    wait_for(|| supervisor.stream(&dev).is_ok_and(|view| view.status == Status::Idle), "dev idle after turn")?;
    let summary = supervisor.reload()?;
    assert_eq!(summary.removed, vec![dev.clone()]);

    if supervisor.stream(&chief)?.status == Status::Working {
        assert!(control.emit(&chief, AgentEvent::TurnEnded));
        wait_for(|| supervisor.stream(&chief).is_ok_and(|view| view.status == Status::Idle), "chief idle")?;
    }
    supervisor.send(&chief, orch_supervisor::SendCommand::Prompt("think".to_owned()))?;
    wait_for(|| supervisor.stream(&chief).is_ok_and(|view| view.status == Status::Working), "chief working")?;
    let changed = format!(
        r#"{{ "streams": [
        {{ "key": "chief", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m3" }} }}
    ], "chief": {{ "stream": "chief", "permission_policy": "ask", "instructions": "changed" }} }}"#,
        chief_dir.display()
    );
    write_config(&config_path, &changed)?;
    let error = supervisor.reload().err().map(|error| error.0).unwrap_or_default();
    assert!(error.contains("chief") && error.contains("working"), "chief settings are refused while busy: {error}");
    assert!(control.emit(&chief, AgentEvent::TurnEnded));
    wait_for(|| supervisor.stream(&chief).is_ok_and(|view| view.status == Status::Idle), "chief idle")?;
    let launches_before = control.launches(&chief).len();
    let summary = supervisor.reload()?;
    assert!(summary.updated.contains(&chief), "the chief setting update is reported");
    assert!(control.launches(&chief).len() > launches_before, "an idle chief is relaunched with the new prompt");
    let launch = control.launches(&chief).last().cloned().ok_or("chief relaunched")?;
    assert!(
        launch.instructions.as_deref().is_some_and(|text| text.contains("changed")),
        "the new chief prompt is applied: {:?}",
        launch.instructions
    );
    Ok(())
}

#[test]
fn editing_the_config_file_is_picked_up_without_restarting() -> TestResult {
    let temp = TempRoot::new("watch")?;
    let config_path = temp.path().join("orch.json");
    let dev_dir = temp.path().join("dev");
    let watcher_dir = temp.path().join("watcher");
    let chief_dir = temp.path().join("chief");
    for dir in [&dev_dir, &watcher_dir, &chief_dir] {
        std::fs::create_dir_all(dir)?;
    }
    let initial = format!(
        r#"{{ "streams": [
        {{ "key": "dev", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m1" }} }},
        {{ "key": "chief", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m3" }} }}
    ], "chief": {{ "stream": "chief", "permission_policy": "ask", "instructions": "initial" }}, "idle_sleep_seconds": 3600 }}"#,
        dev_dir.display(),
        chief_dir.display()
    );
    let (supervisor, _control) = start_supervisor(&temp, &config_path, &initial, Duration::from_millis(20))?;
    let watcher = key("watcher")?;
    std::thread::sleep(Duration::from_millis(20));
    let changed = format!(
        r#"{{ "streams": [
        {{ "key": "dev", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m1" }} }},
        {{ "key": "watcher", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m2" }} }},
        {{ "key": "chief", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m3" }} }}
    ], "chief": {{ "stream": "chief", "permission_policy": "ask", "instructions": "initial" }}, "idle_sleep_seconds": 3600 }}"#,
        dev_dir.display(),
        watcher_dir.display(),
        chief_dir.display()
    );
    write_config(&config_path, &changed)?;
    wait_for(|| supervisor.stream(&watcher).is_ok(), "new stream picked up from the edited config")?;
    assert_eq!(supervisor.stream(&watcher)?.status, Status::Sleeping);
    Ok(())
}

#[test]
fn reload_updates_the_idle_sleep_policy() -> TestResult {
    let temp = TempRoot::new("idle-sleep")?;
    let config_path = temp.path().join("orch.json");
    let dev_dir = temp.path().join("dev");
    let chief_dir = temp.path().join("chief");
    for dir in [&dev_dir, &chief_dir] {
        std::fs::create_dir_all(dir)?;
    }
    let initial = format!(
        r#"{{ "streams": [
        {{ "key": "dev", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m1" }} }},
        {{ "key": "chief", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m3" }} }}
    ], "chief": {{ "stream": "chief", "permission_policy": "ask", "instructions": "initial" }}, "idle_sleep_seconds": 0 }}"#,
        dev_dir.display(),
        chief_dir.display()
    );
    let (supervisor, _control) = start_supervisor(&temp, &config_path, &initial, Duration::from_secs(1))?;
    let dev = key("dev")?;
    supervisor.start_stream(&dev)?;
    wait_for(|| supervisor.stream(&dev).is_ok_and(|view| view.status == Status::Idle), "dev idle")?;
    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(supervisor.stream(&dev)?.status, Status::Idle, "zero seconds disables idle sleeping");

    let faster = initial.replace("\"idle_sleep_seconds\": 0", "\"idle_sleep_seconds\": 1");
    write_config(&config_path, &faster)?;
    supervisor.reload()?;
    wait_for(|| supervisor.stream(&dev).is_ok_and(|view| view.status == Status::Sleeping), "dev sleeps after reload")?;
    Ok(())
}

#[test]
fn reload_applies_a_changed_chief_permission_policy_to_the_next_chief_launch() -> TestResult {
    let temp = TempRoot::new("policy")?;
    let config_path = temp.path().join("orch.json");
    let dev_dir = temp.path().join("dev");
    let chief_dir = temp.path().join("chief");
    for dir in [&dev_dir, &chief_dir] {
        std::fs::create_dir_all(dir)?;
    }
    let config_with = |policy: &str| {
        format!(
            r#"{{ "streams": [
        {{ "key": "dev", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m1" }} }},
        {{ "key": "chief", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m3" }} }}
    ], "chief": {{ "stream": "chief", "permission_policy": "{}", "instructions": "initial" }} }}"#,
            dev_dir.display(),
            chief_dir.display(),
            policy
        )
    };
    let initial = config_with("ask");
    write_config(&config_path, &initial)?;
    let workspace = WorkspaceConfig::parse(&initial)?;
    let tool_server = orch_supervisor::ToolServer {
        name: orch_supervisor::TOOL_SERVER_NAME.to_owned(),
        command: PathBuf::from("/usr/local/bin/orch"),
        args: vec![
            "mcp".to_owned(),
            "--socket".to_owned(),
            "/tmp/orch.sock".to_owned(),
            "--permission-policy".to_owned(),
            "ask".to_owned(),
        ],
    };
    let supervisor = Supervisor::with_config(SupervisorConfig {
        chief: Some(key("chief")?),
        chief_instructions: Some(chief_system_prompt(&workspace)),
        tool_server: Some(tool_server),
        config_path: Some(config_path.clone()),
        ..SupervisorConfig::default()
    })?;
    let (backend, control) = FakeBackend::new();
    supervisor.register_backend("fake", Box::new(backend))?;
    for spec in &workspace.streams {
        supervisor.add_stream(spec.clone())?;
    }
    let chief = key("chief")?;
    wait_for(|| control.launches(&chief).len() == 1, "chief launched")?;
    write_config(&config_path, &config_with("auto"))?;
    let summary = supervisor.reload()?;
    assert!(summary.updated.contains(&chief), "chief settings changed");
    let launch = control.launches(&chief).last().cloned().ok_or("chief relaunched")?;
    assert_eq!(control.launches(&chief).len(), 2, "the idle chief is relaunched once");
    let server = launch.tool_server.ok_or("chief keeps the supervisor tool server")?;
    let policy_pos = server.args.iter().position(|arg| arg == "--permission-policy");
    assert_eq!(
        policy_pos.and_then(|index| server.args.get(index.saturating_add(1))).map(String::as_str),
        Some("auto"),
        "the MCP tool server receives the new policy: {:?}",
        server.args
    );
    assert!(
        launch.instructions.as_deref().is_some_and(|text| text.contains("Permission policy: you may answer")),
        "the new chief prompt reflects the policy"
    );
    Ok(())
}

#[test]
fn reload_applies_changed_chief_permission_overrides_on_chief_relaunch() -> TestResult {
    let temp = TempRoot::new("chief-permissions")?;
    let config_path = temp.path().join("orch.json");
    let dev_dir = temp.path().join("dev");
    let chief_dir = temp.path().join("chief");
    for dir in [&dev_dir, &chief_dir] {
        std::fs::create_dir_all(dir)?;
    }
    let initial = format!(
        r#"{{ "streams": [
        {{ "key": "dev", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m1" }} }},
        {{ "key": "chief", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m3" }} }}
    ], "chief": {{ "stream": "chief", "instructions": "initial" }} }}"#,
        dev_dir.display(),
        chief_dir.display()
    );
    let (supervisor, control) = start_supervisor(&temp, &config_path, &initial, Duration::from_secs(1))?;
    let chief = key("chief")?;
    let changed = format!(
        r#"{{ "streams": [
        {{ "key": "dev", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m1" }} }},
        {{ "key": "chief", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m3" }} }}
    ], "chief": {{ "stream": "chief", "instructions": "initial", "permission": {{ "allow": {{ "commands": ["cargo *"] }}, "deny": {{ "commands": ["curl *"] }} }} }} }}"#,
        dev_dir.display(),
        chief_dir.display()
    );
    write_config(&config_path, &changed)?;
    let summary = supervisor.reload()?;
    assert!(summary.updated.contains(&chief), "chief permission change is reported");
    let launch = control.launches(&chief).last().cloned().ok_or("chief relaunched")?;
    assert_eq!(launch.permissions.allow_commands, vec!["cargo *".to_owned()]);
    assert_eq!(launch.permissions.deny_commands, vec!["curl *".to_owned()]);
    Ok(())
}

#[test]
fn update_chief_access_validates_saves_atomically_reloads_journals_and_refuses_busy_chief() -> TestResult {
    let temp = TempRoot::new("access-edit")?;
    let config_path = temp.path().join("orch.json");
    let dev_dir = temp.path().join("dev");
    let chief_dir = temp.path().join("chief");
    for dir in [&dev_dir, &chief_dir] {
        std::fs::create_dir_all(dir)?;
    }
    let initial = format!(
        r#"{{ "streams": [
        {{ "key": "dev", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m1" }} }},
        {{ "key": "chief", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m3" }} }}
    ], "chief": {{ "stream": "chief", "permission_policy": "ask", "instructions": "initial" }} }}"#,
        dev_dir.display(),
        chief_dir.display()
    );
    let (supervisor, control) = start_supervisor(&temp, &config_path, &initial, Duration::from_secs(1))?;
    let chief = key("chief")?;
    control.set_chief_permission_rules(PermissionRules {
        allow_paths: vec!["*".to_owned()],
        deny_paths: vec!["**/.ssh/**".to_owned()],
        allow_commands: vec!["*".to_owned()],
        deny_commands: vec!["sudo *".to_owned()],
    });
    let overrides = PermissionRules {
        allow_paths: vec!["/var/tmp/*".to_owned(), "**/.ssh/**".to_owned()],
        deny_paths: vec!["**/custom/**".to_owned()],
        allow_commands: vec!["cargo *".to_owned()],
        deny_commands: vec!["curl *".to_owned()],
    };
    let access = supervisor.update_chief_access(
        "chief-agent",
        ChiefAccessUpdate {
            policy: Some(ChiefPermissionPolicy::Auto),
            permission_rules: Some(vec!["never read .env files".to_owned()]),
            overrides: Some(overrides.clone()),
        },
    )?;
    assert_eq!(access.policy, "auto");
    assert_eq!(access.rules, vec!["never read .env files".to_owned()]);
    assert_eq!(access.overrides, overrides);
    assert_eq!(access.builtin.deny_paths, vec!["**/.ssh/**".to_owned()]);
    assert!(access.effective.iter().any(|rule| {
        rule.kind == "path" && rule.action == "allow" && rule.pattern == "**/.ssh/**" && rule.shadowed
    }));

    // The saved file is valid config and no temporary file remains.
    let saved = std::fs::read_to_string(&config_path)?;
    let parsed = WorkspaceConfig::parse(&saved)?;
    assert_eq!(parsed.chief_permission_policy, ChiefPermissionPolicy::Auto);
    assert_eq!(parsed.chief_permission_rules, vec!["never read .env files".to_owned()]);
    assert_eq!(parsed.chief_permissions, overrides);
    assert!(!temp.path().join(".orch.json.tmp").exists(), "atomic save leaves no temporary file");

    // The live supervisor and the next chief launch see the new policy and overrides.
    let launch = control.launches(&chief).last().cloned().ok_or("chief relaunched")?;
    assert_eq!(control.launches(&chief).len(), 2, "the idle chief is relaunched with the new settings");
    assert_eq!(launch.permissions, overrides);
    assert!(
        launch.instructions.as_deref().is_some_and(|text| {
            text.contains("never read .env files") && text.contains("Permission policy: you may answer")
        }),
        "the chief prompt carries the new policy and guidance rules"
    );
    let journal = std::fs::read_to_string(temp.path().join(".orch/journal.jsonl"))?;
    assert!(
        journal.contains("\"type\":\"chief_access\"")
            && journal.contains("\"actor\":\"chief-agent\"")
            && journal.contains("\"policy\":\"auto\""),
        "the edit is journaled with its actor: {journal}"
    );

    // A busy chief refuses the edit before writing anything.
    assert_eq!(
        supervisor.send(&chief, orch_supervisor::SendCommand::Prompt("work".to_owned()))?,
        orch_supervisor::SendOutcome::Started
    );
    let before = std::fs::read_to_string(&config_path)?;
    let error = supervisor
        .update_chief_access(
            "person",
            ChiefAccessUpdate { policy: Some(ChiefPermissionPolicy::Ask), ..ChiefAccessUpdate::default() },
        )
        .err()
        .map(|error| error.0)
        .unwrap_or_default();
    assert!(
        error.contains("cannot change chief access") && error.contains("working"),
        "busy refusal is readable: {error}"
    );
    assert_eq!(std::fs::read_to_string(&config_path)?, before, "busy refusal leaves config untouched");

    assert!(control.emit(&chief, AgentEvent::TurnEnded));
    wait_for(|| supervisor.stream(&chief).is_ok_and(|view| view.status == Status::Idle), "chief idle")?;
    let invalid = PermissionRules { allow_paths: vec!["  ".to_owned()], ..PermissionRules::default() };
    let error = supervisor
        .update_chief_access("person", ChiefAccessUpdate { overrides: Some(invalid), ..ChiefAccessUpdate::default() })
        .err()
        .map(|error| error.0)
        .unwrap_or_default();
    assert!(error.contains("invalid") || error.contains("non-empty"), "validation error is readable: {error}");
    assert_eq!(std::fs::read_to_string(&config_path)?, before, "invalid edit leaves config untouched");
    assert!(!temp.path().join(".orch.json.tmp").exists(), "failed save leaves no temporary file");
    Ok(())
}

#[test]
fn reload_updates_stream_group_live_and_persists_it_in_the_snapshot() -> TestResult {
    let temp = TempRoot::new("group")?;
    let config_path = temp.path().join("orch.json");
    let dev_dir = temp.path().join("dev");
    let chief_dir = temp.path().join("chief");
    for dir in [&dev_dir, &chief_dir] {
        std::fs::create_dir_all(dir)?;
    }
    let config_with = |group: Option<&str>| {
        let group_field = group.map(|group| format!(r#", "group": "{group}""#)).unwrap_or_default();
        format!(
            r#"{{ "streams": [
        {{ "key": "dev", "workdir": "{}", "label": "development"{group_field}, "backend": "fake", "model": {{ "provider": "p", "model": "m1" }} }},
        {{ "key": "chief", "workdir": "{}", "label": "chief agent", "backend": "fake", "model": {{ "provider": "p", "model": "m3" }} }}
    ], "chief": {{ "stream": "chief", "permission_policy": "ask", "instructions": "initial" }} }}"#,
            dev_dir.display(),
            chief_dir.display()
        )
    };
    let (supervisor, control) = start_supervisor(&temp, &config_path, &config_with(None), Duration::from_secs(1))?;
    let dev = key("dev")?;
    let chief = key("chief")?;
    wait_for(|| supervisor.stream(&dev).is_ok(), "dev restored")?;
    let launches_before = control.launches(&dev).len();
    assert_eq!(supervisor.stream(&dev)?.group, None);

    write_config(&config_path, &config_with(Some("core")))?;
    let summary = supervisor.reload()?;
    assert!(summary.updated.contains(&dev), "group change is reported as an update");
    let view = supervisor.stream(&dev)?;
    assert_eq!(view.group.as_deref(), Some("core"), "the live stream carries the new group");
    assert_eq!(control.launches(&dev).len(), launches_before, "changing a group does not relaunch the stream");
    let snapshot = std::fs::read_to_string(temp.path().join(".orch/streams/dev.json"))?;
    assert!(snapshot.contains("\"group\":\"core\""), "the group is persisted in the snapshot: {snapshot}");
    let chief_launches = control.launches(&chief).len();
    write_config(&config_path, &config_with(None))?;
    supervisor.reload()?;
    assert_eq!(supervisor.stream(&dev)?.group, None, "removing a group updates the live stream");
    assert_eq!(control.launches(&dev).len(), launches_before, "group removal does not relaunch the stream");
    assert_eq!(control.launches(&chief).len(), chief_launches, "chief is unaffected by a group reload");
    Ok(())
}

#[test]
fn set_group_saves_the_config_updates_the_live_stream_and_persists_the_snapshot() -> TestResult {
    let temp = TempRoot::new("set-group")?;
    let config_path = temp.path().join("orch.json");
    let dev_dir = temp.path().join("dev");
    let chief_dir = temp.path().join("chief");
    for dir in [&dev_dir, &chief_dir] {
        std::fs::create_dir_all(dir)?;
    }
    let initial = format!(
        r#"{{ "streams": [
        {{ "key": "dev", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m1" }} }},
        {{ "key": "chief", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m3" }} }}
    ], "chief": {{ "stream": "chief", "permission_policy": "ask", "instructions": "initial" }} }}"#,
        dev_dir.display(),
        chief_dir.display()
    );
    let (supervisor, control) = start_supervisor(&temp, &config_path, &initial, Duration::from_secs(1))?;
    let dev = key("dev")?;
    wait_for(|| supervisor.stream(&dev).is_ok(), "dev restored")?;
    let launches_before = control.launches(&dev).len();

    let view = supervisor.set_group(&dev, Some(" core ".to_owned()))?;
    assert_eq!(view.group.as_deref(), Some("core"), "the reply carries the trimmed group");
    assert_eq!(supervisor.stream(&dev)?.group.as_deref(), Some("core"));
    assert_eq!(control.launches(&dev).len(), launches_before, "assigning a group never relaunches the stream");
    let saved = WorkspaceConfig::parse(&std::fs::read_to_string(&config_path)?)?;
    let row = saved.streams.iter().find(|spec| spec.key == dev).ok_or("dev row saved")?;
    assert_eq!(row.group.as_deref(), Some("core"), "the config row keeps the group");
    let snapshot = std::fs::read_to_string(temp.path().join(".orch/streams/dev.json"))?;
    assert!(snapshot.contains("\"group\":\"core\""), "the snapshot keeps the group: {snapshot}");

    let view = supervisor.set_group(&dev, None)?;
    assert_eq!(view.group, None, "clearing removes the group");
    let saved = WorkspaceConfig::parse(&std::fs::read_to_string(&config_path)?)?;
    let row = saved.streams.iter().find(|spec| spec.key == dev).ok_or("dev row saved")?;
    assert_eq!(row.group, None, "the cleared group is removed from the file");

    let empty = supervisor.set_group(&dev, Some("   ".to_owned())).err().map(|error| error.0).unwrap_or_default();
    assert!(empty.contains("group name") && empty.contains("empty"), "empty group refusal is readable: {empty}");
    let missing = key("missing")?;
    let unknown = supervisor.set_group(&missing, Some("x".to_owned())).err().map(|error| error.0).unwrap_or_default();
    assert!(unknown.contains("missing"), "unknown stream refusal names the key: {unknown}");
    Ok(())
}

#[test]
fn reload_refuses_a_missing_workdir_row_with_a_sentence_and_keeps_the_old_config() -> TestResult {
    let temp = TempRoot::new("missing-workdir")?;
    let config_path = temp.path().join("orch.json");
    let dev_dir = temp.path().join("dev");
    let chief_dir = temp.path().join("chief");
    let gone_dir = temp.path().join("gone");
    std::fs::create_dir_all(&dev_dir)?;
    std::fs::create_dir_all(&chief_dir)?;
    let initial = config_text(None, "m1", "dev", &dev_dir, &chief_dir, "initial");
    let (supervisor, control) = start_supervisor(&temp, &config_path, &initial, Duration::from_secs(1))?;
    let dev = key("dev")?;
    let chief = key("chief")?;
    let stale = key("stale")?;
    let chief_launches = control.launches(&chief).len();

    let extra = format!(
        "{{ \"key\": \"stale\", \"workdir\": \"{}\", \"backend\": \"fake\", \"model\": {{ \"provider\": \"p\", \"model\": \"m4\" }} }}",
        gone_dir.display()
    );
    let with_missing = config_text(Some(&extra), "m1", "dev", &dev_dir, &chief_dir, "initial");
    write_config(&config_path, &with_missing)?;
    let error = supervisor.reload().err().map(|error| error.0).unwrap_or_default();
    assert!(error.contains("stale"), "the refusal names the stream: {error}");
    assert!(error.contains(&gone_dir.display().to_string()), "the refusal names the missing path: {error}");
    assert!(error.contains("no longer exists"), "the refusal is actionable: {error}");
    assert!(supervisor.stream(&stale).is_err(), "the missing-workdir row is not added");
    assert_eq!(supervisor.stream(&dev)?.workdir, dev_dir, "the old config stays in effect");
    assert_eq!(control.launches(&chief).len(), chief_launches, "the chief is not relaunched");
    assert_eq!(supervisor.stream(&chief)?.status, Status::Idle);

    let moved = config_text(None, "m1", "dev", &gone_dir, &chief_dir, "initial");
    write_config(&config_path, &moved)?;
    let error = supervisor.reload().err().map(|error| error.0).unwrap_or_default();
    assert!(
        error.contains("dev") && error.contains(&gone_dir.display().to_string()),
        "changing to a missing workdir is refused: {error}"
    );
    assert_eq!(supervisor.stream(&dev)?.workdir, dev_dir, "the refused workdir change is not applied");
    Ok(())
}
