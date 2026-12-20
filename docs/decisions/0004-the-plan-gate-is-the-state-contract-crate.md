# 0004. The plan gate is the `state-contract` crate

- Status: Accepted; governs `xtask` and `plan/`
- Date: 2026-12-20

## Context

The owner already works with a plan discipline: `plan/STATUS.md`, `plan/BACKLOG.md`, task verbs
and a gate that refuses a broken plan before writing it. The gate (`state-contract`) has no
dependencies and is meant to be reused: its CLI, its verbs and its output are the same product for
any project. It is development tooling, not part of the orchestrator.

## Decision

**This repository keeps that plan workflow for its own development, and its `xtask` hosts the
`state-contract` CLI.**

- `state-contract/` in this repository is a copy of the generic crate taken at bootstrap; `xtask`
  is a thin binary that resolves the checkout and calls the crate with this project's `Config`.
  Every plan command (`status`, `task`, `state`, `plan`, `docs`, `next`) comes from the crate, not
  a local copy of the logic.
- `plan/state.conf` names the runner (`cargo xtask`), the decisions directory and the project.
- The copy is a bootstrap convenience, not a second fork: when the crate moves to a home of its
  own, this directory goes away.
- **The `orch` crates do not depend on it and the tool knows no target project.** `plan/` and
  `docs/decisions/` describe how this repository is developed; nothing in `orch-core`, the
  supervisor, the console or a backend reads them or any other project's files (ADR 0005).

## Consequences

- The owner reads the same status block and uses the same verbs in every project that follows this
  discipline.
- Two checkouts carry a copy of the crate until it has its own home; that is recorded in
  `plan/debt.md` and leaves when the shared home lands.

## Alternatives

- **A path dependency on a sibling checkout** — couples this repository to another checkout and
  breaks a standalone clone.
- **A minimal markdown plan with no gate** — cheaper for a day, then the plan rots and a second,
  weaker workflow appears.
