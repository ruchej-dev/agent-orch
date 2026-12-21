# Status

STATE: milestone=M1 phase=A task=- state=idle base=e415bc9 updated=2026-12-21

Read this file first; the two commands print the state and one task, `AGENTS.md` §1 orders a broken plan.

## Where we are

Orch 0.4.0: the supervisor owns stream state and agents over a Unix socket, the TUI shows the board,
scrolling stream list with a pinned chief row, transcript with person prompts, a separate
green-framed ANSI-colored block for local terminal commands, split permission popup, searchable
model and thinking-level pickers, and Space toggling between the chief and the last stream, pi
runs as the first backend, the chief watches through MCP, and streams survive a supervisor restart.

## Next

Nothing is scheduled: 1 open task waits in `## Next`.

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
