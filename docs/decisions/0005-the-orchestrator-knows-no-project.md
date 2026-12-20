# 0005. The orchestrator knows no project: a stream is a config entry and no project file is read

- Status: Accepted; governs every `orch` crate, the config and the console
- Date: 2026-12-20

## Context

The owner runs Orch over several projects, present and future. The first draft of the design had a
"project adapter" that would run a project's own command (`cargo xtask status`) in a stream's
worktree to show its task and progress. That ties the orchestrator to one project's plan format and
tooling, breaks the "just an orchestrator" promise, and turns a generic console into a second
front-end for one task tracker.

## Decision

**The application knows no project.** It works with any repository or directory and embeds no
conventions of one.

- A stream is exactly what its config entry says: a key, a working directory, an optional free-text
  label, a backend and a model profile. Configuration validation refuses unknown fields instead of
  inventing project-specific ones.
- The orchestrator reads no project file (no plan, no manifest, no branch convention) and calls no
  project's tool. Everything the console shows about a stream is its config, its state in the
  supervisor, its log and the events the agent itself reported.
- A stream's label and notes are free text owned by the orchestrator; they never come from a
  project's files.
- The development plan of this repository (`plan/`, `docs/decisions/`, `state-contract`) is tooling
  for building Orch and is not a dependency of the `orch` crates (ADR 0004).
- A test pins the config schema and the stream record to this shape, so a project-specific field
  cannot slip in unnoticed.

## Consequences

- Any new project can be orchestrated with a config entry and an agent process; nothing in the
  codebase is edited to support it.
- The console cannot show a project's own notion of "current task"; it shows the stream's label and
  the agent's report, which is the generic answer every project has.
- A future wish for a project-aware view belongs to that project's own tooling or an explicit
  external client of the socket API, never to the supervisor.

## Alternatives

- **A project adapter trait** — looks generic but ships the first adapter's format, paths and
  command into this repository and invites more; rejected because the owner asked for an
  orchestrator, not an integration.
- **A generic "command to run in the worktree" field** — runs arbitrary commands on behalf of the
  UI and reintroduces coupling through the back door; the agent itself can run its project's tools
  and report what it finds.
