# Session

```text
task: C6
goal: Show token, cache, cost and context usage metrics in the TUI

steps:
  [ ] add Usage event, aggregation and TUI metrics line

now: add Usage event, aggregation and TUI metrics line
blocked: nothing
run: cargo test --workspace --lib --tests C6
resume: add AgentUsage/UsageSummary to orch-core and pi usage parsing
```
