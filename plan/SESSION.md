# Session

```text
task: C7
goal: Show image paths in the log and open them on click

steps:
  [ ] emit Image events and render clickable paths

now: emit Image events and render clickable paths
blocked: nothing
run: cargo test --workspace --lib --tests C7
resume: add AgentEvent::Image and pi tool path tracking
```
