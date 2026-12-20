# Session

```text
task: B6
goal: Use truecolor RGB palette and color transcript prefixes

steps:
  [ ] replace palette colors and split transcript prefixes

now: replace palette colors and split transcript prefixes
blocked: nothing
run: cargo test --workspace --lib --tests B6
resume: edit app/src/tui.rs color constants and event_lines
```
