//! Assistant stream preparation and system prompt built from workspace settings.

use std::path::Path;

use orch_core::StreamKey;

use crate::config::{StreamSpec, WorkspaceConfig};

/// Returns the assistant stream key, adding a default assistant stream to `workspace` when it has
/// none. The assistant works in `.orch/assistant` with its scratch directory `.orch/assistant/tmp`.
pub fn ensure_assistant(workspace: &mut WorkspaceConfig, root: &Path) -> Result<StreamKey, String> {
    if let Some(assistant) = &workspace.assistant
        && let Some(spec) = workspace.streams.iter().find(|spec| &spec.key == assistant)
    {
        ensure_scratch_dir(&spec.workdir)?;
        return Ok(assistant.clone());
    }
    if let Some(assistant) = &workspace.assistant
        && assistant.as_str() != "assistant"
    {
        return Err(format!("config `assistant` names stream `{assistant}`, which is not in `streams`"));
    }
    if workspace.assistant.is_none()
        && let Some(existing) = workspace.streams.iter().find(|spec| spec.key.as_str() == "assistant")
    {
        let key = existing.key.clone();
        let workdir = existing.workdir.clone();
        workspace.assistant = Some(key.clone());
        ensure_scratch_dir(&workdir)?;
        return Ok(key);
    }
    let template = workspace
        .streams
        .first()
        .ok_or_else(|| "the config has no streams to take the assistant's backend and model from".to_owned())?;
    let backend = template.backend.clone();
    let model = template.model.clone();
    let workdir = root.join(".orch").join("assistant");
    std::fs::create_dir_all(&workdir)
        .map_err(|error| format!("cannot create the assistant workdir `{}`: {error}", workdir.display()))?;
    let workdir = std::fs::canonicalize(&workdir).unwrap_or(workdir);
    ensure_scratch_dir(&workdir)?;
    let key = StreamKey::new("assistant").map_err(|error| error.0)?;
    workspace.streams.push(StreamSpec::new(key.clone(), workdir, backend, model));
    workspace.assistant = Some(key.clone());
    Ok(key)
}

/// Creates the assistant's scratch directory inside an existing workdir, leaving a missing workdir
/// to the supervisor's named missing-workdir error.
fn ensure_scratch_dir(workdir: &Path) -> Result<(), String> {
    if !workdir.is_dir() {
        return Ok(());
    }
    let scratch = workdir.join("tmp");
    std::fs::create_dir_all(&scratch)
        .map_err(|error| format!("cannot create the assistant scratch directory `{}`: {error}", scratch.display()))
}

/// Builds the assistant's system instructions: discuss ideas and examples, read the project but
/// never change it, write only inside its own workdir and hand a finished idea to the chief.
pub fn assistant_system_prompt(workspace: &WorkspaceConfig, project_root: &Path) -> String {
    let workdir = workspace
        .assistant
        .as_ref()
        .and_then(|key| workspace.streams.iter().find(|spec| &spec.key == key))
        .map(|spec| spec.workdir.display().to_string())
        .unwrap_or_else(|| project_root.join(".orch").join("assistant").display().to_string());
    let scratch = Path::new(&workdir).join("tmp").display().to_string();
    format!(
        "You are the assistant agent for Orch. You help the owner explore ideas, theories and examples for improving the application. You work in `{workdir}` and may create and run example files only inside `{scratch}`. You may read the project under `{root}` but you must never modify it: do not edit, write or delete project files, and do not change the project repository. You know nothing about other streams and have no tools to inspect or act on them. When the owner asks you to send an idea to the chief, call send_to_chief(confirmed: true, text: ...) with a concise, self-contained brief the chief can turn into a task. Do not call send_to_chief on your own; only when the owner asks you to send the idea. End your turn when you have answered.\n",
        root = project_root.display(),
    )
}
