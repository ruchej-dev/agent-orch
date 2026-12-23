# Session

```text
task: B31
goal: Pin the assistant above the chief with a brain icon and keep Space on the chief

steps:
  [x] assistant pinned above chief with brain icon and layout tests
  [x] Space navigation skips the assistant while normal navigation reaches it
  [x] README, man, CHANGELOG and map updated

now: ready to commit and close B31
blocked: nothing
run: cargo test --workspace --lib --tests
resume: review git diff and commit B31
```
