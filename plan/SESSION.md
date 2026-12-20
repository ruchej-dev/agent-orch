# Session

```text
task: C2
goal: orch init writes orch.json from git worktrees or explicit workdirs

steps:
  [ ] implement init command and tests

now: implement init command and tests
blocked: nothing
run: cargo test --workspace --lib --tests C2
resume: create app/src/init.rs and wire it in main.rs
```
