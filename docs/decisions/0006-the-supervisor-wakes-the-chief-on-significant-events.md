# 0006. The supervisor wakes the chief on significant events instead of polling

- Status: Accepted; governs the chief stream and its MCP surface
- Date: 2026-12-20

## Context

The chief first watched streams through an MCP `wait_for_change` tool that long-polled the board
and returned fresh streams, permissions and the last sequence number of every stream. Every tool
return is a full LLM turn, so the chief paid a turn for each wake. Because the watch state changed
on every agent event (`usage`, `tool_call`, `tool_result`), a working stream woke the chief every
few seconds: measured on a live run, 20 of 23 waits returned `changed: true` immediately, each turn
cost ~350 micros and added ~1.3k tokens to the chief's session context, which grew without bound.
Even a timeout returned the tool result to the model, so the chief kept paying turns while idle.

## Decision

**The supervisor pushes a prompt to the chief stream when something needs a look; the chief does
not poll.**

- The supervisor sends the chief a short prompt when another stream settles `idle` after a turn,
  asks for a permission, or crashes. The prompt names the stream (key and label) and the event,
  and tells the chief to inspect it with its read tools, act or call `notify_owner`, and end its
  turn.
- The chief's own events never wake it. A turn that immediately starts a queued prompt is not a
  settle point and does not wake it either.
- The wake prompt goes through the ordinary send path as actor `supervisor`: it is journaled, and
  is queued behind the chief's running turn like any other prompt.
- `wait_for_change` and its polling state are removed from `orch mcp` and from the chief system
  prompt.

## Consequences

- The chief costs nothing while no stream needs attention: its session sits idle between prompts
  and its context no longer grows with every agent event.
- A new kind of actionable event has to be added to the supervisor's trigger list; the chief
  cannot discover it by watching raw event sequences.
- Wake prompts share the transcript with the owner's prompts, distinguished by the `[supervisor]`
  prefix; a redundant wake costs one turn, so the triggers stay limited to settle, permission and
  crash.

## Alternatives

- **Keep `wait_for_change` with a filter and compact delta** — cheaper than today but every tool
  return is still an LLM turn, so idle costs at least one turn per timeout and the chief still
  accumulates a result per wake.
- **Remove watching from the chief altogether** — zero background cost, but the chief only reacts
  when the owner talks to it and cannot follow finished work or delegated permissions on its own.
