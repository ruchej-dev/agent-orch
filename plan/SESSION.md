# Session

```text
task: X1
goal: install script builds as the user and elevates only installation

steps:
  [ ] fix scripts/install.sh and README

now: fix scripts/install.sh and README
blocked: nothing
run: cargo test --workspace --lib --tests X1
resume: edit scripts/install.sh install helpers
```
