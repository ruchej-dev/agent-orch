# 0003. One permission queue owned by the supervisor

- Status: Accepted; governs permission requests and answers
- Date: 2026-12-20

## Context

Agents ask the person for permission: run a command, open a file outside the worktree, confirm an
option. Today each terminal shows its own dialog and the person switches windows to answer them.
With the console in one window, all requests must arrive there — and the chief agent may later
help answer them.

## Decision

**Every backend's question becomes one supervisor record; an answer is validated by the supervisor
and recorded before the agent is unblocked.**

- A backend translates its program's dialog into a `PermissionRequest` (id, title, detail, options)
  and emits it as an `AgentEvent::Permission`. The stream's status becomes `waiting`.
- The supervisor keeps the open requests in one queue across all streams, shows stream, request id
  and options, and accepts an answer only when it names that stream, that request id and one of the
  offered options.
- The decision is appended to the journal (who answered — person or chief agent — what, when) and
  only then sent to the backend and sent back as an `extension_ui_response`-shaped reply.
- The per-stream allow rules of a backend's own permission system stay config of that backend; the
  queue does not replace them, it receives what they escalate to the person.

## Consequences

- One inbox in the console and one command for the chief agent; no second approval path.
- An answer cannot land on a request that was cancelled or already answered; a stale request is a
  named refusal, not a silent no-op.
- A request that blocks the agent's run blocks only that stream: other streams keep working.

## Alternatives

- **Leave approvals in each agent's terminal** — the problem this project exists to remove.
- **An allow-all switch** — loses the boundary the owner controls today; the queue with
  per-stream rules is the useful shape.
