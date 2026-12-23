# Session

```text
task: B35
goal: Render Markdown formatting in agent transcript messages

steps:
  [ ] Add a Markdown renderer and use it for agent Message events in app/src/tui.rs

now: Add a Markdown renderer and use it for agent Message events in app/src/tui.rs
blocked: nothing
run: cargo test -p orch --bin orch markdown B35
resume: Read Palette::event_lines and transcript_entries in app/src/tui.rs
```
