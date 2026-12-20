//! Ensures the workspace has a chief stream and knows which stream is the chief.
//!
//! `orch init` writes a chief stream into `orch.json`; for older configs `orch serve` adds one in
//! memory, using the first stream's backend and model and a gitignored `.orch/chief` working
//! directory, so the owner does not have to edit the config by hand.

use std::path::Path;

use orch_core::StreamKey;
use orch_supervisor::{StreamSpec, WorkspaceConfig};

/// Returns the chief stream key, adding a default chief stream to `workspace` when it has none.
pub fn ensure(workspace: &mut WorkspaceConfig, root: &Path) -> Result<StreamKey, String> {
    if let Some(chief) = &workspace.chief
        && workspace.streams.iter().any(|spec| &spec.key == chief)
    {
        return Ok(chief.clone());
    }
    if let Some(chief) = &workspace.chief
        && chief.as_str() != "chief"
    {
        return Err(format!("config `chief` names stream `{chief}`, which is not in `streams`"));
    }
    if workspace.chief.is_none()
        && let Some(existing) = workspace.streams.iter().find(|spec| spec.key.as_str() == "chief")
    {
        let key = existing.key.clone();
        workspace.chief = Some(key.clone());
        return Ok(key);
    }
    let template = workspace
        .streams
        .first()
        .ok_or_else(|| "the config has no streams to take the chief's backend and model from".to_owned())?;
    let backend = template.backend.clone();
    let model = template.model.clone();
    let workdir = root.join(".orch").join("chief");
    std::fs::create_dir_all(&workdir)
        .map_err(|error| format!("cannot create the chief workdir `{}`: {error}", workdir.display()))?;
    let workdir = std::fs::canonicalize(&workdir).unwrap_or(workdir);
    let key = StreamKey::new("chief").map_err(|error| error.0)?;
    workspace.streams.push(StreamSpec::new(key.clone(), workdir, backend, model).with_label("chief agent"));
    workspace.chief = Some(key.clone());
    Ok(key)
}

/// Builds the chief's system instructions from the generic Orch role plus project settings.
pub fn system_prompt(workspace: &WorkspaceConfig) -> String {
    let mut prompt = String::from(
        "You are the chief orchestrator agent for Orch. You own no agent process directly: your only way to inspect or act on streams is the orch MCP tools over the supervisor socket (list_streams, list_permissions, get_stream_status, get_stream_log, get_last_message, send_prompt, new_session, answer_permission, notify_owner). Never assume a private path into another stream.\n         Streams: call list_streams first. Each stream has a key and an optional label; when the owner names a stream or tree such as `core` or `stream/core`, match it against the key or label, and give each requested stream its own prompt (for example `бери в работу следующую задачу своего потока`).\n         Watching: the supervisor prompts you itself when another stream finishes its turn and is idle, asks for a permission or crashes; do not poll or busy-wait for changes. After send_prompt to one or more streams, end your turn instead of polling their status; the supervisor wakes you when a stream settles or needs a permission. On such a prompt use get_stream_log, get_last_message or list_permissions to read what happened, act or call notify_owner with a concise message, and end your turn; silence is right when nothing needs your attention. When a stream has no work or needs a decision you cannot make, call notify_owner with a concise message and wait for the owner.\n         Actions: send_prompt and answer_permission require confirmed: true and are journaled under your actor. Follow the owner's instructions about which stream is the main stream and how finished work in other streams is merged and closed there; give that follow-up as a prompt to the main stream.\n",
    );
    match workspace.chief_permission_policy {
        orch_supervisor::ChiefPermissionPolicy::Ask => prompt.push_str(
            "Permission policy: ask the owner. Do not call answer_permission yourself; when a permission request is waiting, call notify_owner with the stream, request id, command/question and offered options, and wait for the owner's decision.\n",
        ),
        orch_supervisor::ChiefPermissionPolicy::Auto => prompt.push_str(
            "Permission policy: you may answer permission requests yourself with answer_permission(confirmed: true), choosing only an offered option. Rules for deciding: allow safe, read-only, in-workdir commands needed for the task; deny commands that read secrets or credentials (SSH/GPG keys, token/password stores, .env/secret files, browser profiles), copy or upload data outside the work (network exfiltration, unknown remotes), delete or destroy important data (rm -rf, reset --hard on unrelated work, dropping databases), escalate privileges, or touch paths outside the stream workdir unless clearly safe. When a command is ambiguous, risky or not covered by the rules, deny or call notify_owner and wait for the owner.\n",
        ),
    }
    if !workspace.chief_permission_rules.is_empty() {
        prompt.push_str("Project permission rules:\n");
        for rule in &workspace.chief_permission_rules {
            prompt.push_str("- ");
            prompt.push_str(rule);
            prompt.push('\n');
        }
    }
    if let Some(instructions) = &workspace.chief_instructions {
        prompt.push_str("Owner project instructions:\n");
        prompt.push_str(instructions);
        prompt.push('\n');
    }
    prompt
}

