# Session

Copy this file to `plan/SESSION.md` when a task starts, fill it in, and delete it when the task is
committed. It exists only while `STATE: ... state=doing`. Keep it under 50 lines: it is a working note,
not a report.

```text
task: A1
goal: one sentence, the user-visible result

steps:
  [x] what is already finished in this task
  [ ] what is still open

now: the exact sub-step in progress, with the symbol or file
blocked: nothing | what it waits for
run: the command that shows the current state (test, clippy, a manual check)
resume: the first action a fresh session takes, as a command or a concrete edit
map: the plan/map.md row to start from (optional)
decisions: choices made during the task that a reader would otherwise re-litigate
```

Rules:

- `task:`, `goal:`, `now:` and `run:` must be non-empty — `cargo xtask plan` fails without them;
- update it after every meaningful step and after every green gate run, not once at the end;
- `run:` reproduces the state you are in; `resume:` is what you would do next if this session died;
- a note is working memory, not a report; the research that outlives the task goes to
  `plan/notes/<ID>.md`.
