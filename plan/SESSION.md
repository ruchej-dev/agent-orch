# Session

```text
task: B4
goal: Highlight the focused TUI pane on Tab

steps:
  [ ] add focused pane border and title marker

now: add focused pane border and title marker
blocked: nothing
run: cargo test --workspace --lib --tests B4
resume: edit app/src/tui.rs pane block helpers and tests
```
