# Project

## Vision

One terminal window from which a person runs several coding agents in parallel, each in its own
checkout with its own queue of tasks, sees what each one is doing, talks to any of them, answers
every permission request in one place, and lets a chief agent watch the whole board and help.

The tool is not a model, not a provider SDK and not a task tracker. It is the **supervisor and the
console** over agent programs that already exist: `pi` first, another program (or one of ours)
later.

**Orch knows no project.** It works with any repository or directory and embeds none: no plan
format, no task list, no project-specific command, path or convention, and it reads no project
files. A stream is a config entry — a key, a working directory, a backend, a model and an optional
free-text label — and everything else the console shows comes from the agent's own events. Whatever
an agent works on, and whatever tooling its directory has, is that project's business.

## Domain vocabulary

| Word | Meaning |
|---|---|
| **stream** | One line of work with a key (`dev`, `agent`, …), a working directory (a git worktree in the common case), an optional free-text label and one agent process. |
| **backend** | The adapter to one agent program (today `pi --mode rpc`); it turns that program's wire into normalised events and commands. |
| **session** | One run of one agent process for a stream, from launch to exit; it can be resumed after a crash or a reboot of the supervisor. |
| **turn** | One prompt and everything the agent does until it is ready for the next prompt. |
| **permission request** | A question from an agent that blocks its run until a person answers: allow a command, choose an option, confirm a dialog. One record type for every backend. |
| **supervisor** | The single process that owns the agent processes, their state, the permission queue and the log; every client talks to it and to nothing else. |
| **client** | Anything that reads state or sends commands over the supervisor's API: the terminal console, a CLI, the chief agent. |
| **chief agent** | An agent that watches all streams through the same API and helps the owner; it has no private path to another stream. |

## Architecture

Three parts, one boundary each:

1. **Supervisor (`orch serve`)** — owns one agent process per stream, discovered from a
   configuration (`orch.json`: stream key, working directory, optional label, backend, model
   profile). It speaks the backends, holds every stream's state (`idle` / `working` / `waiting` /
   `crashed` / `resuming`), routes events, keeps one permission queue and one append-only journal
   of decisions, and serves a local JSONL API on a Unix socket (one JSON record per line, commands
   with an `id`, responses matched by it, events pushed to subscribers). Each stream's config
   snapshot, last status, session reference and append-only event log are written under `.orch/`;
   on start it rebuilds the board, shows restored streams as `resuming` until their first event,
   resumes the agent when its backend supports the saved session and relaunches it otherwise, and
   reports a stream whose workdir is gone as a named error while the others keep working.
2. **Backends** — a trait (`AgentBackend` / `AgentSession` in `orch-core` or its own crate) with
   `launch`, `prompt`, `steer`, `abort`, `set_model`, `answer_permission`, `events`, `shutdown`.
   `PiRpc` is the first implementation: child process `pi --mode rpc` in the stream's worktree,
   JSONL records in and out, provider/model from the stream's profile. The backend also reports
   its available models and providers, so a stream profile is validated and a model switch is
   refused with the backend's reason instead of silently keeping the old one. Nothing above the
   trait names pi, a provider or a wire record. A new agent program is a new backend crate.
3. **Clients** — `orch tui` (ratatui/crossterm) draws streams, the selected stream's transcript,
   the permission inbox and the model picker, and sends commands back. The chief agent is another
   client: an ordinary stream launched from config whose tools are `orch mcp`, an MCP stdio server
   over the socket client (`list_streams`, `list_permissions`, `get_stream_status`,
   `get_stream_log`, `send_prompt`, `answer_permission`). The read-only tools run freely; prompt
   and permission actions require an explicit confirmation and are journaled under the chief's actor.
   The supervisor wakes the chief with a concise prompt when another stream finishes its turn,
   asks for a permission or crashes (ADR 0006); the chief never polls, so it costs nothing while
   no stream needs attention. All console state comes from the socket: reopening reloads the
   board and logs, and a missing supervisor shows a reconnect banner with automatic resubscribe.

Rules the architecture keeps:

- `orch init` is a setup-only helper that may call `git worktree list --porcelain` to propose stream
  rows and prompts for provider/model; the supervisor, console, backends and socket never read
  project files or call project tools.
- The supervisor is the only owner of agent processes and stream state; a client never spawns an
  agent and never writes another stream's session.
- Closing the console leaves the agents running; reopening it reattaches to the state on disk and
  in the supervisor. Restarting the supervisor rebuilds every stream from `.orch/`, reattaches the
  decision journal and resumes or relaunches each agent with its stored model profile.
- A permission answer names the stream and the request id; the supervisor checks them against the
  open request, records the answer, and only then unblocks the backend.
- **No project coupling, in code or in data.** Nothing in `orch-core`, the supervisor, the console
  or a backend names a repository, reads a project file or calls a project's tool: the only input
  is the config and the agents. A test pins the config schema and the stream record to that shape,
  so a project-specific field cannot slip in unnoticed.
- No web server, no webview, no JS runtime. Everything local; the socket is a local Unix socket.

## Crate map

| Crate | Layer | Job |
|---|---|---|
| `crates/orch-core` | L0 | data and rules: stream keys, status, agent events, permission records; no process, socket or terminal |
| `crates/orch-backend-pi` | L1 | `pi --mode rpc` behind the backend trait |
| `crates/orch-supervisor` | L2 | agent processes, event bus, permission queue, journal, socket API |
| `crates/orch-mcp` | L2 | MCP stdio surface over the socket client for the chief agent |
| `app` (`orch`) | L3 | binary: `orch serve`, `orch tui`, CLI |
| `xtask` | tool | the project's checks; every plan command comes from `state-contract` |
| `state-contract` | tool | the repository's own plan gate and plan verbs for developing Orch (ADR 0004); not a dependency of `orch` |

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
- **M4 — resilience.** A stream survives a supervisor restart: its record and log are on disk and
  the stream reattaches or relaunches its agent; labels and free-text stream notes are owned by the
  orchestrator and never read from a project's files.

## Open questions

- The long-term home of `state-contract`: the development plan gate now lives as a copy in this
  repository and in the owner's other project.
- Whether the supervisor is a separate binary from the CLI/TUI or one binary with subcommands
  (today: one binary, `serve` and `tui`).
- Where the supervisor socket and journal live: workspace-local `.orch/` or the user's runtime dir.
