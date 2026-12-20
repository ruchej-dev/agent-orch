# Known debt

Gaps accepted for now. Read the entries whose tag matches the area of the task in hand; the whole
file is not part of a session start. An entry leaves this file when the fix lands.

Tags: `[plan]` the plan tool and its format, `[core]` `orch-core`, `[supervisor]`, `[backend]`,
`[tui]`.

- `[plan]` `state-contract` lives in two checkouts: Z3L and this project both carry a copy of the
  crate, because it has no home of its own yet (ADR 0004). What lands it: a repository (or a
  workspace crate both projects depend on) for `state-contract`, then both copies become a
  dependency and the vendored directory leaves.
