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
    if let Some(chief) = &workspace.chief {
        if workspace.streams.iter().any(|spec| &spec.key == chief) {
            return Ok(chief.clone());
        }
        return Err(format!("config `chief` names stream `{chief}`, which is not in `streams`"));
    }
    if let Some(existing) = workspace.streams.iter().find(|spec| spec.key.as_str() == "chief") {
        let key = existing.key.clone();
        workspace.chief = Some(key.clone());
        return Ok(key);
    }
    let template = workspace
        .streams
        .first()
        .ok_or_else(|| "the config has no streams to take the chief's backend and model from".to_owned())?;
    let workdir = root.join(".orch").join("chief");
    std::fs::create_dir_all(&workdir)
        .map_err(|error| format!("cannot create the chief workdir `{}`: {error}", workdir.display()))?;
    let workdir = std::fs::canonicalize(&workdir).unwrap_or(workdir);
    let key = StreamKey::new("chief").map_err(|error| error.0)?;
    workspace.streams.push(
        StreamSpec::new(key.clone(), workdir, template.backend.clone(), template.model.clone())
            .with_label("chief agent"),
    );
    workspace.chief = Some(key.clone());
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use orch_supervisor::WorkspaceConfig;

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
