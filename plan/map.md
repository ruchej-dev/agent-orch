# Map

One row per feature: where it lives and the anchor to grep for. Before reading a large file, find
the feature here and read the range around its anchor. The plan gate does not check this file; a
stale row is a defect the reader fixes.

| Feature | Where | Notes |
|---|---|---|
| Stream key, status and model choice | `crates/orch-core/src/lib.rs` (`StreamKey`, `Status`, `ModelChoice`) | validated once at the edge; no I/O |
| Agent events and permission records | `crates/orch-core/src/lib.rs` (`AgentEvent`, `PermissionRequest`, `PermissionAnswer`, `PermissionRequest::accepts`) | the one vocabulary every backend normalises into; an answer names its request and an offered option |
| Binary usage and subcommands | `app/src/main.rs` (`USAGE`, `main`) | `serve` and `tui` are placeholders until A1 and B1 |
| Plan host | `xtask/src/main.rs` (`workspace_root`, `root_of`) | resolves the checkout the command runs in; all plan verbs come from `state-contract` |
| Plan gate | `state-contract/src/lib.rs` (`check`, `check_text`, `analyze`) | this repository's development plan gate, a copy of the generic crate (ADR 0004, `plan/debt.md`); `orch` does not depend on it |
