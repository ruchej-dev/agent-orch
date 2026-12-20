# Status

STATE: milestone=M1 phase=A task=A3 state=doing base=9e35cc4 updated=2026-12-20

Read this file first; the two commands print the state and one task, `AGENTS.md` §1 orders a broken plan.

## Where we are

The bootstrap: the plan gate and its verbs, the `orch-core` vocabulary (stream keys, status, agent
events, permission requests and answers), the `orch` binary skeleton and the design in `PROJECT.md`.
No agent is launched yet; the work order starts with the supervisor.

## Next

A3 is next: The supervisor serves its state and commands on a local Unix socket, and a CLI client
proves the loop from another process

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
