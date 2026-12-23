# Changelog

What a person using Orch notices, newest first. One line per change with its task id. Groups per
release: Added, Changed, Fixed, Removed, Security. Refactors, tests and plan edits add no line.

## Unreleased

### Fixed

- Chief and assistant `pi` MCP tool configs are isolated in their own workdir `.pi/mcp.json`
  files instead of sharing the global `~/.pi/agent/mcp.json`, so launching or resetting the
  assistant no longer replaces the chief's tools with the restricted `send_to_chief` server and
  makes it fall back to shell commands; any legacy global `orch` entry is removed while preserving
  other servers (X23).

### Added

- `Shift +` / `Shift -` also resize the focused task sidebar in 2-column steps between 10 and 60
  columns, leaving the streams width untouched while the task sidebar is focused (D10).

- The chief's task list gains an `active` status for work in progress with the TUI showing queued
  (cyan `○`), active (yellow `▶`), done (green `✓`) and cancelled (red `×`) tasks; the chief prompt
  asks for task titles in the owner's language and for marking a task active while its stream works,
  and `Shift +` / `Shift -` (or `+` / `-`) widen and narrow the streams pane in the split layout
  (D9).

- The console can stop the supervisor explicitly with a confirmation: `S` in the Supervisor panel
  or `/stop-supervisor` in the prompt warns that active streams are interrupted and no supervisor
  stays in the background, then shuts it down over the socket and shows a stopped banner; closing
  the console still never stops the supervisor on its own, and `R` can start a fresh one again
  (B40).

- The chief can maintain an ordered task list through confirmed MCP tools (`list_tasks`,
  `add_task`, `update_task`, `remove_task`): each task has a chief-chosen short id, a title, an
  optional stream group and a `queued`, `done` or `cancelled` status, changes are journaled and
  persisted in `.orch/tasks.json`; `orch tui` shows it read-only in a task sidebar that cycles with
  `T` or `/tasks` between narrow (id and colored status), expanded (titles and stream group
  headers with counts) and hidden, while scrolling long lists (D8).

- `orch tui` select/copy mode (`s` or `/select`) is now an explicit modal vim-like log cursor over
  the rendered transcript: `h`/`j`/`k`/`l`, arrows, `w`/`b`/`e`, `0`/`^`/`$`, `gg`/`G`, counts
  and paging move the cursor, `v`/`V` make characterwise/linewise visual selections with `o` to
  swap ends, `y` copies the selection or current line through OSC 52/helper, and `Esc` steps out
  of visual selection then leaves the mode; normal `j`/`k` scrolling stays untouched outside it
  (B39).

- The assistant stream is pinned directly above the chief with a brain icon (also in its
  transcript title and prompt target), remains reachable by normal navigation, and is excluded
  from the Space chief toggle's targets (B31).

### Changed

- Fenced code blocks respect their fence length, and blocks labelled `markdown`/`md` render as
  Markdown recursively so assistant answers wrapped in a Markdown fence appear formatted (B38).

- The person's own messages render the Markdown subset inside the framed highlighted block, with
  code blocks and tables fitted to the pane width (B37).

- The person's highlighted transcript block no longer repeats a `you:` prefix on its lines; the
  framing and background already identify the owner's message (B36).

- Agent replies in the transcript render a Markdown subset with headings, emphasis, inline code,
  links, lists, blockquotes, fenced code blocks and pipe tables aligned to the pane width, while
  raw text stays available for yank and malformed input falls back to plain text (B35).

- The chief stream's own messages stand out as a green-framed, highlighted block with bright bold
  text across wrapped rows, distinct from ordinary stream messages (B34).

- The console prompt accepts `/group [name]` to assign the selected stream to a collapsible group
  or clear its group; the supervisor validates the name, saves the stream row in `orch.json`,
  updates the live stream and snapshot without relaunching it, and the help overlay documents it
  (B33).

- The person's own transcript prompts stand out as a framed, highlighted block with rules above and
  below, a distinct background and bright bold text across wrapped rows (B32).

- The chief stream row is one compact line with only the robot icon, name and status (no label or
  detail line), its label is hidden from the transcript title and info line and no default chief
  label is created; transcripts replace the agent prefix with a robot icon only for the chief's
  messages and use a tool icon instead of tool call/result words everywhere, including collapsed
  tool summaries (B30).

### Added

