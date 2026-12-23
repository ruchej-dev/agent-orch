<p align="center">
  <img src="docs/assets/orch-logo.svg" alt="Orch" width="520">
</p>

# Orch — an agent orchestrator

A local console over several coding agents working in parallel, each in its own working directory
(usually a git worktree), with its own agent process and model. It works with any project and knows
none of them: a stream is a config row, and everything else comes from the agent's own events.
`pi` is the first backend, not the definition of the tool.

Status lives in `plan/STATUS.md`; the owner's brief is `BRIEF.md`; the design is `PROJECT.md`; the
rules are `AGENTS.md`.

## How it fits together

```mermaid
flowchart LR
  TUI["orch tui"] <-->|"JSONL · .orch/orch.sock"| SUP["orch serve · supervisor"]
  CLI["orch status / prompt / answer / model …"] <-->|"JSONL"| SUP
  CHIEF["chief stream · pi + orch MCP"] -->|"orch mcp tools"| SUP
  SUP -->|"lazy spawn / wake · pi --mode rpc"| A["stream dev → project A"]
  SUP --> B["stream core → project A / worktree"]
  SUP --> C["stream b-main → project B"]
  SUP <-->|"snapshots · logs · tasks · journal"| STATE[(".orch/")]
  SUP -->|"permission inbox + events"| TUI
```

- **Supervisor** (`orch serve`) is the single owner of agent processes, stream state, the
  permission queue, the journal and the socket.
- **Clients** (`orch tui`, CLI commands, `orch mcp` for the chief) only talk to the supervisor over
  the local Unix socket; closing a client never kills an agent.
- **Streams** are independent config rows with their own workdir, backend, model, log and process;
  the chief is one stream that always runs and coordinates the others through its MCP tools.

## Build

```sh
cargo build --release
# binary: ./target/release/orch
```

`pi` must be on `PATH` for the `pi` backend.

## Install

```sh
./scripts/install.sh            # release build as you; sudo only for /usr/local install if needed
./scripts/install.sh --user     # same into ~/.local/bin and ~/.local/share/man/man1, no sudo
./scripts/install.sh --prefix /opt/orch
./scripts/install.sh --no-build # install an already built target/release/orch
```

Run the script as your user, not with `sudo ./scripts/install.sh`: the build must see your
rustup/cargo environment, and the script asks for `sudo` itself only for the directory and file
installation steps when the prefix is not writable. `--user` needs no privileges at all. Run
`./scripts/install.sh --help` for all options.

## Initial config

Run from a repository or a directory containing your worktrees:

```sh
orch init
```

It asks for the provider and model (`Provider (blank for none):`, `Model:`) and writes
`orch.json` with one stream per git worktree, keyed by branch (`feature/x` becomes `feature-x`,
with `-2` suffixes for collisions). Main, linked and detached worktrees are included; bare
repositories are skipped. It also adds a `chief` stream whose workdir is the gitignored
`.orch/chief`, and writes `"chief": "chief"` so the supervisor knows which stream gets the
chief tools. Pass `--no-chief` to skip that row. `orch serve` also adds an assistant stream in
`.orch/assistant` with its scratch directory `.orch/assistant/tmp` without editing the file.

To skip git entirely, pass workdirs by hand:

```sh
orch init --workdir dev=/path/to/main --workdir feature-x=/path/to/worktree \
  --provider opencode-go-2 --model deepseek-v4.1-flash
```

Without `key=`, the stream key comes from the directory name. Other flags: `--backend <name>`
(default `pi`), `--config <path>` (default `orch.json`), `--no-chief`, `--force` to overwrite an
existing config. The config is local to the project (`orch.json` in the root); `.orch/` holds
generated runtime files and is gitignored.

### Several unrelated projects

One workspace can list streams from **different projects** in unrelated folders; the orchestrator
never assumes they share a git repository. Use a dedicated workspace directory with its own
`orch.json` and pass every directory (projects and their worktrees) to `orch init --workdir`:

```mermaid
flowchart TB
  W["~/orch-workspace/\norch.json + .orch/"] --> A["proj-a-dev → /home/.../proj-a"]
  W --> B["proj-a-feat → /home/.../proj-a-wt/feat"]
  W --> C["proj-b-main → /home/.../proj-b"]
  W --> D["proj-b-fix → /home/.../proj-b-wt/fix"]
  W --> CH["chief → .orch/chief · always running"]
```

```sh
mkdir -p ~/orch-workspace
cd ~/orch-workspace

orch init --provider opencode-go-2 --model deepseek-v4.1-flash \
  --workdir proj-a-dev=/home/alx/projects/proj-a \
  --workdir proj-a-feat=/home/alx/projects/proj-a-wt/feat \
  --workdir proj-b-main=/home/alx/projects/proj-b \
  --workdir proj-b-fix=/home/alx/projects/proj-b-wt/fix

orch serve --config ~/orch-workspace/orch.json
# in another terminal:
cd ~/orch-workspace && orch tui
```

