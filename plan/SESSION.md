# Session

```text
task: X13
goal: Sleep non-chief streams, wake on demand, manual start/stop and idle timeout

steps:
  [ ] adding Sleeping status and supervisor lifecycle

now: sleeping lifecycle, manual/MCP start-stop, idle timeout, tests and docs done; gates green
blocked: nothing
run: cargo test --workspace X13
resume: commit and close X13
```