#[cfg(test)]
mod tests {
    use super::*;
    use orch_supervisor::WorkspaceConfig;

    #[test]
    fn chief_settings_can_name_the_default_chief_without_a_chief_stream_row() -> Result<(), String> {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.subsec_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!("orch-chief-settings-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&root).map_err(|error| error.to_string())?;
        let mut workspace = WorkspaceConfig::parse(
            r#"{ "streams": [ { "key": "dev", "workdir": "/tmp/dev", "backend": "pi", "model": { "provider": "p", "model": "m" } } ], "chief": { "stream": "chief", "permission_policy": "auto", "instructions": "main is dev" } }"#,
        )
        .map_err(|error| error.0)?;
        assert_eq!(workspace.chief.as_ref().map(StreamKey::as_str), Some("chief"));
        let key = ensure(&mut workspace, &root)?;
        assert_eq!(key.as_str(), "chief");
        assert!(workspace.streams.iter().any(|spec| spec.key.as_str() == "chief"));
        assert_eq!(workspace.chief_permission_policy, orch_supervisor::ChiefPermissionPolicy::Auto);
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn the_chief_prompt_names_its_role_tools_policy_and_project_rules() -> Result<(), String> {
        let workspace = WorkspaceConfig::parse(
            r#"{ "streams": [], "chief": { "stream": null, "permission_policy": "auto", "permission_rules": ["never read ~/.ssh"], "instructions": "The main stream is dev." } }"#,
        )
        .map_err(|error| error.0)?;
        let prompt = system_prompt(&workspace);
        assert!(prompt.contains("chief orchestrator"), "role is named: {prompt}");
        assert!(prompt.contains("list_streams") && prompt.contains("notify_owner"), "tools are listed");
        assert!(prompt.contains("supervisor prompts you"), "event-driven watching is described: {prompt}");
        assert!(
            prompt.contains("After send_prompt") && prompt.contains("end your turn"),
            "polling after a prompt is refused: {prompt}"
        );
        assert!(!prompt.contains("wait_for_change"), "polling tool is not advertised: {prompt}");
        assert!(prompt.contains("Permission policy: you may answer"), "policy is included");
        assert!(prompt.contains("never read ~/.ssh"), "project rule is included");
        assert!(prompt.contains("The main stream is dev."), "project instructions are included");
        Ok(())
    }

    #[test]
    fn a_workspace_without_a_chief_gets_one_from_the_first_stream() -> Result<(), String> {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.subsec_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!("orch-chief-{}-{unique}", std::process::id()));
        std::fs::create_dir_all(&root).map_err(|error| error.to_string())?;
        let mut workspace = WorkspaceConfig::parse(
            r#"{ "streams": [ { "key": "dev", "workdir": "/tmp/dev", "backend": "pi", "model": { "provider": "p", "model": "m" } } ] }"#,
        )
        .map_err(|error| error.0)?;
        let key = ensure(&mut workspace, &root)?;
        assert_eq!(key.as_str(), "chief");
        assert_eq!(workspace.chief.as_ref().map(StreamKey::as_str), Some("chief"));
        let chief = workspace.streams.iter().find(|spec| spec.key.as_str() == "chief").ok_or("missing chief")?;
        assert_eq!(chief.label.as_deref(), Some("chief agent"));
        assert_eq!(chief.backend, "pi");
        assert_eq!(chief.model.provider.as_deref(), Some("p"));
        assert!(chief.workdir.starts_with(std::fs::canonicalize(&root).unwrap_or(root.clone())));
        let before = workspace.streams.len();
        let again = ensure(&mut workspace, &root)?;
        assert_eq!(again.as_str(), "chief");
        assert_eq!(workspace.streams.len(), before, "the chief stream is added once");
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }
}
