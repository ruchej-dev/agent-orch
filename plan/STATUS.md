# Status

STATE: milestone=M1 phase=A task=D7 state=doing base=50996ac49d9928f21db1f2c51da299550df9b178 updated=2026-12-22

Read this file first; the two commands print the state and one task, `AGENTS.md` §1 orders a broken plan.

## Where we are

Orch 0.7.1: the supervisor owns stream state and agents over a Unix socket, reloads orch.json
live without interrupting unchanged streams, and restores streams, logs and journals after a
restart. The TUI shows the board with collapsible named stream groups, a pinned chief row and
robot icon, unread/attention badges and jumps, focus-aware key hints and a keyboard help overlay,
an always-visible permission popup with confirmed deny/session answers, narrow-terminal
single-pane layout and zoom, per-stream drafts, transcript search, yank, anchored scrolling and
collapsible outputs, a live reasoning overlay and thinking indicator, a chief access overlay that
edits policy and overrides, and an auto-started detached supervisor panel. pi is the first backend
and streams carry model, thinking level, usage and CPU/RAM figures; the chief coordinates through
MCP with broad built-in permissions, configurable path/command overrides and a confirmed
journaled shutdown_host tool for powering off the host when the work is done.

## Next

D7 is next: Assistant stream with read-only project access, temp scratch and send_to_chief

## Index

| File | Holds | Read when |
|---|---|---|
| `plan/BACKLOG.md` | the work order and the phase legend | always |
| `plan/map.md` | feature → file and anchor | before reading a large file |
| `plan/debt.md` | accepted gaps | when a task touches their area |
| `plan/questions.md` | decisions waiting for the owner | when a task touches the question |
| `PROJECT.md` | vision, vocabulary, architecture, milestones | before a design decision |
| `BRIEF.md` | the owner's goals and constraints (Russian) | when a task seems to contradict the design |
| `docs/decisions/` | why a boundary is where it is | before changing one |
