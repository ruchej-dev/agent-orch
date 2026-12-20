# Session

```text
task: B5
goal: Move stream model to the info line and brighten stream status colors

steps:
  [ ] update stream cards, info line and status colors

now: update stream cards, info line and status colors
blocked: nothing
run: cargo test --workspace --lib --tests B5
resume: edit app/src/tui.rs render_streams render_input status_color
```
