# Session

```text
task: C9
goal: Add new_session resetting a stream context like pi /new

steps:
  [ ] implement new_session across backend, supervisor, socket, MCP, CLI and TUI

now: implement new_session across backend, supervisor, socket, MCP, CLI and TUI
blocked: nothing
run: cargo test --workspace --lib --tests C9
resume: add AgentSession::new_session and PiSession RPC new_session
```
