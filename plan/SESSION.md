# Session

```text
task: A1
goal: A supervisor owns each stream: config, status, model and a bounded event ring over a fake backend, with two streams moving independently

steps:
  [x] add crates/orch-supervisor with config parsing, backend trait and fake double
  [x] update plan map, app usage and run fmt/clippy/tests/plan/docs

now: committing the verified supervisor crate
blocked: nothing
run: git diff --cached
resume: review the staged diff and close A1
```
