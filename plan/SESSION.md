# Session

```text
task: D2
goal: A stream survives a supervisor restart with its record, log and agent relaunched or resumed

steps:
  [ ] design on-disk stream snapshot and event log

now: design on-disk stream snapshot and event log
blocked: nothing
run: cargo test --workspace --lib --tests D2
resume: edit crates/orch-supervisor/src/runtime.rs and create state module
```
