# Status

STATE: milestone=M1 phase=A task=X15 state=doing base=f2d211e2dd56f50c4f54c0c47e92d0d25eedd96d updated=2026-12-20

Read this file first; the two commands print the state and one task, `AGENTS.md` §1 orders a broken plan.

## Where we are

Orch 0.2.0: the supervisor owns stream state and agents over a Unix socket, the TUI shows the board,
transcript, permissions and models, pi runs as the first backend, the chief watches through MCP, and
streams survive a supervisor restart.

## Next

X15 is next: Show person and chief prompts in the stream log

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
