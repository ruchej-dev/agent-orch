# 0001. A supervisor daemon behind a local JSONL socket, and a terminal client that reconnects

- Status: Accepted; governs `orch serve`, `orch tui` and the supervisor API
- Date: 2026-12-20

## Context

Several coding agents work in parallel, one per stream. The person needs one window that shows all
of them, talks to each and receives every permission request. Closing that window or restarting it
must not kill the agents or lose what they were doing; and the chief agent has to see the same
state as the person without a second path into the streams.

## Decision

**One long-lived supervisor process owns the agents and the state; the console is a client of a
local JSONL socket.**

- `orch serve` runs the supervisor: it spawns and restarts the agent processes, normalises their
  events, holds each stream's status, the permission queue and the journal, and serves a Unix
  socket speaking JSONL — one record per line, commands with an `id` answered by `response` records,
  events pushed to subscribers.
- `orch tui` connects to that socket, renders, sends commands, and reconnects when the supervisor
  restarts. Closing it leaves the agents running.
- The API is the one door: the console, a CLI and the chief agent all use it. It is shaped like a
  network protocol (`id` correlation, event sequence numbers) so a later client on another
  transport is the same protocol, not a rewrite.

## Consequences

- The supervisor is the single writer of stream state and decisions; no client can race another.
- There are two processes to start (`serve` and `tui`) and one socket path to agree on; the console
  says in a sentence when no supervisor is running.
- A restart of the supervisor reattaches to sessions the backends can resume; the on-disk journal
  keeps the record of decisions.

## Alternatives

- **Everything in one TUI process** — simpler to start, but closing the terminal kills the agents,
  and the chief agent would need to embed the console's state.
- **A web page as the console** — needs a server and a JS frontend, forbidden by the project's
  Rust-only rule and more work than the terminal needs.
