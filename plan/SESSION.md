# Session

```text
task: A4
goal: Every permission request lands in one supervisor queue, answers are validated and journaled before the backend unblocks, and cancellations are named stale

steps:
  [x] add the open permission queue, journal and stale reasons to the supervisor

now: run the final gate and commit A4
blocked: nothing
run: cargo test --workspace --lib --tests
resume: review the diff and close A4
```
