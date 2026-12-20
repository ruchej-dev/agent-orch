# 0004. The plan gate is the Z3L `state-contract` crate, copied at bootstrap

- Status: Accepted; governs `xtask` and `plan/`
- Date: 2026-12-20

## Context

The owner already works with Z3L's plan discipline: `plan/STATUS.md`, `plan/BACKLOG.md`, task verbs
and a gate that refuses a broken plan before writing it. The gate (`state-contract`) has no
dependencies and is meant to be reused: its CLI, its verbs and its output are the same product for
any project.

## Decision

**This project keeps the same plan workflow, and its `xtask` hosts the `state-contract` CLI.**

- `state-contract/` in this repository is a copy of the Z3L crate at bootstrap; `xtask` is a thin
  binary that resolves the checkout and calls the crate with this project's `Config`. Every plan
  command (`status`, `task`, `state`, `plan`, `docs`, `next`) comes from the crate, not a local
  copy of the logic.
- `plan/state.conf` names the runner (`cargo xtask`), the decisions directory and the project.
- The copy is a bootstrap convenience, not a second fork: when the crate moves to a home of its
  own, both projects point at that home and this directory goes away.

## Consequences

- The owner reads the same status block and uses the same verbs in both projects.
- Two checkouts carry a copy of the crate until it has its own home; that is recorded in
  `plan/debt.md` and leaves when the shared home lands.

## Alternatives

- **A path dependency on `../z3l/state-contract`** — couples this repository to the Z3L checkout
  next to it and breaks a standalone clone.
- **A minimal markdown plan with no gate** — cheaper for a day, then the owner gets a second,
  weaker workflow and the first broken plan goes unnoticed.
