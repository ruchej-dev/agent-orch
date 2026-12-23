//! Ensures the workspace has a chief stream and knows which stream is the chief.
//!
//! The implementation lives in `orch-supervisor` so a live config reload builds the same chief
//! prompt and default chief stream as `orch serve` does at start-up.

pub use orch_supervisor::{chief_system_prompt as system_prompt, ensure_chief as ensure};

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
        assert_eq!(workspace.chief.as_ref().map(orch_core::StreamKey::as_str), Some("chief"));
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
        assert_eq!(workspace.chief.as_ref().map(orch_core::StreamKey::as_str), Some("chief"));
        let chief = workspace.streams.iter().find(|spec| spec.key.as_str() == "chief").ok_or("missing chief")?;
        assert_eq!(chief.label, None, "the chief row has no default label");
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
