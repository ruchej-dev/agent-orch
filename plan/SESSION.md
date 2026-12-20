# Session

```text
task: B2
goal: Color-code the TUI and guide permission answers

steps:
  [ ] style TUI panes and permission banner

now: style TUI panes and permission banner
blocked: nothing
run: cargo test --workspace --lib --tests B2
resume: edit app/src/tui.rs render helpers
```