What you get: one board/TUI, one chief, one permission inbox and one journal for all projects;
`!command` runs in the selected stream's own directory; workdirs are canonicalized by `init` and
should be absolute (a relative `workdir` in a hand-written config resolves against the `serve`
working directory, not the config directory). Give keys a project prefix (`proj-a-dev`), set
`label` in `orch.json` to a readable name, and optionally set a non-empty `group` such as
`"proj-a"` on each row to collect streams into collapsible named groups in the console. You can
also assign the selected stream from the console with `/group <name>` (or `/group` to clear it):
the supervisor validates the name, saves the row in `orch.json`, updates the live stream and
snapshot without relaunching it, and the group header appears immediately.

The alternative is **one supervisor per project** (each project has its own `.orch/orch.sock`,
chief and journal): stronger isolation, but a TUI or chief sees only one supervisor at a time.

Current limits to know:

- pi sends a whole tool result in one RPC record: records up to 16 MiB are delivered, a larger
  record is discarded with a `failed:` notice in the stream log while the reader continues, and a
  fatal reader error ends the session and marks the stream crashed instead of leaving it working.
- `orch init` discovers git worktrees of only one repository; for several projects enumerate
  `--workdir key=path` rows (a small shell script can collect `git worktree list` per repo).
- Streams are grouped only by their optional `group` field (plus keys and labels); the supervisor
  picks up `orch.json` changes live: edit the file or run `orch reload` (the file is also polled).
  New streams are added, removed streams are stopped and dropped from the board and their snapshot
  is deleted, and changed models, labels, groups, workdirs, chief instructions/rules, permission
  policy and `idle_sleep_seconds` apply without restarting the supervisor or interrupting unchanged
  streams.
  Changing a stream's workdir/backend or removing it is refused with a sentence while that stream
  is working or waiting for permission; changing chief settings is refused while the chief is busy.
  A new or changed stream row whose `workdir` does not exist is refused with a sentence naming the
  stream and missing path, keeping the previous config and the other streams unchanged.
- On `orch serve` startup a stream row whose `workdir` is missing is added as `crashed` with a log
  line naming the stream and missing path, so the supervisor still listens and other streams work;
  restore the directory or fix/remove the row and reload.
- Existing keys are restored on `orch serve` from their snapshot in `.orch/streams/<key>.json`,
  which wins over an edited `workdir`/`label`/`group`/`backend` row until the next live reload; a reload
  updates the runtime and snapshot, and a removed row deletes its snapshot (the event log is kept).
- The chief runs in `.orch/chief`; on a pi backend it gets broad built-in permissions for every
  project (path/write/edit/bash and external directories allowed, with critical secrets and
  destructive commands denied) and `chief.permission.allow`/`deny` overrides by path or command
  pattern; the overrides reload live and deny wins.
- The assistant runs in `.orch/assistant` with scratch `.orch/assistant/tmp`; on a pi backend it
  may read the project and run examples, but write/edit tools are denied outside its own workdir
  (critical secrets and destructive commands stay denied). It receives only a restricted `orch
  mcp --assistant` surface whose single tool `send_to_chief` sends a confirmed, journaled brief
  to the chief; it gets no stream-inspection tools and is excluded from chief wake events.

## Run

Terminal 1:

```sh
./target/release/orch serve --config orch.json
```

The socket defaults to `<config dir>/.orch/orch.sock`. CLI and TUI clients look for
`.orch/orch.sock` in the current directory unless `--socket <path>` is passed.

