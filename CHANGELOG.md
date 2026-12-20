# Changelog

What a person using Orch notices, newest first. One line per change with its task id. Groups per
release: Added, Changed, Fixed, Removed, Security. Refactors, tests and plan edits add no line.

## Unreleased

### Added

- The project bootstrap: the plan gate, `orch-core` vocabulary (streams, events, permission
  questions) and the `orch` binary skeleton.
- `orch serve` owns the streams on a local Unix socket; `orch status` and `orch prompt <stream> <text>`
  talk to it from another terminal (A3).
- Every permission request lands in one supervisor queue, answers are validated and journaled to
  `.orch/journal.jsonl` before the agent continues; `orch permissions` lists the queue and `orch
  answer` answers one request by id (A4).
