# state-contract

A plan gate for agent-driven projects: three small files carry the state of the work, and one check
keeps them honest. Zero dependencies, standard library only.

## What

The contract is three files under `plan/`:

- `STATUS.md` — exactly one `STATE:` line (`milestone`, `phase`, `task`, `state`, `base`, `updated`),
  a `Where we are` section and a `Next` paragraph;
- `BACKLOG.md` — one entry per task with a stable id and a `files:` hint, in `## Now`, `## Next` and
  `## Done`;
- `SESSION.md` — the live note while a task is in progress: `task`, `goal`, `steps`, `now`, `blocked`,
  `run`.

A project that works in several checkouts adds one optional line under the state line —
`STREAMS: agent=J catalog=O` — and then each declared stream keeps its own note
(`plan/SESSION.agent.md`) and its own entry in progress; the primary stream is `app`, it owns every
phase no other stream names, and `STATE: task=` and `state=` speak about it alone. Without the line
there is one stream and the contract is the one above. A question about the current tasks is answered
for the stream the checkout serves — its branch names it — and never for every stream's list merged.

`plan/notes/<ID>.md` is an optional fourth thing: the research note of one task. It carries what a
session measured and ruled out — file and line pointers, dead ends, choices — never status, a
`files:` hint or a commit, so it cannot contradict the plan. `task` prints it; nothing else reads it.

`state_contract::check(root)` parses them, cross-checks them and returns a `Summary` — including
whether the session looks interrupted — or every violation as a readable sentence. `Summary.streams`
holds one row per stream: its key, the task it is working, and its parsed note. `state_contract::task(root, id, opts)` returns everything the plan
says about one task, framed for a human, and `state_contract::task_view(root, id)` returns the same
as data for a host that adds facts of its own (git, file sizes, decisions). `state_contract::status(root)` returns the block a task runner
prints at the start of a session: the state line, the head commit, the session note's
`task`/`now`/`blocked`/`run` while a task runs, and the current task with the next three. The check
also reads `README.md`, when the project has one, and rejects a status line or a milestone there: a
README describes the product, the state lives in `plan/STATUS.md`.

## Usage

The crate ships a complete command line. `cargo run -p state-contract -- help` lists the table, and
`help <command>` prints one usage line; a host that embeds the tool adds its own commands to the same
table, so one help lists everything.

| Command | Does |
|---|---|
| `plan` | the gate: the plan files, the notes, the map, the debt tags and the base against git |
| `status` | the session-start block: `STATE`, `head`, the note's fields, one row per stream, `interrupted`, the next tasks |
| `task [<id>]` | one task in full: fields, files with line counts and last commits, map rows, notes, `RELATED`, debt, questions, ADRs, the closing commit |
| `task list` | one line per task, filtered by `--section`, `--status`, `--phase` and `--grep` |
| `task --md` / `--paths` | the same task for an agent, or one path per line for a shell loop |
| `task add\|start\|set\|step\|note\|close\|reopen\|take\|defer\|unstart\|drop` | write the plan, each verb validated before it lands and printable with `--dry-run`; `--repair` lets a write through that removes a violation and adds none. `add` lands an entry at the end of `## Next` unless `--section` says otherwise, and `--at top` is the interjection: it implies `## Now` and points `state` at the new task |
| `task phase <L> --name <text>` / `task phase --declare L=text …` | the phase legend: one clause per id prefix, declared or updated in the same gated write; several letters travel in one call because a plan whose ids name an undeclared phase is refused |
| `state set k=v` / `state streams` / `state next` / `state where` | one field of the `STATE:` line, the `STREAMS:` declaration (`state streams agent=J catalog=O`, no pairs puts the plan back on one stream), the `## Next` paragraph, or the `## Where we are` prose; `state next --task <id>` moves the paragraph and the current task in one write |
| `file <plan/map.md\|…>` | one reference file (`map`, `debt`, `questions`, `refactor`, `rename`, the template) through the same gate and diff |
| `dashboard [--task <id>]` | the framed overview, optionally with one task expanded |
| `docs` | the decisions `README.md` against the files it indexes |
| `agents` | the session contract below, filled with the project's own command lines |
| `init` | `plan/` for a new project, scaffolded so it passes the gate |

Every command takes `--root <path>` (default `.`), `--width <n>` (default 80) and `--no-color`;
ANSI is on only when stdout is a terminal.

### Layout

