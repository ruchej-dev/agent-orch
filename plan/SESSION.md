# Session

```text
task: C3
goal: orch ships a man page and orch man displays it

steps:
  [ ] write man page and man subcommand

now: write man page and man subcommand
blocked: nothing
run: cargo test --workspace --lib --tests C3
resume: create man/man1/orch.1 and app/src/man.rs
```
