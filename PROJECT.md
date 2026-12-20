# Project

## Vision

One terminal window from which a person runs several coding agents in parallel, each in its own
checkout with its own queue of tasks, sees what each one is doing, talks to any of them, answers
every permission request in one place, and lets a chief agent watch the whole board and help.

The tool is not a model, not a provider SDK and not a task tracker. It is the **supervisor and the
console** over agent programs that already exist: `pi` first, another program (or one of ours)
later. The project that the agents work on (today Z3L) keeps its own plan and worktrees; the
orchestrator reads that state and never rewrites it behind the project's tool.

## Domain vocabulary

| Word | Meaning |
|---|---|
| **stream** | One line of work with a key (`dev`, `agent`, …), a git worktree, a task order and one agent process. |
| **backend** | The adapter to one agent program (today `pi --mode rpc`); it turns that program's wire into normalised events and commands. |
| **session** | One run of one agent process for a stream, from launch to exit; it can be resumed after a crash or a reboot of the supervisor. |
| **turn** | One prompt and everything the agent does until it is ready for the next prompt. |
| **permission request** | A question from an agent that blocks its run until a person answers: allow a command, choose an option, confirm a dialog. One record type for every backend. |
| **supervisor** | The single process that owns the agent processes, their state, the permission queue and the log; every client talks to it and to nothing else. |
| **client** | Anything that reads state or sends commands over the supervisor's API: the terminal console, a CLI, the chief agent. |
| **chief agent** | An agent that watches all streams through the same API and helps the owner; it has no private path to another stream. |

## Architecture

Three parts, one boundary each:

1. **Supervisor (`orch serve`)** — owns one agent process per stream, discovered from a small
   configuration (`orch.json` in the workspace: stream key, worktree path, branch, backend, model
   profile). It speaks the backends, holds every stream's state (`idle` / `working` / `waiting` /
   `crashed`), routes events, keeps one permission queue and one append-only journal of decisions,
   and serves a local JSONL API on a Unix socket (one JSON record per line, commands with an `id`,
   responses matched by it, events pushed to subscribers).
2. **Backends** — a trait (`AgentBackend` / `AgentSession` in `orch-core` or its own crate) with
   `launch`, `prompt`, `steer`, `abort`, `set_model`, `answer_permission`, `events`, `shutdown`.
   `PiRpc` is the first implementation: child process `pi --mode rpc` in the stream's worktree,
   JSONL records in and out, provider/model from the stream's profile. Nothing above the trait
   names pi, a provider or a wire record. A new agent program is a new backend crate.
3. **Clients** — `orch tui` (ratatui/crossterm) draws streams, the selected stream's transcript and
   its task from the project plan, the permission inbox and the model picker, and sends commands
   back. The chief agent is another client: an agent whose tools are supervisor commands
   (`list_streams`, `get_stream_status`, `send_prompt`, `answer_permission`) and which starts
   read-only.

Rules the architecture keeps:

- The supervisor is the only owner of agent processes and stream state; a client never spawns an
  agent and never writes another stream's session.
- Closing the console leaves the agents running; reopening it reattaches to the state on disk and
  in the supervisor.
- A permission answer names the stream and the request id; the supervisor checks them against the
  open request, records the answer, and only then unblocks the backend.
- The worktree, branch and task list are the project's; the orchestrator reads them (a project
  adapter, today `cargo xtask status` in the worktree) and shows them, it does not become a second
  source of truth for the plan.
- No web server, no webview, no JS runtime. Everything local; the socket is a local Unix socket.

## Crate map

| Crate | Layer | Job |
|---|---|---|
| `crates/orch-core` | L0 | data and rules: stream keys, status, agent events, permission records; no process, socket or terminal |
| `crates/orch-backend-pi` (planned, task C1) | L1 | `pi --mode rpc` behind the backend trait |
| `crates/orch-supervisor` (planned, task A1) | L2 | agent processes, event bus, permission queue, journal, socket API |
| `app` (`orch`) | L3 | binary: `orch serve`, `orch tui`, CLI |
| `xtask` | tool | the project's checks; every plan command comes from `state-contract` |
| `state-contract` | tool | the plan gate and plan verbs, copied from Z3L at bootstrap |

Layering is checked by hand now and will gain `cargo xtask layers` with the first crate that makes
it matter; a crate may depend only on lower layers, and `orch-core` depends on nothing.

## Milestones

- **M1 — one stream lives.** Backend trait, `PiRpc`, supervisor with one stream, JSONL socket API,
  a CLI (`orch status`, `orch prompt <stream> <text>`) proving the loop: spawn, prompt, events,
  permission request answered by id.
- **M2 — the console.** `orch tui`: stream list with status/task/model, transcript and log of the
  selected stream, chat input, permission inbox, model switch. Several streams at once.
- **M3 — the chief agent.** Supervisor commands exposed as MCP tools to a chief agent: status of
  all streams, permission inbox, confirmed actions; model/provider profiles per stream.
- **M4 — integration.** Read Z3L plan state per worktree (`cargo xtask status --json`), show each
  stream's task and progress, add a merge action for a finished stream.

## Open questions

- The long-term home of `state-contract`: it now lives in two checkouts (Z3L and here).
- Whether the supervisor is a separate binary from the CLI/TUI or one binary with subcommands
  (today: one binary, `serve` and `tui`).
- Where the supervisor socket and journal live: workspace-local `.orch/` or the user's runtime dir.
