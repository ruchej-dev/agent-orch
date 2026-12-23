# Session

```text
task: B37
goal: Render Markdown in the person's own transcript messages

steps:
  [ ] Use render_markdown for person prompts in app/src/tui.rs with highlight preservation

now: Use render_markdown for person prompts in app/src/tui.rs with highlight preservation
blocked: nothing
run: cargo test -p orch --bin orch person_markdown B37
resume: Read the person Prompt branch in Palette::event_lines_with_width in app/src/tui.rs
```