- A scratch assistant stream is created in `.orch/assistant` with temp scratch
  `.orch/assistant/tmp` (configurable through the root `assistant` key): it reads the project but
  writes only inside its own workdir, has no stream inspection tools, is excluded from chief wake
  events, and can hand an approved idea to the chief through a confirmed journaled `send_to_chief`
  MCP tool (D7).

## 0.7.1 - 2026-12-22

### Fixed

- A stream row whose `workdir` was deleted no longer prevents `orch serve` from starting: on
  startup it is added as `crashed` with a failure naming its key and missing path while other
  streams keep working, and a live reload refuses a new or changed missing-workdir row with a
  sentence while keeping the previous config (X22).

## 0.7.0 - 2026-12-22

### Added

- The chief agent gains a confirmed `shutdown_host` MCP tool backed by a journaled supervisor
  command: it powers the host off with `systemctl poweroff`, falling back to `shutdown -h now`,
  and the chief prompt tells it to use the tool only after the owner asked for automatic
  power-off, every other stream is idle with no open permissions and the project's tasks are
  complete (D6).

### Fixed

- `orch tui` always shows the `Permission Required` popup whenever a permission request is open
  in normal mode, regardless of pane focus, and lets `a`/`f`/`d`, `1..9` and `PgUp`/`PgDn` answer
  or scroll without first pressing `Tab` to focus the permissions pane (X20).
- `orch tui` now enables the terminal's kitty keyboard enhancement protocol when supported and
  pops it on exit, so `Shift+Enter` and `Alt+Enter` insert a newline in the prompt editor instead
  of submitting it; `Ctrl+J` and a trailing backslash remain the portable newline keys (X21).

## 0.6.0 - 2026-12-21

### Added

- Streams can be assigned to named `group` lists in `orch.json`; the supervisor carries the
  group through snapshots and StreamView and updates it on live reload without restarting the
  stream, while `orch tui` renders navigable group headers (counts, aggregated attention/unread
  badges) in first-seen order with ungrouped rows and the pinned chief distinct. `Enter` on a
  header collapses/expands its members, collapsing moves selection to the header while keeping the
  last stream's transcript, and `[`/`]` attention jumps expand a collapsed target group before
  selecting its stream (B28).
- The `orch tui` `/access` overlay can now edit the chief access policy: `p` toggles
  `ask`/`auto` with a consequence confirmation, `a`/`x` open a type/action/pattern wizard to add
  or remove path/command overrides with syntax hints, and `r` resets overrides after confirmation.
  Edits are validated and saved atomically to `orch.json`, applied live, journaled with the actor,
  refused while the chief is busy, and show dirty/error state inline without losing the draft (B27).
- `orch tui` gains a `/access` overlay showing the chief's effective access policy (`ask` or
  `auto`) with its one-line consequence, guidance rules, the config file path, and grouped path
  and command allow/deny rules with built-in or `orch.json` source badges, shadowed allows and the
  backend's built-in chief permission summary (B26).
- Working streams in `orch tui` show a compact `thinking: <last line>` indicator from live
  model reasoning, and `v` / `/reasoning` opens a scrollable live reasoning overlay for the
  selected stream; the bounded buffer is ephemeral (not journaled or snapshotted), finishes at
  turn end and clears on a new session (B24).
- `orch tui` keeps open permission requests non-modal until the permissions pane has focus
  (visible as `! N perm` badges in the header, banner and stream cards), gates `a`/`f`/`d` and
  `1..9` answers to that focus, asks `y`/`Enter` to confirm deny or remember-for-session choices,
  and records who answered (owner or chief auto) in the transcript and inbox (B23).
- `orch tui` replaces the one-line shortcut wall with focus- and mode-aware key hints that fit
  the footer without clipping, keeps the connection and permission banners separate, and adds a
  full-screen grouped keyboard help overlay on `?` (closed with `Esc`, `?` or `q`) that the slash
  menu exposes through `/help` alongside `/zoom` (B22).
- `orch tui` switches to a single-pane layout on terminals narrower than 80 columns with `Tab`
  cycling streams, transcript and permissions, zooms the focused pane (such as the transcript) to
  the full body with `Z`, and grows the permissions inbox with open requests up to a cap with a
  `+N more` overflow row (B21).
- `orch tui` auto-starts a detached `orch serve` when the socket is absent and attaches to an
  existing one, so killing or restarting the TUI leaves the supervisor alive and the next TUI
  reconnects; a `p` / `/supervisor` panel shows connection state, socket, owned PID and log tail
  with live config reload (`r`) and a confirmed supervisor restart (`R`) via a new socket
  `shutdown` command (B29).
