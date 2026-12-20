# Session

```text
task: B3
goal: Show a permission request popup with the full question and options

steps:
  [ ] render permission popup and test snapshot

now: render permission popup and test snapshot
blocked: nothing
run: cargo test --workspace --lib --tests B3
resume: edit app/src/tui.rs render and tests
```
