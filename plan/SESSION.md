# Session

```text
task: B36
goal: Remove the redundant you: prefix from highlighted person messages

steps:
  [ ] Update the person Prompt branch in app/src/tui.rs and its tests/docs

now: Update the person Prompt branch in app/src/tui.rs and its tests/docs
blocked: nothing
run: cargo test -p orch --bin orch person_prompt B36
resume: Read the Prompt branch of Palette::event_lines in app/src/tui.rs
```