- `orch tui` keeps a scrolled-away transcript anchored when new events arrive and shows
  `↓ N new line(s) below` in the title, and collapses long tool results and command-output blocks
  to a line-count summary that `Enter` expands or collapses without breaking the message cursor,
  yank or image hitboxes (B25).
- `orch tui` keeps the input draft, cursor and prompt history per stream (with merged global
  history fallback), restores the draft on stream switch and reconnect, names the target stream
  on the prompt line (with the chief robot icon), keeps `!` commands scoped to that target, and
  leaves the draft in place on `Esc` (B20).
- `orch tui` yanks a message at the transcript cursor (`y`) or the selected stream's last agent
  reply (`Y`) as plain contiguous text through OSC 52 with a clipboard-helper fallback, showing
  a notice naming the copied stream and message (B19).
- `orch tui` supports vim-like motions (`gg`/`G`, count prefixes, `Ctrl+U`/`Ctrl+D`, `h`/`l` pane
  switching, picker `Ctrl+N`/`Ctrl+P`/`Ctrl+D`), a highlighted transcript message cursor (`J`/`K`),
  transcript search (`/`, `Ctrl+N`/`Ctrl+P`), and follow-tail only while at the bottom, with
  Russian layout keys working for the motions too (B18).
- Stream cards in `orch tui` show unread and attention badges (`● N`, `! N perm`, `! crashed`), the
  header summarizes working/waiting/crashed/unread and the chief's state, `[` and `]` jump to the
  previous/next stream needing the owner, and `--notify` rings the terminal bell when a stream
  starts waiting for permission or crashes (B17).

### Fixed

- Scrolling up in the `orch tui` transcript no longer clips the bottom lines when the transcript
  is shorter than the pane or the terminal grows taller; the scroll position clamps to the real
  line overflow.

### Changed

- `orch tui` toggles zoom with `o` instead of `Z` so it cannot be confused with `z` sleep, queues
  `/sleep` and `z` behind a confirmation popup (with a warning for busy streams) before stopping a
  stream, and shows a banner notice with the detached supervisor pid and `p` panel hint when it
  auto-starts `orch serve`.

## 0.5.0 - 2026-12-21

### Added

- The chief stream shows a robot icon 🤖 to the left of its name in its stream row and transcript
  title so it stands out in the console (B15).
- Working streams animate a braille spinner before `working` in their stream card and the selected
  stream info line, like pi's working indicator, so the console shows when an agent is thinking
  (B16).
- The chief stream now gets broad built-in tool permissions in every project (path/write/edit,
  bash and external directories allowed, with critical secrets, privilege escalation and
  destructive commands still denied), and `chief.permission.allow`/`deny` path and command
  patterns in `orch.json` extend those defaults live without restarting (X19).
- The running supervisor reloads `orch.json` live (automatically when the file changes and on
  `orch reload`): it adds new streams, stops and removes dropped streams, and applies changed
  models, workdirs, labels, chief instructions/rules, permission policy and `idle_sleep_seconds`
  without restarting or interrupting unchanged live streams; conflicting changes to busy streams
  are refused with a readable sentence (A5).

### Fixed

- A pi RPC record over 4 MiB (for example a large tool result) no longer kills the stream and
  leaves it stuck working: pi records are read up to 16 MiB, a larger record is logged as failed
  and skipped without losing the reader, and a fatal reader error ends the session so the stream
  moves to crashed (X18).

## 0.4.0 - 2026-12-20

### Added

- Streams track their agent's thinking level end to end: the pi backend reports and sets it,
  the supervisor and protocol carry it, `orch thinking <stream> <level>` sets it from the CLI,
  and `orch tui` shows it on stream cards and the info line, opens a searchable level picker with
  `t` or `/thinking [level]`, and logs level changes in the transcript (C11, B13).
- `Space` in `orch tui` toggles between the chief stream and the last other stream selected
  before jumping to the chief (B14).

## 0.3.1 - 2026-12-20

### Fixed

- A person's `!` terminal command no longer reaches the agent's context: its output renders as a
  separate block framed by green rules, with the command's ANSI colors mapped to terminal colors
  and stray escape artifacts removed (B12).

## 0.3.0 - 2026-12-20

### Added

