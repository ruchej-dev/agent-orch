# 0007. Busy-time chief wakes are merged into one prompt

- Status: Accepted; refines ADR 0006 for the chief stream
- Date: 2026-12-20

## Context

After ADR 0006 the supervisor sent one `[supervisor]` prompt per significant event through the
normal prompt queue. When the chief was in a long turn (for example waiting on two streams it had
prompted), each stream finishing queued its own wake prompt, so ending the turn started one extra
turn per event re-reading the same results. The live chief log showed this twice in one morning.

## Decision

**Wake events that arrive while the chief is not idle are held and delivered as one prompt when
the chief settles `idle`.**

- The supervisor keeps a bounded list of wake descriptions while the chief is `working`,
  `waiting` or `resuming`; a settle, permission or crash event adds one line to that list.
- When the chief's event loop returns it to `idle` (after any queued owner prompts are handled),
  the list is sent as one `[supervisor]` prompt and journaled as one action.
- The chief system prompt states that after `send_prompt` to streams it should end its turn and
  let the supervisor wake it, rather than polling status or logs.

## Consequences

- A burst of events during a chief turn costs one wake turn, not one per event; the merged prompt
  names each stream and event so the chief can inspect the board with list tools.
- A wake is delayed until the chief finishes its current turn; nothing is lost.
- The pending list is capped (16 entries plus a "more events arrived" note): a flood collapses to
  one prompt and the board remains the source of truth.
