# Orch — an agent orchestrator

A local console over several coding agents working in parallel, each in its own working directory
(usually a git worktree), with its own agent process and model. It works with any project and knows
none of them. The supervisor owns the agent processes, one window shows every stream, their
logs and results, and every permission question an agent asks lands in one queue. An agent program
is replaceable: `pi` is the first backend, not the definition of the tool.

Status lives in `plan/STATUS.md`; the owner's brief is `BRIEF.md`; the design is `PROJECT.md`; the
rules are `AGENTS.md`.

## Build and run

```sh
cargo build
cargo test -p orch-core --lib --tests
./target/debug/orch help
cargo xtask status
```

The bootstrap binary only prints its usage: the supervisor (`orch serve`) and the terminal console
(`orch tui`) are the first tasks of the plan.