- The chief stream row is pinned at the bottom of the stream list, the other streams scroll above
  it to keep the selected card visible, and `Space` jumps straight to the chief stream (B11).

### Fixed

- Prompts and steering messages sent to a stream are now logged in its transcript with their sender
  (`you:` for the person, the actor's name for the chief or supervisor) and survive a supervisor
  restart (X15).
- The `Permission Required` popup is split into a scrollable text part (`PgUp`/`PgDn`) and a pinned
  answer-options part, so a long question and detail no longer push the choices off-screen (X16).

## 0.2.0 - 2026-12-20

### Added

- The supervisor sends the chief a short prompt when another stream finishes its turn, asks for a
  permission or crashes; the `wait_for_change` polling tool is removed and the chief spends no
  tokens while no stream needs it (D3).
- A chief stream launched on pi now gets its orch MCP tools without one permission prompt per tool:
  the backend writes an allow rule for the `orch` server into the chief workdir's pi permission
  config (preserving other rules) and launches the chief with `--approve`; ordinary streams are
  untouched (D4).
- In `orch tui`, `s` toggles select/copy mode: it releases terminal mouse capture so log text can
  be selected and copied with the terminal shortcut, and `s` again restores image-path clicks (B9).
- `orch tui` can start a fresh session for the selected stream with `n` (confirmed with `y` or
  Enter): it sends `new_session` like `orch new-session`, clearing the log, usage and context without
  leaving the console (B10).
- The `orch tui` prompt input wraps long text, grows and scrolls its box, and accepts multi-line
  prompts: `Shift+Enter`, `Alt+Enter`, `Ctrl+J` or a bracketed paste inserts line breaks while
  `Enter` still sends and `Ctrl+S` still steers (X2).
- The `orch tui` model picker is a scrolling window around the selected row (PgUp/PgDn, Home/End)
  and its title shows the cursor position and total, so long catalogs stay navigable (X3).
- The `orch tui` banner now reports send outcomes: a prompt sent to a busy stream is queued until
  the turn ends (with `Ctrl+S` to steer and `x` to abort), and steer/abort results are confirmed
  (X4).
- The `orch tui` prompt editor behaves like pi's: a movable cursor, line/word editing, kill and
  yank, multi-line `Up`/`Down`, prompt history with draft restore, backslash-Enter newline, and
  `Ctrl+C` clear-then-quit / `Ctrl+D` exit on an empty editor (X5).
- The `orch tui` transcript wraps long agent messages, tool results and command output to the
  pane width instead of clipping them, and scrolling counts the wrapped rows (X6).
- In the `orch tui` prompt input, `!command` runs a terminal command in the stream workdir through
  its backend and includes the output in the next model context; `!!command` keeps it out of the
  model context. Output streams into the transcript and the input hint marks bash mode (X7).
- Typing `/` in the `orch tui` prompt input opens a filtered slash-command menu with Tab/Enter
  completion and selection keys, and runs built-in console commands (`/model`, `/new`, `/abort`,
  `/wake`, `/sleep`, `/select`, `/refresh`, `/help`, `/quit`); unknown `/text` is sent to the agent
  as a prompt (X8).
- The `orch tui` letter shortcuts work with the Russian ЙЦУКЕН keyboard layout (same physical
  keys as Latin), while the prompt editor still inserts Cyrillic text unchanged (X9).
- Each stream's agent process tree is sampled about once a second on Linux: the `orch tui`
  metrics line for the selected stream and `orch status` show CPU percent and resident memory
  (`CPU 12.5% · RAM 128M`) when the backend reports a process id (X10).
- The chief stream always runs while other streams start sleeping without an agent process (dim
  gray in the TUI); a first prompt/command wakes them, `w`/`z` and `/wake`/`/sleep` start/stop a
  stream process, idle non-chief streams stop after 30 minutes keeping their resume token, and the
  chief gets `start_stream`/`stop_stream` MCP tools (X13).
- `orch serve` prints concise timestamped lifecycle lines to stderr for stream add/start/working/
  idle/crashed, permissions asked/answered, failures, commands, model switches, restarts and new
  sessions, while skipping messages, tool calls, usage and resource samples (X11).
- The `orch tui` model picker has live search: typing filters provider/model by tokens,
  Backspace/Ctrl+U edit the query, arrows/PgUp/PgDn/Home/End move over the filtered list, and
  Enter switches the selected match (X12).

- The project bootstrap: the plan gate, `orch-core` vocabulary (streams, events, permission
  questions) and the `orch` binary skeleton.
- `orch serve` owns the streams on a local Unix socket; `orch status` and `orch prompt <stream> <text>`
  talk to it from another terminal (A3).
- Every permission request lands in one supervisor queue, answers are validated and journaled to
  `.orch/journal.jsonl` before the agent continues; `orch permissions` lists the queue and `orch
  answer` answers one request by id (A4).
- Each stream's provider and model are its config profile; backends report their available models
  and providers, unavailable switches are refused with the backend's reason, and `orch models` /
  `orch model` list and switch a stream's profile (C1).
- The chief agent reaches the supervisor through `orch mcp`, an MCP stdio server whose tools map to
  socket commands; prompt and permission actions require confirmation and every chief action is
  journaled with its actor (D1).
- `orch tui` is the terminal console: stream cards with status, model and last activity, the
  selected stream's transcript with prompt/steer/abort, a one-keypress permission inbox, a model
  picker calling `set_model`, j/k navigation and a reconnect banner (B1).
- Streams survive a supervisor restart: their config snapshot, last status, session reference and
  append-only event log live under `.orch/`, restored streams show `resuming` until their agent
  relaunches or resumes, a missing workdir is a named error and the permission journal persists (D2).
- `orch init` writes `orch.json` from `git worktree list` (one stream per branch/worktree), prompts
  for provider/model unless flags are given, and skips git with repeatable `--workdir <key>=<path>`
  rows (C2).
- `orch man` shows the embedded `man/man1/orch.1` manual page through `man -l`, and `orch man
  --print` prints the roff text (C3).
- `orch tui` color-codes stream statuses and cards, transcript events, the permission inbox and the
  model picker, and shows a waiting-permission banner with one-key answer hints (B2); a waiting
  request opens a `Permission Required` popup with the full question, detail, numbered options and
  key hints (B3); the focused pane is marked with a yellow bold border and `* ` title on Tab (B4);
  left stream cards drop the repeated model, the selected stream's model/workdir moves to the
  bottom info line, and statuses use bright working/waiting/idle colors (B5); the TUI uses explicit
  truecolor RGB colors so themes cannot wash them to gray, and every transcript prefix has its own
  color (B6).
- A config `chief` settings object with `"stream": "chief"` no longer requires a hand-written
  `chief` row in `streams`; `orch serve` creates the default `.orch/chief` stream (C10).
- In `orch tui` the `chief` stream is separated by a horizontal divider in the stream list and
  `started:` transcript lines use their own color (B8).
- `orch new-session <stream>` and the confirmed MCP `new_session` tool start a fresh session in an
  idle stream like pi `/new`: context, usage and transcript ring reset, the old log is archived and
  the resume token replaced; busy/crashed streams are refused and the TUI clears the transcript
  (C9).
- The chief stream receives a generated role/system prompt (tools, stream key/label matching,
  watching and permission policy) plus project settings from `orch.json` (`chief.instructions`,
  `chief.permission_policy` ask|auto, `chief.permission_rules`); `wait_for_change`,
  `get_last_message` and `notify_owner` tools watch and alert, and `ask` policy refuses
  self-answering (C8).
- Image tool results now show a highlighted `image: <path>` line in the transcript; clicking the
  path opens the image with the system viewer (C7).
- `orch tui --system-colors` switches the console from its default truecolor RGB palette to the
  terminal theme's ANSI colors (B7).
- pi usage records become a stream usage summary (input/output/cache tokens, cache-hit rate, cost,
  context tokens/window, auto-compaction), persisted across restarts and shown in a bottom metrics
  line of the TUI like `↑268k ↓305k R71M CH100.0% $0.435 55.9%/1.0M (auto)` (C6).
- `orch init` adds a chief stream (`.orch/chief`, `--no-chief` to skip), `orch serve` adds one for
  older configs, and the pi backend registers `orch mcp` in pi's `mcp.json` for the chief stream
  while ordinary streams exclude `mcp__orch__*` (C5).
- `scripts/install.sh` builds the release binary as the invoking user and installs `orch` and its
  man page into the local prefix (`/usr/local` by default, `--user` for `~/.local`), using sudo only
  for the install steps when needed (C4, X1).

### Changed

- Wake events that arrive while the chief is busy are merged into one supervisor prompt delivered
  when its turn ends, and the chief is told to end its turn after prompting streams instead of
  polling them (D5).
