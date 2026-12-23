# Session

```text
task: D9
goal: The chief can mark active tasks and the TUI shows queued/active/done/cancelled with graded colors, titles in the owner's language, and Shift +/- resizes the streams pane.

steps:
  [x] adding the active TaskStatus and MCP/protocol parsing
  [ ] TUI Shift +/- streams pane width and active task color test

now: changes implemented and gates green; ready to commit
blocked: nothing
run: cargo test --workspace --lib --tests
resume: git add the changed files and commit, then close D9 with the hash
```
