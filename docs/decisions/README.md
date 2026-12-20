# Architecture decisions

One file per decision, short: the situation, the decision, and what it costs us. Decisions are
superseded, never rewritten — add a new record and mark the old one `Superseded by NNNN`.

| # | Title | Status |
|---|---|---|
| [0001](0001-a-supervisor-daemon-behind-a-local-jsonl-socket.md) | A supervisor daemon behind a local JSONL socket, and a terminal client that reconnects | Accepted |
| [0002](0002-an-agent-program-is-a-backend-behind-one-trait.md) | An agent program is a backend behind one trait, and pi is the first backend | Accepted |
| [0003](0003-one-permission-queue-owned-by-the-supervisor.md) | One permission queue owned by the supervisor | Accepted |
| [0004](0004-the-plan-gate-is-the-state-contract-crate.md) | The plan gate is the `state-contract` crate | Accepted |
| [0005](0005-the-orchestrator-knows-no-project.md) | The orchestrator knows no project: a stream is a config entry and no project file is read | Accepted |
| [0006](0006-the-supervisor-wakes-the-chief-on-significant-events.md) | The supervisor wakes the chief on significant events instead of polling | Accepted |
| [0007](0007-busy-time-chief-wakes-are-merged-into-one-prompt.md) | Busy-time chief wakes are merged into one prompt | Accepted |
