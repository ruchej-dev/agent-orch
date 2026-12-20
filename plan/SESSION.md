# Session

```text
task: D1
goal: The chief agent watches all streams through MCP tools and acts only after confirmation

steps:
  [ ] design MCP surface and socket aliases

now: design MCP surface and socket aliases
blocked: nothing
run: cargo test --workspace --lib --tests D1
resume: edit crates/orch-supervisor/src/server.rs
```
