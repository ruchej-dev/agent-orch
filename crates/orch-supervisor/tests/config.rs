use std::path::PathBuf;

use orch_core::{ModelChoice, StreamKey};
use orch_supervisor::{StreamSpec, WorkspaceConfig};

#[test]
fn parses_the_stream_schema_with_an_optional_label_and_provider() -> Result<(), Box<dyn std::error::Error>> {
    let text = r#"{
        "streams": [
            {
                "key": "dev",
                "workdir": "/tmp/dev",
                "label": "development",
                "backend": "fake",
                "model": { "provider": "anthropic", "model": "sonnet" }
            },
            {
                "key": "agent-2",
                "workdir": "/tmp/agent-2",
                "backend": "fake",
                "model": { "model": "local-small" }
            }
        ]
    }"#;
    let config = WorkspaceConfig::parse(text)?;
    assert_eq!(config.streams.len(), 2);
    let first = config.streams.first().ok_or("missing first stream")?;
    assert_eq!(first.key, StreamKey::new("dev")?);
    assert_eq!(first.workdir, PathBuf::from("/tmp/dev"));
    assert_eq!(first.label.as_deref(), Some("development"));
    assert_eq!(first.backend, "fake");
    assert_eq!(first.model, ModelChoice { provider: Some("anthropic".to_owned()), model: "sonnet".to_owned() });
    let second = config.streams.get(1).ok_or("missing second stream")?;
    assert_eq!(second.label, None);
    assert_eq!(second.model, ModelChoice { provider: None, model: "local-small".to_owned() });
    Ok(())
}

#[test]
fn the_stream_row_has_no_project_fields() -> Result<(), Box<dyn std::error::Error>> {
    let config = WorkspaceConfig::parse(
        r#"{ "streams": [ { "key": "dev", "workdir": "/w", "backend": "fake", "model": { "provider": "p", "model": "m" } } ] }"#,
    )?;
    let spec = config.streams.first().ok_or("missing stream")?;
    let StreamSpec { key: _, workdir: _, label: _, group: _, backend: _, model } = spec;
    let ModelChoice { provider: _, model: _ } = model;
    Ok(())
}

#[test]
fn unknown_fields_are_refused_with_their_name() {
    let root = r#"{ "streams": [], "project": "orch" }"#;
    let error = WorkspaceConfig::parse(root).err().map(|error| error.0).unwrap_or_default();
    assert!(error.contains("project"), "error must name the field: {error}");

    let stream = r#"{ "streams": [ { "key": "dev", "workdir": "/w", "backend": "fake", "model": { "model": "m" }, "task": "A1" } ] }"#;
    let error = WorkspaceConfig::parse(stream).err().map(|error| error.0).unwrap_or_default();
    assert!(error.contains("task"), "error must name the field: {error}");

    let model = r#"{ "streams": [ { "key": "dev", "workdir": "/w", "backend": "fake", "model": { "model": "m", "plan": "x" } } ] }"#;
    let error = WorkspaceConfig::parse(model).err().map(|error| error.0).unwrap_or_default();
    assert!(error.contains("plan"), "error must name the field: {error}");
}