The convention is the format: `plan/` holds the files, `plan/notes/` the research notes. Two things a
project may rename live in `plan/state.conf` (absent means the defaults):

```text
runner = cargo xtask          # the command line a session runs
decisions = docs/decisions    # where the architecture decisions live
project = Z3L          # the name `agents` speaks about
```

An unknown key is an error, so a typo cannot quietly keep a default.

### Entry fields

A backlog entry may carry labelled parts after its opening sentence. They are parsed in file order,
in any case, and the report prints them one by one:

```markdown
- `[ ]` **A3** what the user gets, in one sentence — rules: B1, B4.
  Why: the observation that makes it a task, with the numbers.
  Shape: what moves where, in which file.
  Done: how a reader knows it landed.
  Commits: one, or one per step.
  `files: crates/model/src/lib.rs, crates/model/src/contour.rs`
```

Only `Rules`, `Why`, `Shape`, `Done` and `Commits` are fields; `files:` stays the hint it always was,
and the opening sentence before the first label is the `lead` — the line a one-screen status block
shows.

## Writing the plan

The crate parses and renders; the writer is a host's, and it gets two pieces from here. `edit`
splices line ranges — one command owns the lines of its entry, every other byte of the file is
copied — and `check_text` validates a plan that is still in memory, so a command that would break
the plan can refuse before anything is written:

```rust
let backlog = state_contract::edit::set_marker(&backlog, "A3", state_contract::edit::DOING)?;
let plan = state_contract::PlanText {
    status: &status,
    backlog: &backlog,
    sessions: &sessions,        // the session notes as `(path, text)`
    notes: None,                // `plan/notes/` when the change touches it, else the disk
    references: Some(&map),     // `plan/map.md`, `plan/debt.md`, `plan/questions.md` as `(path, text)`
};
state_contract::check_text(root, &plan, &git)?; // the caller writes only after this returns `Ok`
```

A file the change writes is checked as it will be, not as it is on disk: the notes and the three
validated reference files enter the plan as text, so a `file` write of `plan/map.md` cannot land a
stale row (P27).

The prose under `## Next` is the one part of `plan/STATUS.md` a command has to own, because the gate
requires it to name the current task: `edit::set_section` replaces a whole section body, and a close
that changes the current task takes the new paragraph with it.

An empty work order is a legal state: `STATE: task=-` says no task is scheduled, `## Now` holds
none of the plan's own tasks (a declared stream may still be working one), and `## Next` opens with
`Nothing is scheduled`. `close` and `defer` that empty the order write that line and that sentence
in the same validated write, `take` puts a parked entry back and restores `task=`, and `status`,
`next` and `task` render the empty order instead of looking up a task called `-`.

A session can also end without its task moving: `unstart` clears the marker, removes the stream's
session note and returns `state` to `idle` while the entry keeps its place in `## Now`, so the task
that unblocks it can take the top of the order in front of it. `defer` is the other ending — the
entry leaves the order, because its moment is later than the rest of the order — and `reopen` is
the only verb that takes a `[x]` entry back.

The phase legend is the intro paragraph of `plan/BACKLOG.md` that says what each id prefix means. A
project may leave it out; once it is there the gate holds the file to it — every clause in the form
the writer produces, and every letter an id starts with declared, or a sentence naming
`cargo xtask task phase`. `edit::set_phases` rewrites the paragraph whole, so the ids and the
vocabulary that explains them cannot drift.

`Z3L`'s `cargo xtask task add|start|set|step|note|close|reopen|take|defer|unstart|drop|phase` and `cargo xtask state
set` are the reference host: they take `--dry-run`, print the diff, hold `plan/.lock` while they
write and land each file through a temp file and a rename.

## Why

An agent starts with no memory of the previous session. The plan files are that memory; the gate is
what stops them from lying. A `STATE` pointing at a task that is not in `## Now` sends the next
session to the wrong place, a dead `files:` hint sends it to a file that does not exist, and a
session note without `now:` turns a resume into a rewrite.

## Install

1. Add the crate to the tool that runs your checks (a path, git or registry dependency):

   ```sh
   cargo add --path ../state-contract state-contract
   ```

2. Copy the templates into your plan directory and replace the placeholders — `{{PROJECT}}`,
   `{{MILESTONE}}`, `{{TASK_ID}}`, `{{DATE}}`, `{{TASK_COMMAND}}` (for example `cargo xtask task`):

   ```sh
   mkdir -p plan
   cp ../state-contract/templates/STATUS.md ../state-contract/templates/BACKLOG.md plan/
   cp ../state-contract/templates/SESSION.template.md plan/
   mkdir -p plan/notes && cp ../state-contract/templates/NOTE.md plan/notes/{{TASK_ID}}.md
   ```

