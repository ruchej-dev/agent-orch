# Session

```text
task: B7
goal: Add a --system-colors flag for the TUI palette

steps:
  [ ] refactor palette and wire the flag

now: refactor palette and wire the flag
blocked: nothing
run: cargo test --workspace --lib --tests B7
resume: refactor app/src/tui.rs Palette and main run_tui flag
```