#[test]
fn malformed_or_incomplete_rows_are_refused_with_a_sentence() {
    let cases = [
        (r#"{ "streams": "dev" }"#, "`streams` must be an array"),
        (
            r#"{ "streams": [ { "key": "Dev", "workdir": "/w", "backend": "fake", "model": { "model": "m" } } ] }"#,
            "invalid key",
        ),
        (
            r#"{ "streams": [ { "key": "dev", "workdir": "", "backend": "fake", "model": { "model": "m" } } ] }"#,
            "empty `workdir`",
        ),
        (
            r#"{ "streams": [ { "key": "dev", "workdir": "/w", "backend": "", "model": { "model": "m" } } ] }"#,
            "empty `backend`",
        ),
        (r#"{ "streams": [ { "key": "dev", "workdir": "/w", "backend": "fake", "model": {} } ] }"#, "missing `model`"),
        (r#"{ "streams": [ { "key": "dev", "workdir": "/w", "backend": "fake" } ] }"#, "missing `model`"),
        (
            r#"{ "streams": [ { "key": "dev", "workdir": "/w", "backend": "fake", "model": { "model": "m" } }, { "key": "dev", "workdir": "/x", "backend": "fake", "model": { "model": "m" } } ] }"#,
            "appears twice",
        ),
        (r#"{ "streams": [ ], }"#, "expected a string key"),
        (r#"{ "streams": [] } trailing"#, "trailing characters"),
    ];
    for (text, needle) in cases {
        let error = WorkspaceConfig::parse(text).err().map(|error| error.0).unwrap_or_default();
        assert!(error.contains(needle), "expected `{needle}` in error for {text}, got `{error}`");
    }
}

#[test]
fn duplicate_json_keys_and_control_characters_are_refused() {
    let duplicate = r#"{ "streams": [], "streams": [] }"#;
    let error = WorkspaceConfig::parse(duplicate).err().map(|error| error.0).unwrap_or_default();
    assert!(error.contains("duplicate key"), "got `{error}`");

    let control = "{ \"streams\": [ { \"key\": \"dev\u{01}\", \"workdir\": \"/w\" } ] }";
    let error = WorkspaceConfig::parse(control).err().map(|error| error.0).unwrap_or_default();
    assert!(error.contains("control character"), "got `{error}`");

    let bad_escape = r#"{ "streams": "\q" }"#;
    let error = WorkspaceConfig::parse(bad_escape).err().map(|error| error.0).unwrap_or_default();
    assert!(error.contains("unknown escape"), "got `{error}`");
}

#[test]
fn unicode_escapes_decode_in_strings() -> Result<(), Box<dyn std::error::Error>> {
    let text = r#"{ "streams": [ { "key": "dev", "workdir": "/w", "label": "caf\u00e9 \ud83d\ude00", "backend": "fake", "model": { "model": "m" } } ] }"#;
    let config = WorkspaceConfig::parse(text)?;
    assert_eq!(config.streams.first().and_then(|spec| spec.label.as_deref()), Some("café 😀"));
    Ok(())
}

#[test]
fn the_model_profile_round_trips_through_the_config_file() -> Result<(), Box<dyn std::error::Error>> {
    let text = r#"{
        "streams": [
            {
                "key": "dev",
                "workdir": "/tmp/dev",
                "label": "development",
                "backend": "fake",
                "model": { "provider": "anthropic", "model": "sonnet" }
            },
            {
                "key": "qa",
                "workdir": "/tmp/qa",
                "backend": "fake",
                "model": { "model": "local-small" }
            }
        ]
    }"#;
    let config = WorkspaceConfig::parse(text)?;
    let serialized = config.to_json_string();
    let reparsed = WorkspaceConfig::parse(&serialized)?;
    assert_eq!(reparsed, config);
    assert!(!serialized.contains("\"provider\":null"), "an absent optional provider stays absent: {serialized}");
    let dir = std::env::temp_dir().join(format!("orch-config-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("orch.json");
    config.save(&path)?;
    let loaded = WorkspaceConfig::load(&path)?;
    assert_eq!(loaded, config);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_dir(&dir);
    Ok(())
}

#[test]
fn a_chief_reference_names_an_existing_stream_and_round_trips() -> Result<(), Box<dyn std::error::Error>> {
    let text = r#"{ "streams": [ { "key": "dev", "workdir": "/tmp/dev", "backend": "pi", "model": { "model": "m" } }, { "key": "chief", "workdir": "/tmp/chief", "backend": "pi", "model": { "model": "m" } } ], "chief": "chief" }"#;
    let config = WorkspaceConfig::parse(text)?;
    assert_eq!(config.chief, Some(StreamKey::new("chief")?));
    let reparsed = WorkspaceConfig::parse(&config.to_json_string())?;
    assert_eq!(reparsed, config);
    let missing = r#"{ "streams": [ { "key": "dev", "workdir": "/tmp/dev", "backend": "pi", "model": { "model": "m" } } ], "chief": "ghost" }"#;
    let error = WorkspaceConfig::parse(missing).err().map(|error| error.0).unwrap_or_default();
    assert!(error.contains("ghost") && error.contains("chief"), "error names the missing chief stream: {error}");
    Ok(())
}

#[test]
fn chief_object_settings_store_instructions_policy_and_rules() -> Result<(), Box<dyn std::error::Error>> {
    let text = r#"{ "streams": [ { "key": "dev", "workdir": "/tmp/dev", "backend": "pi", "model": { "model": "m" } } ], "chief": { "stream": null, "instructions": "Main stream is dev.", "permission_policy": "auto", "permission_rules": ["never read ~/.ssh"] } }"#;
    let config = WorkspaceConfig::parse(text)?;
    assert_eq!(config.chief, None);
    assert_eq!(config.chief_instructions.as_deref(), Some("Main stream is dev."));
    assert_eq!(config.chief_permission_policy, orch_supervisor::ChiefPermissionPolicy::Auto);
    assert_eq!(config.chief_permission_rules, vec!["never read ~/.ssh".to_owned()]);
    let reparsed = WorkspaceConfig::parse(&config.to_json_string())?;
    assert_eq!(reparsed, config);
    let bad = r#"{ "streams": [], "chief": { "permission_policy": "maybe" } }"#;
    let error = WorkspaceConfig::parse(bad).err().map(|error| error.0).unwrap_or_default();
    assert!(error.contains("ask") && error.contains("auto"), "policy error names allowed values: {error}");
    Ok(())
}

#[test]
fn idle_sleep_seconds_round_trips_and_refuses_bad_values() -> Result<(), Box<dyn std::error::Error>> {
    let text = r#"{ "streams": [ { "key": "dev", "workdir": "/tmp/dev", "backend": "fake", "model": { "model": "m" } } ], "idle_sleep_seconds": 45 }"#;
    let config = WorkspaceConfig::parse(text)?;
    assert_eq!(config.idle_sleep_seconds, Some(45));
    let reparsed = WorkspaceConfig::parse(&config.to_json_string())?;
    assert_eq!(reparsed, config);
    for (bad, needle) in [
        (r#"{ "streams": [], "idle_sleep_seconds": -1 }"#, "non-negative integer"),
        (r#"{ "streams": [], "idle_sleep_seconds": "soon" }"#, "non-negative integer"),
        (r#"{ "streams": [], "idle_sleep_seconds": 1.5 }"#, "non-negative integer"),
    ] {
        let error = WorkspaceConfig::parse(bad).err().map(|error| error.0).unwrap_or_default();
        assert!(error.contains(needle), "expected `{needle}` in `{error}` for {bad}");
    }
    Ok(())
}

#[test]
fn chief_permission_overrides_parse_and_round_trip() -> Result<(), Box<dyn std::error::Error>> {
    let text = r#"{ "streams": [], "chief": { "stream": null, "permission": { "allow": { "paths": ["/var/tmp/*"], "commands": ["cargo *"] }, "deny": { "paths": ["**/custom-secret/**"], "commands": ["curl *"] } } } }"#;
    let config = WorkspaceConfig::parse(text)?;
    assert_eq!(config.chief_permissions.allow_paths, vec!["/var/tmp/*".to_owned()]);
    assert_eq!(config.chief_permissions.allow_commands, vec!["cargo *".to_owned()]);
    assert_eq!(config.chief_permissions.deny_paths, vec!["**/custom-secret/**".to_owned()]);
    assert_eq!(config.chief_permissions.deny_commands, vec!["curl *".to_owned()]);
    let reparsed = WorkspaceConfig::parse(&config.to_json_string())?;
    assert_eq!(reparsed, config);
    for (bad, needle) in [
        (r#"{ "streams": [], "chief": { "permission": [] } }"#, "must be a JSON object"),
        (r#"{ "streams": [], "chief": { "permission": { "allow": [] } } }"#, "must be a JSON object"),
        (r#"{ "streams": [], "chief": { "permission": { "allow": { "ports": ["80"] } } } }"#, "unknown field `ports`"),
        (r#"{ "streams": [], "chief": { "permission": { "deny": { "paths": [""] } } } }"#, "non-empty string"),
        (r#"{ "streams": [], "chief": { "permission": { "deny": { "paths": "x" } } } }"#, "must be an array"),
    ] {
        let error = WorkspaceConfig::parse(bad).err().map(|error| error.0).unwrap_or_default();
        assert!(error.contains(needle), "expected `{needle}` in `{error}` for {bad}");
    }
    Ok(())
}

#[test]
fn optional_group_round_trips_and_empty_group_is_refused() -> Result<(), Box<dyn std::error::Error>> {
    let text = r#"{
        "streams": [
            { "key": "dev", "workdir": "/tmp/dev", "group": "core", "backend": "fake", "model": { "model": "m" } },
            { "key": "qa", "workdir": "/tmp/qa", "backend": "fake", "model": { "model": "m" } }
        ]
    }"#;
    let config = WorkspaceConfig::parse(text)?;
    assert_eq!(config.streams.first().and_then(|spec| spec.group.as_deref()), Some("core"));
    assert_eq!(config.streams.get(1).and_then(|spec| spec.group.as_deref()), None);
    let serialized = config.to_json_string();
    assert!(serialized.contains("\"group\":\"core\""), "group serializes: {serialized}");
    let reparsed = WorkspaceConfig::parse(&serialized)?;
    assert_eq!(reparsed, config, "group round-trips through json");
    for empty in ["", "   "] {
        let bad = format!(
            r#"{{ "streams": [ {{ "key": "dev", "workdir": "/w", "group": "{empty}", "backend": "fake", "model": {{ "model": "m" }} }} ] }}"#
        );
        let error = WorkspaceConfig::parse(&bad).err().map(|error| error.0).unwrap_or_default();
        assert!(error.contains("empty `group`"), "empty group is refused: {error}");
    }
    Ok(())
}

#[test]
fn config_load_keeps_a_stream_with_a_missing_workdir_for_startup_reporting() -> Result<(), Box<dyn std::error::Error>> {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let root = std::env::temp_dir().join(format!("orch-config-missing-{}-{unique}", std::process::id()));
    let ok_dir = root.join("ok");
    let gone_dir = root.join("gone");
    std::fs::create_dir_all(&ok_dir)?;
    let config_path = root.join("orch.json");
    let text = format!(
        r#"{{ "streams": [
            {{ "key": "dev", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m1" }} }},
            {{ "key": "stale", "workdir": "{}", "backend": "fake", "model": {{ "provider": "p", "model": "m2" }} }}
        ] }}"#,
        ok_dir.display(),
        gone_dir.display()
    );
    std::fs::write(&config_path, text)?;
    let config = WorkspaceConfig::load(&config_path)?;
    assert_eq!(config.streams.len(), 2, "the missing-workdir row stays in the loaded config");
    let dev = config.streams.first().ok_or("missing dev")?;
    assert_eq!(dev.missing_workdir_message(), None, "an existing workdir needs no warning");
    let stale = config.streams.get(1).ok_or("missing stale")?;
    assert_eq!(stale.workdir, gone_dir);
    let message = stale.missing_workdir_message().ok_or("missing workdir must be reported")?;
    assert!(message.contains("stale"), "message names the stream: {message}");
    assert!(message.contains(&gone_dir.display().to_string()), "message names the path: {message}");
    assert!(message.contains("no longer exists"), "message is actionable: {message}");
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn assistant_section_parses_round_trips_and_validates() -> Result<(), Box<dyn std::error::Error>> {
    let config = WorkspaceConfig::parse(
        r#"{ "streams": [
            { "key": "dev", "workdir": "/tmp/dev", "backend": "fake", "model": { "model": "m" } }
        ], "assistant": { "stream": "assistant" } }"#,
    )?;
    assert_eq!(config.assistant, Some(StreamKey::new("assistant")?));
    let serialized = config.to_json_string();
    assert!(serialized.contains("\"assistant\""), "assistant section serializes: {serialized}");
    assert_eq!(WorkspaceConfig::parse(&serialized)?, config, "assistant section round-trips");

    let string_form = WorkspaceConfig::parse(
        r#"{ "streams": [
            { "key": "assistant", "workdir": "/tmp/assistant", "backend": "fake", "model": { "model": "m" } }
        ], "assistant": "assistant" }"#,
    )?;
    assert_eq!(string_form.assistant, Some(StreamKey::new("assistant")?));

    let bad_name = WorkspaceConfig::parse(r#"{ "streams": [], "assistant": "helper" }"#)
        .err()
        .map(|error| error.0)
        .unwrap_or_default();
    assert!(bad_name.contains("assistant") && bad_name.contains("helper"), "missing stream is named: {bad_name}");

    let unknown = WorkspaceConfig::parse(r#"{ "streams": [], "assistant": { "project": "x" } }"#)
        .err()
        .map(|error| error.0)
        .unwrap_or_default();
    assert!(unknown.contains("project"), "unknown assistant field is named: {unknown}");
    Ok(())
}
