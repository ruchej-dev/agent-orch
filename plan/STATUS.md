# Status

STATE: milestone=M1 phase=A task=B25 state=doing base=c3a5c59 updated=2026-12-21

Read this file first; the two commands print the state and one task, `AGENTS.md` §1 orders a broken plan.

## Where we are

Orch 0.5.0: the supervisor owns stream state and agents over a Unix socket, reloads orch.json
live without interrupting unchanged streams, and restores streams, logs and journals after a
restart. The TUI shows the board with a pinned chief row and robot icon, an animated working
spinner, transcript with person prompts, green-framed ANSI terminal-command blocks, a split
permission popup, searchable model and thinking-level pickers, and Space toggling to the chief.
pi is the first backend and streams carry model, thinking level, usage and CPU/RAM figures; the
chief coordinates through MCP with broad built-in permissions and configurable path/command
overrides.

## Next

B25 is next: Keep the transcript reading position and collapse long tool output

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
