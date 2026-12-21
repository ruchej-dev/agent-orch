# Session

```text
task: B16
goal: Move the chief robot icon left of its caption and animate working streams like pi's working spinner.

steps:
  [ ] edit app/src/tui.rs and tests
  [ ] fmt, clippy, tests, plan and docs gates passed

now: commit B16 and close it
blocked: nothing
run: cargo test --workspace --lib --tests && cargo xtask plan
resume: git add app/src/tui.rs README.md man/man1/orch.1 CHANGELOG.md plan/SESSION.md then commit B16
```
