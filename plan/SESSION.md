# Session

```text
task: B14
goal: Space toggles between the chief stream and the last stream viewed before it

steps:
  [ ] starting the task
  [ ] toggled chief/return stream in TUI, tests and docs, gate green

now: commit the feature and close B14
blocked: nothing
run: cargo test --workspace --lib --tests
resume: review the diff and commit
```
