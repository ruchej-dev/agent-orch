# Session

```text
task: D7
goal: Add the assistant stream role with read-only project access, temp scratch and send_to_chief

steps:
  [x] config assistant section, ensure_assistant and role prompt
  [x] PermissionProfile assistant defaults in pi backend
  [x] supervisor wiring, wake exclusion and restricted send_to_chief MCP
  [x] tests, README, man, CHANGELOG, map

now: ready to commit and close D7
blocked: nothing
run: cargo test --workspace --lib --tests
resume: review git diff and commit D7
```
