# Session

```text
task: B38
goal: Render markdown-labelled fenced blocks and respect fence length

steps:
  [ ] Update render_markdown fence parsing in app/src/tui.rs

now: Update render_markdown fence parsing in app/src/tui.rs
blocked: nothing
run: cargo test -p orch --bin orch markdown B38
resume: Read render_markdown in app/src/tui.rs
```
