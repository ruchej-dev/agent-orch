# Map

One row per feature: where it lives and the anchor to grep for. Before reading a large file, find
the feature here and read the range around its anchor. The plan gate does not check this file; a
stale row is a defect the reader fixes.

| Feature | Where | Notes |
|---|---|---|
| Stream key, status and model choice | `crates/orch-core/src/lib.rs` (`StreamKey`, `Status`, `ModelChoice`) | validated once at the edge; no I/O |
| Agent events and permission records | `crates/orch-core/src/lib.rs` (`AgentEvent`, `PermissionRequest`, `PermissionAnswer`, `PermissionRequest::accepts`) | the one vocabulary every backend normalises into; an answer names its request and an offered option |
| Stream config and workspace config parsing | `crates/orch-supervisor/src/config.rs` (`StreamSpec`, `WorkspaceConfig`, `Parser`) | stream row is key, workdir, optional label, backend and model profile; unknown fields refused (ADR 0005) |
| Backend boundary and fake double | `crates/orch-supervisor/src/backend.rs` (`AgentBackend`, `AgentSession`, `EventSink`, `LaunchSpec`), `fake.rs` (`FakeBackend`, `FakeControl`, `FakeCall`) | agent program wire stays below the trait (ADR 0002); the fake advances only on test-emitted events |
| Stream runtime and event ring | `crates/orch-supervisor/src/runtime.rs` (`StreamRuntime`, `EventRing`, `StreamView`, `LoggedEvent`) | status, session handle, pending prompts and bounded recent events of one stream |
| Supervisor commands and state machine | `crates/orch-supervisor/src/supervisor.rs` (`Supervisor`, `SendCommand`, `SendOutcome`, `SupervisorEvent`) | one loop thread owns every stream; `add_stream`, `send`, `set_model`, `answer`, `restart`, `subscribe`; no socket yet (A3) |
| Binary usage and subcommands | `app/src/main.rs` (`USAGE`, `main`) | `serve` is a placeholder until A3 (socket), `tui` until B1 |
| Plan host | `xtask/src/main.rs` (`workspace_root`, `root_of`) | resolves the checkout the command runs in; all plan verbs come from `state-contract` |
| Plan gate | `state-contract/src/lib.rs` (`check`, `check_text`, `analyze`) | this repository's development plan gate, a copy of the generic crate (ADR 0004, `plan/debt.md`); `orch` does not depend on it |