If an older `orch.json` has no chief stream, `orch serve` adds a default `chief` stream in memory
(`.orch/chief`, using the first stream's backend/model) without editing the file. When the `pi`
backend launches the chief stream it adds/updates the `orch` entry in that workdir's own project
pi config (`<workdir>/.pi/mcp.json`, preserving other servers there) and removes any legacy shared
`orch` entry from `~/.pi/agent/mcp.json` without touching other servers; ordinary streams exclude
the `mcp__orch__*` tools and never receive the chief's server.

The assistant stream is added automatically when missing (`.orch/assistant`, using the first
stream's backend/model) unless the config names an existing `assistant` stream; it starts
sleeping like other non-chief streams and never wakes the chief on its own turns.

The chief stream always runs. Every other stream starts **sleeping** (`status: sleeping`): no
agent process is launched until the first prompt or terminal command, a manual wake, or a chief
start command; sleeping streams render in a dim gray in the TUI. A sleeping stream's next prompt
or command starts its process and resumes its saved session when the backend supports it; an
idle non-chief stream stops its process after 30 minutes (configurable through
`"idle_sleep_seconds"` in `orch.json`, or `SupervisorConfig::stream_idle_sleep`; `0` disables it)
and falls back to sleeping with its resume token kept.

Terminal 2 (from the same directory):

```sh
orch status
orch tui
# after editing orch.json:
orch reload
```

Closing `orch tui` never stops agents; closing `orch serve` shuts the sessions down and a later
`orch serve` restores streams, logs and journals from `.orch/`.

`orch serve` also prints one concise timestamped lifecycle line per significant stream event to
stderr, e.g. ``stream `dev` started: pi rpc pid 1234``, ``stream `dev` working``,
``stream `dev` idle``, ``stream `dev` sleeping``, ``stream `dev` waiting for permission ...``,
``stream `dev` crashed``, or ``stream `dev` runs $ ls``. Ordinary agent messages, tool calls,
usage updates and resource samples are not logged, so the serve terminal stays quiet but shows
what is running.

## Stream lifecycle

```mermaid
stateDiagram-v2
  [*] --> Sleeping: non-chief added or restored
  [*] --> Idle: chief added
  [*] --> Resuming: chief restored
  Resuming --> Idle: first agent event
  Sleeping --> Idle: first prompt / !command / w / start_stream
  Idle --> Working: prompt
  Working --> WaitingForPermission: permission request
  WaitingForPermission --> Working: answer accepted
  Working --> Idle: turn ended
  Idle --> Sleeping: z / stop_stream / 30 min idle (non-chief)
  Sleeping --> Sleeping: new session resets log/usage/token
  Working --> Crashed: process exits
  Idle --> Crashed: process exits
  Crashed --> Idle: restart
```

The chief stream always runs. Every other stream sleeps without an agent process until its first
prompt or `!command`, a manual wake (`w` / `/wake` / `start_stream`), and falls back to sleeping
after 30 minutes idle (non-chief only), keeping its resume token so the next wake resumes the
session. Sleeping rows are dim gray in the TUI and show no CPU/RAM sample.

## CLI

```sh
orch status                              # stream cards: key, status, model, thinking level, label, workdir
orch prompt <stream> <text>              # send a prompt and print its events until turn end
orch steer <stream> <text>               # send a steering message to the running turn
orch abort <stream>                      # abort the running turn
orch reload                              # reload orch.json live in the running supervisor
orch permissions                         # open permission requests across all streams
orch answer <stream> <id> <choice>       # answer one request
orch new-session <stream>                # start a fresh session (like pi /new): reset context/log/usage
orch models <stream>                     # providers and models the backend reports
orch model <stream> <model> [--provider <name>]  # switch a stream's model profile
orch thinking <stream> <level>           # set a stream's thinking level (off/minimal/low/medium/high/xhigh/max)
orch mcp [--socket <path>] [--actor <name>]      # MCP stdio server for the chief agent
orch mcp --assistant --chief <key> [--socket <path>] [--actor <name>]   # send_to_chief only for the assistant
orch tui [--system-colors] [--notify] [--socket <path>]   # terminal console
orch man [--print]                       # manual page via man -l, or raw roff with --print
orch help
```

Model switches are refused with the backend's reason and leave the old model in place. Thinking
level changes are sent to the stream's backend, which may clamp or refuse a level its model does
not support; `set_thinking_level` errors are shown instead of silently changing the card. Orch does
not edit pi settings, so a local model whose provider only exposes one level needs
`modelThinkingLevels` in pi's settings if you want to pick among more.

## The console at a glance

```text
┌─ connected · 2 working · 1 waiting · chief idle · focus: streams (Tab switches) · q quit ───┐
│ * Streams──────────────────┐┌ Stream `stream/core` — transcript ──────────────────────────┐ │
│ > dev (development) · idle ││ agent: Задача T22 выполнена и закрыта.                      │ │
│   stream/agent · sleeping  ││ 🔧 bash: cargo test                                         │ │
│   stream/catalog · sleeping││ 🔧 bash ok: 42 passed                                       │ │
│   ──────────────────────── ││ — turn ended —                                              │ │
│   🧠 assistant · idle      ││ image: /tmp/shot.png                                        │ │
│   🤖 chief · ⠋ working     ││                                                             │ │
└────────────────────────────┘└─────────────────────────────────────────────────────────────┘ │
┌ Permissions (0)────────────────────────────────────────────────────────────────────────────┐
│ no open permission requests                                                                │
└────────────────────────────────────────────────────────────────────────────┘
Tab focus · j/k move/scroll · [ / ] stream attention · Space chief toggle · i prompt · x abort · w wake · z sleep · m models · t thinking · …
stream stream/core (stream/core) · ⠋ working · model opencode-go-2/deepseek-v4.1-flash · thinking high · /work/…
↑268k ↓305k R71M CH100.0% $0.435 55.9%/1.0M (auto) · CPU 12.5% · RAM 128M
```

The chief stream shows a robot icon 🤖 to the left of its name in its row and at the left of its
transcript title; its row is a single compact line with only the icon, name and status (no label
or detail line), and messages from the chief use the robot icon instead of the `agent:` prefix
and stand out as a green-framed block with its own highlighted background and bright bold text
across wrapped rows.
The assistant stream is pinned directly above the chief with a brain icon 🧠 (also in its transcript
title and prompt target) and stays selectable by normal navigation, but `Space` still toggles only
between the chief and the last ordinary stream, never landing on the assistant. Working streams animate a braille spinner (⠋⠙⠹…) before `working` like pi's
working indicator, so you can see an agent is thinking; sleeping streams are dim gray, working is
bright yellow, waiting for permission bright red, crashed bright magenta, resuming bright cyan and
idle bright green. Long transcript lines wrap;
the input box grows with multi-line prompts and the model and thinking-level pickers have a search
field. The permissions inbox grows with the number of open requests up to a cap of eight content
rows and ends with a `+N more` row when requests overflow; on terminals narrower than 80 columns
the board becomes a single-pane layout reachable with `Tab`, and `o` zooms the focused pane to the
full body.

## TUI keys

- `orch tui` uses an explicit truecolor RGB palette by default; pass `--system-colors` to follow the
  terminal theme's own ANSI colors instead. Pass `--notify` to ring the terminal bell when a stream
  starts waiting for permission or crashes. If no supervisor answers on the socket, `orch tui`
  launches `orch serve --socket <path>` as a detached background process (stdin closed, output
  appended to `serve.log` beside the socket), waits for it and shows a banner notice with its pid
  (`press p to open the Supervisor panel`); an existing supervisor is attached to and never owned
  or killed, so killing or restarting the TUI leaves the supervisor and its streams alive and the
  next TUI reconnects to them.
- The footer under the panes shows only the keys for the focused pane and the active mode (and
  fits the terminal width instead of clipping); connection and permission notices stay in the
  banner above. Press `?` (or run `/help`) for a full-screen keyboard help overlay grouped by
  pane and mode — `Esc`, `?` or `q` closes it, `j`/`k` and `PgUp`/`PgDn` scroll it.
- `Tab` — cycle focus: streams / log / tasks (when shown) / permissions; `h` / `l` move to the
  previous / next pane. The focused pane has a bright yellow bold border and a `* ` title marker
  (`* Streams`, `* Stream ... — transcript`, `* Tasks`, `* Permissions (N)`). On terminals
  narrower than 80 columns the console switches to a single-pane layout that shows only the
  focused pane while `Tab` reaches every visible pane. `o` toggles zoom: the focused pane (for
  example the transcript or the task sidebar) fills the whole body and the other panes are hidden
  until `o` restores them (so zoom is not confused with `z` sleep). `Shift +` / `Shift -` (or
  `+` / `-`) resize the focused side pane in the split layout: the streams pane when streams or
  the transcript is focused (2% steps, clamped to 15-70%, default 32% without the task sidebar and
  38% with it), or the task sidebar when it is focused (2-column steps, clamped to 10-60 columns,
  keeping the narrow/expanded defaults until resized).
- `j` / `k` — move in the focused list, or scroll the log by a line; a count prefix repeats the
  motion (`5j`, `3k`) while no permission request is waiting (digits answer options when one is
  open). `gg` / `G` jump to the first/last stream, permission or transcript edge; `N G` jumps to
  the N-th item or event. `Ctrl+U` / `Ctrl+D` move half a page. Named groups render as navigable
  header rows in first-seen order (`▾ group (N)` / `▸ group (N)`) with aggregated permission,
  waiting/crashed and unread badges; ungrouped streams stay plain rows and the chief stays pinned
  at the bottom. Move onto a header and press `Enter` to collapse or expand its members; collapsing
  hides them and keeps the highlight on the header while the transcript stays on the last selected
  stream. `[` / `]` attention jumps expand a collapsed target group before selecting its member. In the transcript, `J` / `K` move
  a highlighted message cursor between logged events and `G` returns to the tail; the transcript
  only follows new events while at the bottom, keeps the scrolled rows anchored otherwise and
  shows `↓ N new line(s) below` in the title. `Enter` on the cursor expands or collapses a long
  tool result or command-output block. Normal `j`/`k` scrolling stays as fast as before; pressing
  `s` enters an explicit modal vim-like log cursor mode described below
- `/` in normal mode opens transcript search (outside the prompt input): type the query, `Enter`
  finds the next matching message from the cursor and wraps around, `Ctrl+N` / `Ctrl+P` repeat
  next / previous match, `Esc` cancels and a missing match is named
- `y` — yank the message at the transcript cursor, and `Y` the selected stream's last agent
  reply, as their original contiguous text (no transcript prefix or TUI wrapping, source newlines
  kept) to the clipboard through OSC 52, falling back to a system clipboard helper (`wl-copy`,
  `xclip`, `xsel`, `pbcopy`) when available; a notice names the copied stream and message. In the
  log cursor mode `y` copies the visual selection, or the current rendered transcript line when
  nothing is selected. Text is capped at 1,000,000 characters
- `[` / `]` — jump to the previous / next stream that needs the owner (a waiting permission, a
  crash or unread events), wrapping around the board and loading its transcript; Russian `х`/`ъ`
  work too
- `Space` — toggle between the chief stream and the last other stream selected before jumping
  to the chief, loading the selected transcript (the assistant is never a Space target)
- `T` (or `/tasks [narrow|expanded|hidden]`) — control the chief's read-only task sidebar on the
  right: the normal narrow side shows each task's id and a colored status glyph (`○` queued,
  `▶` active, `✓` done, `×` cancelled; cyan, yellow, green and red), `T` cycles to the wide expanded side with task
  titles and stream group headers with counts, then hides it, and `/tasks` accepts an explicit
  mode. Long lists scroll when the sidebar is focused (`j`/`k`, `PgUp`/`PgDn`, `gg`/`G`); the
  console never adds, moves or marks tasks — only the chief changes them through its MCP tools
- `i` or `Enter` — prompt input: the box wraps and grows with multi-line text and has a real
  cursor, and its prompt line names the target stream (`to dev`, or `to 🤖 chief` for the chief).
  Each stream keeps its own draft, cursor and prompt history with a merged global history
  fallback; switching streams restores that stream's draft and a reconnect keeps it too. `Enter`
  sends, `Ctrl+J` (or a trailing `\` before `Enter`) inserts a newline on every terminal, and
  `Shift+Enter` / `Alt+Enter` insert a newline where the terminal supports the kitty keyboard
  protocol (orch enables it automatically when available); `Ctrl+S` steers, `Esc` leaves the
  input and keeps the draft for that stream.
  Edit with arrows/`Home`/`End` (or
  `Ctrl+A`/`Ctrl+E`/`Ctrl+B`/`Ctrl+F`), `Backspace`/`Delete`, `Ctrl+W` / `Alt+D` for words,
  `Ctrl+U`/`Ctrl+K` for lines and `Ctrl+Y` to yank; `Up`/`Down` move lines and browse prompt
  history, `Ctrl+C` clears then quits, `Ctrl+D` exits an empty editor. When the selected stream is
  busy, `Enter` queues the prompt until the turn ends and the banner says so; `Ctrl+S` delivers a
  message to the running turn and `x` aborts it
- `!command` in the prompt input runs a terminal command in the selected stream's workdir
  through its agent backend and streams the output into the transcript as a distinct block framed
  by green rules, with the command's ANSI colors rendered in the terminal palette; the command and
  its output are never sent to the agent's context (`!!command` is accepted as an alias). Leading
  `!` switches the input hint into bash mode; the command is scoped to the input target stream and
  follows that stream's draft
- `/` in the prompt input opens the command menu: type to filter, `Tab` completes the selected
  command with a space, `Up`/`Down` choose, `Enter` runs it, `Esc` closes the menu before leaving
  the input (the draft stays for that stream). Built-in commands: `/model [provider/model]` (open the picker or switch the selected
  stream), `/thinking [level]` (open the level picker or set the selected stream's level),
  `/group [name]` (assign the selected stream to a collapsible group, or clear it with no name),
  `/tasks [narrow|expanded|hidden]` (cycle or set the chief's task sidebar),
  `/new`, `/abort`, `/wake`, `/sleep`, `/select`, `/zoom`, `/refresh`, `/reasoning` (opens the live
  reasoning overlay), `/access` (shows/edits the chief's effective access policy and permission
  rules), `/stop-supervisor` (stop the supervisor after confirmation), `/help` (opens the keyboard
  help overlay), `/quit`; unknown `/text` is sent to the agent as a prompt
- `v` — open a scrollable live reasoning overlay for the selected stream (`j`/`k`, `PgUp`/`PgDn`,
  `g`/`G` scroll; `Esc`/`v`/`q` closes). While a stream is working its card shows a compact
  `thinking: <last line>` indicator. The bounded latest-reasoning buffer comes from the backend's
  thinking deltas and final thinking blocks, is never written to the journal or snapshots, is
  marked finished at turn end and cleared by a new session
- `/access` (and in the slash menu) opens the Chief access overlay: policy mode `ask` or `auto`
  with a one-line consequence, the chief stream and config file path, guidance rules from
  `chief.permission_rules`, and grouped path/command allow/deny rules with `[built-in]` or
  `[orch.json]` source badges, marking any allow shadowed by a same-pattern deny. The backend's
  built-in chief defaults are reported through the supervisor's `chief_access` query; `j`/`k`,
  `PgUp`/`PgDn`, `g`/`G` scroll and `Esc`/`q` closes. In the overlay, `p` toggles `ask`/`auto`
  after a confirmation that names the consequence, `a` adds and `x` removes an override rule
  through a type (path/command) → action (allow/deny) → pattern wizard with glob syntax hints,
  and `r` resets all `orch.json` overrides after confirmation. Edits are validated and saved
  atomically to `orch.json`, applied live (the next chief launch gets the new policy/rules and
  the server tool gets the new policy), journaled with the actor, and refused with a readable
  sentence while the chief is busy; dirty and error state stay inline, a rejected pattern keeps
  the draft, and `Esc` cancels a wizard or confirmation back to the overlay
- `x` — abort the selected stream's turn
- `w` — wake/start the selected sleeping stream's agent process; `z` — stop an idle selected
  stream's process after a confirmation popup (`y`/`Enter` confirms, `Esc` cancels; the popup warns
  about a busy stream, which the supervisor refuses to stop until you abort its turn; the chief
  stream always runs and cannot be stopped)
- `m` — open model picker with live search: type to filter `provider/model` by tokens,
  `Backspace` edits the query and `Ctrl+U` clears it; `↑`/`↓`/`Ctrl+N`/`Ctrl+P`, `PgUp`/`PgDn`,
  `Ctrl+D` and `Home`/`End` move over the filtered list (the title shows the query and cursor
  position), `Enter` switches, `Esc` cancels
- `t` — open the thinking-level picker beside the model picker with the same search and
  navigation keys; it lists `off`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max` (plus an
  unknown current level if the backend reported one), marks the current level, and `Enter` sends
  `set_thinking_level` for the stream
- `n` — start a fresh session for the selected stream (asks `y`/`Enter` to confirm): resets its
  context, usage and transcript and archives the old log, like `orch new-session <stream>`
- `a` / `f` / `d` — answer the open permission request allow-once / allow-for-stream / deny;
  while a permission request is open in normal mode the popup is shown and these keys work
  without switching pane focus
- `1`..`9` — answer with the numbered offered option while the permission popup is shown
- Deny (`d`, deny options) and remember-for-session choices (`f`, session/always/stream options)
  ask for `y`/`Enter` confirmation first; `Esc` or any other key cancels and leaves the request
  open
- `PgUp` / `PgDn` — scroll the open permission popup's question and detail text while a
  request is waiting (the options stay pinned below); otherwise scroll the log
- `s` (or `/select`) — enter/leave modal log cursor mode: it releases terminal mouse capture so
  dragging over the log still selects text with your terminal shortcut, and puts a visible cursor
  over the rendered transcript so normal fast scrolling is untouched until you opt in. In cursor
  mode move with `h`/`j`/`k`/`l` or arrows, `w`/`b`/`e`, `0`/`^`/`$`, `gg`/`G`, counts and
  `PgUp`/`PgDn` or `Ctrl+U`/`Ctrl+D`; press `v` for a characterwise or `V` for a linewise visual
  selection, `o` to swap the selection ends, and `y` to copy the selection (or the current line)
  through the same clipboard path. `Esc` cancels visual selection first and a second `Esc` (or
  `s`) returns to ordinary navigation and image clicks
- `p` (or `/supervisor`) — open the Supervisor panel: connection state, socket path, owned PID or
  `attached`, the tail of `serve.log`, and the actions `r` reload the config live, `R` restart the
  supervisor (asks for `y`/`Enter` confirmation and warns that active turns are interrupted; the
  old supervisor shuts down over the socket, a new detached one starts and the console reconnects),
  `S` stop the supervisor after a confirmation that warns active streams are interrupted and no
  supervisor stays in the background, and `p`/`Esc` close the panel. `/stop-supervisor` opens the
  same stop confirmation from the prompt input; on confirm the socket shuts down, the panel closes
  and a stopped banner names how to start a fresh supervisor (`p` then `R`) or quit. Closing the
  console never stops the supervisor by itself — stop it explicitly when you want no background
  process left
- `r` — refresh, `q` — quit
- Letter shortcuts (`j`/`k`, `h`/`l`, `gg`/`G`, `J`/`K`, `y`/`Y`, `v`/`V`/`o`, `/`,
  `Ctrl+N`/`Ctrl+P`, `i`, `m`, `t`, `n`, `x`, `w`, `z`, `s`, `r`, `q`, permission answers and the
  picker/confirmation keys, including `T` for the task sidebar) accept both Latin and Russian
  ЙЦУКЕН keys on the same physical keys;
  the prompt editor still inserts Cyrillic text as typed

Agent replies are rendered as a Markdown subset in the transcript: headings, bold/italic,
inline code, links, bullet and numbered lists, task checkboxes, blockquotes, horizontal rules,
fenced code blocks with a labeled background frame (fence length is respected, and a fence
labelled `markdown` or `md` renders recursively as Markdown so chat answers wrapped in a Markdown
fence appear formatted), and pipe tables with aligned box borders fitted to the pane width. The stream prefix stays on the first line, raw message text is kept for
yank, and malformed Markdown or too-narrow tables fall back to readable text. The transcript wraps
long agent messages, tool results, prompts and command output to the pane width, so nothing is cut
off at the right edge; scrolling counts the wrapped rows and clamps to the real overflow so short
logs keep their bottom lines when the pane grows. When you scroll away from
the bottom the visible rows stay anchored while new events arrive, and the transcript title shows
`↓ N new line(s) below`; the bottom keeps following new events and `G` returns there.
Long tool results and command-output blocks start collapsed as a summary row with their line
count, and `Enter` on the selected message expands or collapses that block while keeping the
message cursor, yank and image hitboxes aligned. Prompts and steering messages sent to a stream
are logged with the stream and survive a restart; the person's own messages are rendered as a
framed, highlighted block without a redundant sender prefix, while prompts from the chief or the
supervisor carry that sender's name. Thinking-level changes reported
by the backend or made from the console are logged in the transcript as
`— thinking level: <level> —`.

Stream groups on the left render navigable named headers in first-seen order with member counts
and aggregated attention/unread badges; `/group <name>` assigns the selected stream to a group and
`/group` clears it (saved in `orch.json` and applied live), `Enter` on a header folds or unfolds its
rows, and ungrouped streams and the pinned chief remain distinct. Ordinary stream cards show key, label, status, a
compact `thinking: <last line>` indicator while
working when the backend streams reasoning, thinking level (when the backend reports one),
unread and attention badges and last activity without repeating the provider/model: a stream waiting
for permission or crashed shows `! N perm` or `! crashed`, and events that arrived on another stream
since it was last viewed show `● N`. The header summarizes the board (`2 working · 1 waiting ·
chief idle`, adding crashed and unread counts when present); the assistant and `chief` stream
rows form a pinned bottom block under a horizontal divider (assistant above the single-line chief
row), while the other streams form a scrolling list above it
that keeps the selected card in view (and `Space` toggles between the chief and the last other
stream selected before it), and `started:` lines use
their own blue color in the transcript; the selected stream's provider/model, thinking level and
workdir appear in the bottom info line, and the line below it shows its usage metrics like pi's
footer:
`↑268k ↓305k R71M CH100.0% $0.435 55.9%/1.0M (auto)` (input tokens, output tokens, cache read,
cache write `W`, latest cache-hit rate, cost, context used/window and auto-compaction); when the
backend reports its agent process id (pi does), the metrics line also shows the sampled process
memory and CPU, e.g. `CPU 12.5% · RAM 128M`. The sample covers the agent process and its child
processes and updates about once a second on Linux `/proc` (it is omitted where `/proc` is not
available). `orch status` appends the same `CPU … RAM …` figures.
Statuses and cards use explicit truecolor RGB colors (working bright yellow, waiting bright red,
idle/finished bright green, crashed bright magenta, resuming bright cyan, sleeping dim gray) so the palette stays
vivid regardless of the terminal's ANSI color0-15 theme. Transcript prefixes each have their own
bright color — `agent:` green (the chief's own messages use the 🤖 icon instead),
`🔧 <name>:` cyan, `🔧 <name> ok:` gold, `🔧 <name> error:` red, `permission <id>:` orange, `failed:`
red, `exited` magenta, `started:` dim — with the rest of the line in light text. The person's own
prompts stand out as a highlighted block framed by a cyan rule above and below, with a distinct
background and bright bold text across every wrapped row, and they render the same Markdown
subset (headings, lists, inline code, code blocks, tables) inside that block; the chief's messages
use the same treatment with green rules and their own background and Markdown rendering; the
permission inbox and model picker are color-coded too. Whenever a permission request is open in normal mode a centered `Permission Required` popup
appears over the console regardless of which pane has focus, and the request also stays visible
as `! N perm` badges in the header, yellow banner and stream cards. The popup shows the stream and
request id in its title and splits into two parts: a scrollable text pane with the wrapped
question and multiline detail (`PgUp`/`PgDn` scroll it) and a fixed bottom pane with the numbered
options (`[1] ...`, `[2] ...`) and the answer keys (`a` allow once, `f` for the session, `d` deny,
`1..9` any offered option); options never scroll out of view when the detail is long, and the
answer keys work without first focusing the permissions pane. Deny and remember-for-session
answers open a
`Confirm permission answer` popup and require `y`/`Enter`; after an answer the transcript logs
`owner: permission <id> answered: <choice>` (or `chief (auto): ...`) and the inbox shows the last
answer and its actor. When an agent reads an image, the transcript shows a highlighted `image: <absolute path>` line
(the raw image bytes stay out of the log); clicking that path opens it with `xdg-open` (or `open`
on macOS). A red banner says `supervisor unavailable — reconnecting…` while `orch serve` is
absent and disappears when the console reconnects and reloads the board.

## Chief agent over MCP

The chief is the stream named by `"chief"` in `orch.json` (normally the `chief` stream created by
`orch init` or added by `orch serve`). The config can carry its role settings and project policy:

```json
"chief": {
  "stream": "chief",
  "permission_policy": "ask",
  "permission_rules": ["never read ~/.ssh or .env files"],
  "instructions": "The main stream is dev; after core/render finish, ask dev to merge and close the task."
}
```

A `chief` object may name the default `chief` stream even when `streams` has no `chief` row
(`orch serve` creates `.orch/chief` for it automatically); any other missing chief stream key is
refused. `permission_policy` is `ask` by default (the chief may not answer permissions itself and must
`notify_owner`) or `auto` (the chief answers following its generic safety rules plus
`permission_rules`). `orch tui`'s `/access` overlay shows the active policy, guidance rules,
effective path/command rules with `[built-in]`/`[orch.json]` sources, shadowed allows and the
config file path, and can edit the policy and overrides (saved atomically to `orch.json`, applied
live and journaled under the actor; refused while the chief is busy). `instructions` is
project-specific text added to the chief's system prompt;
the generic role/tool description is injected automatically through the backend's
`--append-system-prompt`. On a `pi` backend the supervisor writes/updates the `orch` entry in
the chief workdir's own project MCP config (`<workdir>/.pi/mcp.json`), preserving other servers
there, and removes any legacy shared `orch` entry from `~/.pi/agent/mcp.json` while preserving the
rest of that file; ordinary streams get `--exclude-tools mcp__orch__*` and never see the chief's
entry. Project MCP configs are owner-only and private to their workdir, so launching the
assistant cannot overwrite the chief's tools. The backend also writes/updates the chief workdir's
pi permission config (`<workdir>/.pi/extensions/pi-permission-system/config.json`) and launches
the chief with `--approve`: the chief gets broad built-in permissions for every project
(path/write/edit/bash and external directories allowed) while critical paths and commands stay
denied (`~/.ssh`, `.env`, keys, credentials, `sudo`, `rm -rf /` or `~`, `git push --force`,
`git reset --hard`), and the `orch` MCP server is allowed. Other permission rules and fields are
preserved, and ordinary streams are untouched.

Project overrides can extend those defaults under `chief.permission` (deny wins on a collision):

```json
"chief": {
  "permission": {
    "allow": { "paths": ["/var/tmp/*"], "commands": ["cargo *"] },
    "deny": { "paths": ["**/custom-secret/**"], "commands": ["curl *"] }
  }
}
```

`paths` apply to file reads, writes, edits and external-directory access; `commands` are bash
patterns. The overrides are carried by the backend launch and apply live on reload.

### Assistant stream

The assistant is a scratch stream for discussing ideas and running examples without polluting
the chief's orchestration context. `orch serve` adds `"assistant": { "stream": "assistant" }` in
memory when the config has no assistant row (and the default stream's workdir is
`.orch/assistant`, with `tmp/` inside it as the scratch directory); the root `assistant` key may
also be a stream key string or an object naming an existing stream, with unknown fields refused.

Its role prompt tells it to read the project without modifying it, create and run example files
only under `<workdir>/tmp`, and know nothing about other streams. On a pi backend the assistant
workdir's permission config allows reading the project and running examples, denies `write` and
`edit` outside the assistant workdir, and keeps the critical secret and destructive-command
denies. Its restricted MCP server is written only into the assistant workdir's own
`<workdir>/.pi/mcp.json` (never the chief's config) and exposes only one tool:

```sh
orch mcp --assistant --chief chief --socket .orch/orch.sock --actor assistant
```

`send_to_chief` requires `confirmed: true`, sends a prompt to the chief stream through the same
supervisor command as the person, and is journaled under `assistant`. Assistant turns, permission
requests and crashes do not wake the chief; the chief itself can still see the assistant as an
ordinary stream.

### Permissions and chief wake flow

```mermaid
sequenceDiagram
  participant A as Agent stream
  participant S as Supervisor
  participant T as orch tui / CLI
  participant C as Chief via orch mcp
  A->>S: Permission request {id, title, options}
  S->>T: inbox entry + status waiting
  opt chief policy ask
    S->>C: coalesced wake prompt
    C->>T: notify_owner(question)
  end
  alt person answers
    T->>S: answer_permission(stream, id, choice)
  else chief answers (policy auto, confirmed)
    C->>S: answer_permission(stream, id, choice)
  end
  S->>S: validate choice + append journal.jsonl
  S->>A: answer (turn continues)
```

For any other MCP client:

```sh
orch mcp --socket .orch/orch.sock --actor chief-agent [--permission-policy ask|auto]
```

Tools: `list_streams`, `list_permissions`, `get_stream_status`, `get_stream_log`,
`get_last_message`, `list_tasks`, `add_task`, `update_task`, `remove_task`, `notify_owner`,
`new_session`, `send_prompt`, `start_stream`, `stop_stream`, `answer_permission` and
`shutdown_host` (the mutations require `"confirmed": true`; with policy `ask`,
`answer_permission` is refused). `list_tasks` is read-only; `add_task`, `update_task` and
`remove_task` maintain the chief's one ordered task list: the id is an arbitrary short label the
chief chooses (for example `U234`, `I32` or `ADR`), the order is top to bottom, a task carries a
short title, an optional stream key grouping it under that stream's header in the console, and a
status of `queued`, `active`, `done` or `cancelled`; the chief prompt asks for titles in the
owner's language and for marking a task active while its stream works on it. Position changes move a task to a zero-based index;
the list is persisted in `.orch/tasks.json`, each change is journaled under the chief actor, and
the console shows it read-only in the task sidebar. `start_stream`/`stop_stream` wake or park a stream process
and are journaled under the chief actor. `shutdown_host` journals the actor and powers the host
off with `systemctl poweroff`, falling back to `shutdown -h now`; the chief is instructed to call
it only when the owner's instructions ask for automatic power-off, every other stream is idle
with no open permissions and the project's tasks are complete.
The chief does not poll: the supervisor sends it a short `[supervisor]` prompt when another stream
(not the assistant) finishes its turn and settles idle, asks for a permission or crashes; the chief reads that stream
with `get_stream_status`/`get_stream_log`/`get_last_message` and answers or acts, or ends its turn
when nothing needs attention, so it spends no tokens while no stream needs it. The chief is told
to end its turn after `send_prompt` instead of polling the streams it prompted. Wake events that
arrive while the chief is busy are merged into one prompt delivered when its turn ends and are
journaled under `supervisor`. `notify_owner` shows a bold `NOTICE from chief-agent: ...` banner in
the TUI (and rings the bell) and is journaled. `new_session` (confirmed) starts a fresh session in an idle stream like pi
`/new`: the agent's context is reset, usage and the transcript ring are cleared, the old log is
archived and the resume token is replaced, while the stream config and the journal stay. Every
chief action is journaled with its actor.

## Manual page

`orch man` displays the embedded manual page through `man -l`; `orch man --print` prints the raw
roff text when `man` is unavailable. The same page lives in `man/man1/orch.1`:

```sh
MANPATH=./man man orch
# or install it for your user:
install -Dm644 man/man1/orch.1 ~/.local/share/man/man1/orch.1
man orch
```

## Runtime files

Under `<config dir>/.orch/`:

- `orch.sock` — supervisor Unix socket
- `streams/<key>.json` — config snapshot, status, exit code, session reference, order
- `logs/<key>.jsonl` — append-only event log
- `tasks.json` — the chief's ordered task list (id, title, optional stream group, status)
- `journal.jsonl` — permission decisions, task changes and non-person actions

On restart the chief stream is restored as `resuming` until its first agent event and relaunches
through its resume token when the backend supports it (pi receives `--session-id <saved id>`);
non-chief streams are restored as `sleeping` without a process and wake on their first prompt or
manual start, resuming their saved session when supported. A stream whose workdir no longer exists
becomes `crashed` with a named error when it tries to start (the chief on restore), while other
streams keep working; a fresh config row with a missing workdir is likewise added `crashed` at
startup with a log line naming the stream and path instead of aborting `serve`.
