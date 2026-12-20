# Open questions

Decisions waiting for the owner. Kept out of `STATUS.md` so the start of a session stays short; read
this file only when a task touches the question.

- Where the supervisor's runtime files live: a workspace-local `.orch/` (socket, journal, logs) or
  the user's runtime/state directories (`$XDG_RUNTIME_DIR`, `$XDG_STATE_HOME`). Proposed default:
  workspace-local `.orch/` (gitignored), so several projects can each run their own supervisor.
- Whether the chief agent is a `pi` instance launched by the supervisor from a config entry, or a
  pluggable role any backend can fill (proposed: any backend, first with pi).
- Whether a stream may have more than one agent process (one per task) or exactly one, as today.