3. Point your runner at the crate's table — this is all a host needs to write:

   ```rust
   // xtask/src/main.rs
   fn main() {
       let config = state_contract::Config { runner: "cargo xtask".to_owned(), ..Config::default() };
       std::process::exit(state_contract::cli::run_main(&workspace_root(), &[], config));
   }
   ```

   Add your own commands to the same table with `state_contract::cli::main_with(&MY_COMMANDS, config)`.
   Nothing in the host reads or writes a plan file. Then paste `templates/AGENTS.section.md` into the
   instructions your agent reads.

   A library caller can still use the pieces directly — `check`, `status`, `task_view`, `edit`,
   `check_text` — and the `State`/`Task` values they return.

   ```rust
   let workspace = Path::new(".");
   match state_contract::status(workspace) {
       Ok(block) => print!("{block}"),
       Err(violations) => return Err(violations),
   }
   ```

## Checks

| Area | Fails when |
|---|---|
| state line | no `STATE:` line, a missing `milestone`/`task`/`state`/`base`/`updated` field, more than one `STATE:` line, or an indented one |
| state values | `state` is neither `idle` nor `doing`; `task=` names a task the backlog does not have, one that is done, one that sits outside `## Now`, or one that is not the first unfinished task in `## Now`; `updated=` is not a `YYYY-MM-DD` calendar date |
| state history | `updated=` is earlier than the date of the `base` commit |
| backlog shape | no `## Now`/`## Done`; a duplicated id; `[x]` outside `## Done`; a `## Done` entry without `[x]`; a task line without a `**bold**` id |
| files hints | an unfinished task without a `files:` hint, or a hint naming a path that does not exist |
| session note | a stream with two `[~]` entries in `## Now`; the plan's own stream `doing` without a `[~]` task, without a `plan/SESSION.md`, or with a note about another task; a declared stream working a task without its `plan/SESSION.<key>.md`; a note missing `task`, `goal`, `now` or `run`; a note no stream is working under, or one whose path names no declared stream |
| stream line | a `STREAMS:` line that is not one `key=letters` pair per stream, a key that is not lowercase, `app` declared again, a phase owned twice, or a stream that owns no phase |
| notes | a `plan/notes/` file that is not `<task id>.md`, one named after a task the backlog does not have, an empty note, or a note over 250 lines |
| next paragraph | the `## Next` section of `plan/STATUS.md` names another task than `STATE: task=`, or names none while the section exists |
| feature map | a `plan/map.md` row names a path that does not exist |
| debt tags | a `plan/debt.md` entry carries a tag the `Tags:` line does not declare, or tags without a `Tags:` line |
| budget | `STATUS.md` over 70 lines, any session note over 50 — a warning nobody reads is not a check |
| history | a done task without a commit hash, or a hash that is not a commit in the repository |
| base | `base` is not a commit, or is not an ancestor of `HEAD`; an idle plan whose `base` lags commits that touched anything but `plan/` — except in a `stream/<key>` worktree of a declared stream, where that lag is the design and the primary judges it; `HEAD` itself is legal while the plan edit is uncommitted |
| readme | `README.md` carries a `Status:` line or an `M<digit>` milestone: a README describes the product, the state lives in `plan/STATUS.md` |

The `files:` hint may wrap onto an indented continuation line, and a task marker may be wrapped in
backticks for rendering; both forms parse.

## Extending

A check is a pure function that returns `Vec<String>`, called from `analyze` in `src/validate.rs`;
add it there and give it a test next to the others. A check that needs the filesystem or git belongs
in `check_with` and takes a `&dyn Git` (`src/git.rs`) so its test needs no repository: implement the
trait for a fake with a `head`, a commit list and an ancestor list.

## Used by

Z3L — a native cabinet-furniture editor in Rust — is the first consumer: its `cargo xtask` is a
table entry, and the only code it adds is its layer rules and its `ci` step list. Everything else —
`plan`, `status`, `task`, `next`, `dashboard`, `docs`, `state` — comes from this crate.

## License

Apache-2.0 — [`LICENSE`](LICENSE); the attribution notices are in [`NOTICE`](NOTICE).
Copyright 2026 Alexander Grigoryevich Vinogradov.
