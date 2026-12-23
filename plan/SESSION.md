# Session

```text
task: B33
goal: Create and assign stream groups from the console

steps:
  [ ] Implement supervisor set_group and the TUI /group slash command

now: Implement supervisor set_group and the TUI /group slash command
blocked: nothing
run: cargo test --workspace --lib --tests B33
resume: Read Supervisor::set_stream_model and update_chief_access in crates/orch-supervisor/src/supervisor.rs
```
