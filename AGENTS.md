# AGENTS.md — rules for working on Orch

Orch is a local terminal orchestrator over several coding agents (streams) working on one project
in parallel worktrees. `BRIEF.md` is the owner's brief, `PROJECT.md` the design and vocabulary,
`plan/STATUS.md` the current state. This file is the constitution for contributors and agents.

## 1. Orientation

Open a session cheaply: read the plan, not the workspace.

1. `cargo xtask status` (the same as `plan/STATUS.md`'s first lines) and its `Next`.
2. `cargo xtask task` — the task `STATE:` names, in full; `cargo xtask task <ID>` for another.
3. The files the task's `files:` hint names and their direct callers. If the hint is wrong, fix it.
4. Only then the documents the task itself names.

`plan/map.md` says where a feature lives; read the row's anchor range, not a whole file. `plan/debt.md`
and `plan/questions.md` are reference files: search them when the task touches their area; the task
report already quotes the entries naming its files. `plan/notes/<ID>.md` is one task's research:
what was measured, decided and ruled out; `cargo xtask task <ID>` prints it.

## 2. Constraints

- **Rust only.** No JavaScript/TypeScript, no webview, no Electron/Tauri, no web server, no second
  GUI toolkit. One machine, local processes, local Unix socket.
- **Pure Rust dependencies.** No C/C++ build (`cc`, `cmake`, `bindgen`, vendored `-sys`). A new
  dependency needs one sentence of justification in the commit; prefer the standard library.
- **No `unsafe`.** `unsafe_code = "forbid"` is set at the workspace root.
- **Never crash.** Non-test code has no `unwrap()`, `expect()`, `panic!`, `unreachable!`, `todo!`,
  `unimplemented!`. Return an error with a sentence a reader can act on; use `get()` for indices that
  come from files or peers, guard divisions and casts, cap allocations sized by input, bound
  recursion. Malformed records from a socket, a config file or an agent are errors, not panics.
- **English** for code, comments, docs, commit messages. Discussion with the owner is Russian.
- **Tests are the gate.** Domain rules and the supervisor's state machine are tested headlessly
  against a fake backend; a backend adapter against recorded wire fixtures, never a live model.

## 3. Architecture rules

- **The supervisor is the only owner of agent processes and stream state.** Clients (`orch tui`,
  CLI, the chief agent) talk to it through its socket API and nothing else. No client spawns an
  agent, mutates a stream or writes another stream's session.
- **An agent program is reached only through the backend trait.** `pi`, its JSONL records, its
  provider names and its model names stay inside the backend implementation. Above the trait the
  code speaks `orch-core` types (`AgentEvent`, `PermissionRequest`, `Status`, `ModelChoice`). A new
  agent program is a new backend; a new model or provider is a config value, not a code branch.
- **`orch-core` is data and rules**: no process, no socket, no terminal, no clock, no dependency.
  The supervisor owns the lives; a client renders what it is told.
- **One permission queue.** Every backend's request for the person is a `PermissionRequest` with an
  id; an answer names the stream, the request id and an offered option; the supervisor validates,
  records the decision in the journal, and only then sends the answer to the backend. The chief
  agent answers through the same command and with the same validation as the person.
- **Closing a client never kills an agent.** State that must outlive the console — stream status,
  transcripts, the permission queue, pending questions — lives in the supervisor and on disk.
- **The application knows no project.** `orch` works with any repository or directory and embeds
  none: it reads no project file, calls no project tool, and has no plan format, task list, path or
  convention of a particular project. A stream is what its config says — key, working directory,
  optional label, backend, model — plus the events the agent reports. A change that adds a
  project-specific field, path or command is a design error, not a feature.
- **The chief agent is a client**: it has no private mutation path. Its tools are supervisor
  commands, its actions are visible in the journal, and destructive/irreversible ones need
  confirmation.

## 4. The plan

The project uses the `state-contract` plan gate: `plan/STATUS.md` carries one `STATE:` line,
`plan/BACKLOG.md` holds the tasks (`## Now`, `## Bugs`, `## Next`, `## Done`) with one entry per task
and a `files:` hint, `plan/SESSION.md` exists only while a task is in progress, `plan/notes/<ID>.md`
is that task's research note. Phases are declared in the backlog legend with `cargo xtask task
phase`; every task id starts with its phase letter.

Plan files are written only by the plan verbs, never by hand:

- `cargo xtask task start <ID>` / `task step --now <text> --resume <text>` / `task set` while working;
- `cargo xtask task close <ID> --commit <hash>` when done (rewrites `STATE`, `## Next`, deletes the
  session note);
- `cargo xtask task add|take|defer|unstart|reopen|phase` for the order and the legend;
- `cargo xtask state set|next|where` for the state line and the prose;
- `cargo xtask file` for `plan/map.md`, `debt.md`, `questions.md` and the templates.

`cargo xtask plan` checks the plan and prints every violation as a sentence; a write that would
break it is refused before anything reaches disk. Update `plan/SESSION.md` after every meaningful
step and green gate run, so a dead session loses at most the current sub-step. a discovered gap
goes to `plan/debt.md` with its tag, an owner decision to `plan/questions.md`. `plan/map.md` gains
or fixes a row when a module or feature moves.

## 5. Working with the owner

- **An unclear task is a question, not a guess.** Say what is unclear, what the code does now, and
  offer the shapes with their costs; wait for the answer before editing.
- **Plan before build** for anything larger than one file.
- **Keep it simple and incremental**: the smallest thing that works, then the next. No speculative
  abstractions.
- **Explain non-obvious decisions in one sentence** (why this crate, this boundary). A decision that
  is not reversible gets a short ADR in `docs/decisions/` (one file per decision, numbered, listed
  in `docs/decisions/README.md`).
- **Commit after every coherent, verified unit of work** — `git add <paths>`, review
  `git diff --cached`, commit in English (Conventional Commits style). A commit leaves the tree
  green.

## 6. Before finishing a task

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --lib --tests
cargo xtask plan
cargo xtask docs
```

A user-visible change adds one line to `CHANGELOG.md` under `## Unreleased` with its task id; a
refactor, a test or a plan edit adds none. Close the task with
`cargo xtask task close <ID> --commit <hash>` and leave the tree committed.
