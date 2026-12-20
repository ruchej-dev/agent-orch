# Session

```text
task: C4
goal: A script builds the release binary and installs orch and its man page

steps:
  [ ] write scripts/install.sh and docs

now: write scripts/install.sh and docs
blocked: nothing
run: cargo test --workspace --lib --tests C4
resume: create scripts/install.sh
```
