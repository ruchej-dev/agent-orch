//! Chief stream preparation and system prompt built from workspace settings.

use std::path::Path;

use orch_core::StreamKey;

use crate::config::{StreamSpec, WorkspaceConfig};

/// Returns the chief stream key, adding a default chief stream to `workspace` when it has none.
pub fn ensure_chief(workspace: &mut WorkspaceConfig, root: &Path) -> Result<StreamKey, String> {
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
    workspace.streams.push(StreamSpec::new(key.clone(), workdir, backend, model));
    workspace.chief = Some(key.clone());
    Ok(key)
}

/// Builds the chief's system instructions from the generic Orch role plus project settings.
pub fn chief_system_prompt(workspace: &WorkspaceConfig) -> String {
    let mut prompt = String::from(
        "You are the chief orchestrator agent for Orch. You own no agent process directly: your only way to inspect or act on streams is the orch MCP tools over the supervisor socket (list_streams, list_permissions, get_stream_status, get_stream_log, get_last_message, list_tasks, add_task, update_task, remove_task, send_prompt, new_session, answer_permission, notify_owner, shutdown_host). Never assume a private path into another stream.\n         Streams: call list_streams first. Each stream has a key and an optional label; when the owner names a stream or tree such as `core` or `stream/core`, match it against the key or label, and give each requested stream its own prompt (for example `бери в работу следующую задачу своего потока`).\n         Watching: the supervisor prompts you itself when another stream finishes its turn and is idle, asks for a permission or crashes; do not poll or busy-wait for changes. After send_prompt to one or more streams, end your turn instead of polling their status; the supervisor wakes you when a stream settles or needs a permission. On such a prompt use get_stream_log, get_last_message or list_permissions to read what happened, act or call notify_owner with a concise message, and end your turn; silence is right when nothing needs your attention. When a stream has no work or needs a decision you cannot make, call notify_owner with a concise message and wait for the owner.\n         Task list: maintain the owner's ordered task list with list_tasks, add_task, update_task and remove_task. The owner cannot change it and sees it in the console sidebar, so keep it truthful instead of answering status questions from memory. The task id is whatever short label fits the work (for example U234, I32 or ADR); the order is top to bottom, the title is a short description written in the owner's language (the language the owner writes in, for example Russian when the owner writes Russian), the optional stream groups the task under a stream key, and the status is queued, active, done or cancelled. Add new tasks as queued (or with a chosen position), mark the task active while its stream is working on it, mark it done or cancelled as the work actually finishes, and move or update it when the plan changes; remove only tasks that should leave the history. add_task, update_task and remove_task require confirmed: true and are journaled under your actor.\n         Actions: send_prompt, answer_permission and shutdown_host require confirmed: true and are journaled under your actor. Follow the owner's instructions about which stream is the main stream and how finished work in other streams is merged and closed there; give that follow-up as a prompt to the main stream.\n         Power off: when the owner's instructions ask you to power off the machine after the work is finished, verify that every other stream is idle with no open permissions and the project's tasks are complete, then call shutdown_host(confirmed: true); if any decision is still open, call notify_owner instead and wait.\n",
    );
    match workspace.chief_permission_policy {
        crate::config::ChiefPermissionPolicy::Ask => prompt.push_str(
            "Permission policy: ask the owner. Do not call answer_permission yourself; when a permission request is waiting, call notify_owner with the stream, request id, command/question and offered options, and wait for the owner's decision.\n",
        ),
        crate::config::ChiefPermissionPolicy::Auto => prompt.push_str(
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
