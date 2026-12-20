# 0002. An agent program is a backend behind one trait, and pi is the first backend

- Status: Accepted; governs the backend boundary
- Date: 2026-12-20

## Context

Today the agent is `pi --mode rpc`. Tomorrow it may be another existing program or our own agent,
and a stream may use any model or provider. If the supervisor, the console or the protocol know
pi's records, replacing it means touching everything.

## Decision

**Every agent program is reached through one trait, and its wire stops there.**

- `AgentBackend` launches an `AgentSession` for a stream (`workdir`, model choice); `AgentSession`
  sends prompts, steering and aborts, switches the model, answers a permission request, reports
  events and shuts down.
- Events are `orch-core` types (`Started`, `Message`, `ToolCall`, `ToolResult`, `Permission`,
  `TurnEnded`, `Failed`, `Exited`). `PermissionRequest` and `PermissionAnswer` are generic: an id,
  a title, a detail and offered options.
- `PiRpc` — child `pi --mode rpc` in the stream's worktree, JSONL in and out — is the first
  implementation. Provider and model are fields of the stream's model profile, carried to the
  backend; nothing above the trait names either.

## Consequences

- A second agent program or a second provider is a new backend or a config row, not a change in
  the supervisor, the UI or the chief agent's tools.
- The trait is the narrowest surface we can test: the state machine runs against a fake backend,
  the pi adapter against recorded JSONL fixtures.
- Whatever pi can do that the trait does not express yet (session fork, skills, MCP servers) waits
  for a trait decision rather than leaking a pi record upward.

## Alternatives

- **Run pi's SDK in-process** — the orchestrator is Rust and pi is not; a subprocess over its JSONL
  RPC is the documented integration path and isolates crashes.
