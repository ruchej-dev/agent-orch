# Session

```text
task: C5
goal: Orch creates the chief stream and wires its MCP tools automatically

steps:
  [ ] implement chief config, tool server and pi mcp wiring

now: implement chief config, tool server and pi mcp wiring
blocked: nothing
run: cargo test --workspace --lib --tests C5
resume: add ToolServer to backend trait and pi mcp.json update
```
