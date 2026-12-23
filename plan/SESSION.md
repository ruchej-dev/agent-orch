# Session

```text
task: B32
goal: Make the person's own messages clearly visible in the transcript

steps:
  [ ] Style person prompts in app/src/tui.rs with rules and a background highlight

now: Style person prompts in app/src/tui.rs with rules and a background highlight
blocked: nothing
run: cargo test -p orch --bin orch tui B32
resume: Read Palette::event_lines and transcript_entries in app/src/tui.rs
```
