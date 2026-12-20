# Session

```text
task: B1
goal: orch tui is the terminal console over the supervisor socket

steps:
  [ ] add ratatui/crossterm deps and TUI state/render modules

now: add ratatui/crossterm deps and TUI state/render modules
blocked: nothing
run: cargo test --workspace --lib --tests B1
resume: edit app/Cargo.toml and create app/src/tui.rs
```
