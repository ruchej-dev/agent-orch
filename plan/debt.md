# Known debt

Gaps accepted for now. Read the entries whose tag matches the area of the task in hand; the whole
file is not part of a session start. An entry leaves this file when the fix lands.

Tags: `[plan]` the plan tool and its format, `[core]` `orch-core`, `[supervisor]`, `[backend]`,
`[tui]`.

- `[plan]` `state-contract` lives as a copy in this repository and in the owner's other project,
  because the generic crate has no home of its own yet (ADR 0004). What lands it: a repository (or a
  workspace crate both projects depend on) for `state-contract`, then both copies become a
  dependency and the vendored directory leaves.
- `[plan]` The vendored `state-contract` still spells its close marker `z3l-closed` in a note. It
  is a functional tag of the generic crate, not a dependency of `orch`, but the name points at one
  project; when the crate gets its own home the tag is renamed in both copies in one change.
