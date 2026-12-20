# Session

```text
task: C1
goal: A stream's model and provider are its config profile, switchable at run time

steps:
  [ ] extend config and backend model catalog

now: extend config and backend model catalog
blocked: nothing
run: cargo test --workspace --lib --tests C1
resume: edit crates/orch-supervisor/src/config.rs
```
