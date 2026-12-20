# Orch — an agent orchestrator

A local console over several coding agents working in parallel, each in its own working directory
(usually a git worktree), with its own agent process and model. It works with any project and knows
none of them: a stream is a config row, and everything else comes from the agent's own events.
`pi` is the first backend, not the definition of the tool.

Status lives in `plan/STATUS.md`; the owner's brief is `BRIEF.md`; the design is `PROJECT.md`; the
rules are `AGENTS.md`.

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
chief tools. Pass `--no-chief` to skip that row.

To skip git entirely, pass workdirs by hand:

```sh
orch init --workdir dev=/path/to/main --workdir feature-x=/path/to/worktree \
  --provider opencode-go-2 --model deepseek-v4.1-flash
```

Without `key=`, the stream key comes from the directory name. Other flags: `--backend <name>`
(default `pi`), `--config <path>` (default `orch.json`), `--no-chief`, `--force` to overwrite an
existing config. The config is local to the project (`orch.json` in the root); `.orch/` holds
generated runtime files and is gitignored.

## Run

Terminal 1:

```sh
./target/release/orch serve --config orch.json
```

The socket defaults to `<config dir>/.orch/orch.sock`. CLI and TUI clients look for
`.orch/orch.sock` in the current directory unless `--socket <path>` is passed.

If an older `orch.json` has no chief stream, `orch serve` adds a default `chief` stream in memory
(`.orch/chief`, using the first stream's backend/model) without editing the file. When the `pi`
backend launches the chief stream it adds/updates the `orch` entry in pi's
`~/.pi/agent/mcp.json` automatically (preserving other servers) and excludes the
`mcp__orch__*` tools from ordinary streams.

The chief stream always runs. Every other stream starts **sleeping** (`status: sleeping`): no
agent process is launched until the first prompt or terminal command, a manual wake, or a chief
start command; sleeping streams render in a dim gray in the TUI. A sleeping stream's next prompt
or command starts its process and resumes its saved session when the backend supports it; an
idle non-chief stream stops its process after 30 minutes (configurable in
`SupervisorConfig::stream_idle_sleep`) and falls back to sleeping with its resume token kept.

Terminal 2 (from the same directory):

```sh
orch status
orch tui
```

Closing `orch tui` never stops agents; closing `orch serve` shuts the sessions down and a later
`orch serve` restores streams, logs and journals from `.orch/`.

`orch serve` also prints one concise timestamped lifecycle line per significant stream event to
stderr, e.g. `stream \`dev\` started: pi rpc pid 1234`, `stream \`dev\` working`,
`stream \`dev\` idle`, `stream \`dev\` sleeping`, `stream \`dev\` waiting for permission ...`,
`stream \`dev\` crashed`, or `stream \`dev\` runs $ ls`. Ordinary agent messages, tool calls, usage updates and resource
samples are not logged, so the serve terminal stays quiet but shows what is running.

## CLI

```sh
orch status                              # stream cards: key, status, model, label, workdir
orch prompt <stream> <text>              # send a prompt and print its events until turn end
orch permissions                         # open permission requests across all streams
orch answer <stream> <id> <choice>       # answer one request
orch new-session <stream>                # start a fresh session (like pi /new): reset context/log/usage
orch models <stream>                     # providers and models the backend reports
orch model <stream> <model> [--provider <name>]  # switch a stream's model profile
orch mcp [--socket <path>] [--actor <name>]      # MCP stdio server for the chief agent
orch tui [--socket <path>]               # terminal console
orch man [--print]                       # manual page via man -l, or raw roff with --print
orch help
```

Model switches are refused with the backend's reason and leave the old model in place.

## TUI keys

- `orch tui` uses an explicit truecolor RGB palette by default; pass `--system-colors` to follow the
  terminal theme's own ANSI colors instead.
- `Tab` — cycle focus: streams / log / permissions; the focused pane has a bright yellow bold
  border and a `* ` title marker (`* Streams`, `* Stream ... — transcript`, `* Permissions (N)`)
- `j` / `k` — move in the focused list, or scroll the log
- `i` or `Enter` — prompt input: the box wraps and grows with multi-line text and has a real
  cursor. `Enter` sends, `Shift+Enter` / `Alt+Enter` / `Ctrl+J` (or a trailing `\` before `Enter`)
  inserts a newline, `Ctrl+S` steers, `Esc` cancels. Edit with arrows/`Home`/`End` (or
  `Ctrl+A`/`Ctrl+E`/`Ctrl+B`/`Ctrl+F`), `Backspace`/`Delete`, `Ctrl+W` / `Alt+D` for words,
  `Ctrl+U`/`Ctrl+K` for lines and `Ctrl+Y` to yank; `Up`/`Down` move lines and browse prompt
  history, `Ctrl+C` clears then quits, `Ctrl+D` exits an empty editor. When the selected stream is
  busy, `Enter` queues the prompt until the turn ends and the banner says so; `Ctrl+S` delivers a
  message to the running turn and `x` aborts it
- `!command` in the prompt input runs a terminal command in the selected stream's workdir
  through its agent backend, streams the output into the transcript and adds it to the model
  context for the next prompt like pi; `!!command` runs it without putting the output in the
  model context. Leading `!` switches the input hint into bash mode
- `/` in the prompt input opens the command menu: type to filter, `Tab` completes the selected
  command with a space, `Up`/`Down` choose, `Enter` runs it, `Esc` closes the menu before leaving
  the input. Built-in commands: `/model [provider/model]` (open the picker or switch the selected
  stream), `/new`, `/abort`, `/wake`, `/sleep`, `/select`, `/refresh`, `/help`, `/quit`; unknown
  `/text` is sent to the agent as a prompt
- `x` — abort the selected stream's turn
- `w` — wake/start the selected sleeping stream's agent process; `z` — stop an idle selected
  stream's process (the chief stream always runs and cannot be stopped; a busy stream must be
  aborted first)
- `m` — open model picker with live search: type to filter `provider/model` by tokens,
  `Backspace` edits the query and `Ctrl+U` clears it; `↑`/`↓`, `PgUp`/`PgDn` and
  `Home`/`End` move over the filtered list (the title shows the query and cursor position),
  `Enter` switches, `Esc` cancels
- `n` — start a fresh session for the selected stream (asks `y`/`Enter` to confirm): resets its
  context, usage and transcript and archives the old log, like `orch new-session <stream>`
- `a` / `f` / `d` — answer selected request allow-once / allow-for-stream / deny
- `1`..`9` — answer with the numbered offered option
- `s` — toggle select/copy mode: releases terminal mouse capture so dragging over the log selects
  text and your terminal's copy shortcut works; press `s` again to restore image-path clicks
- `r` — refresh, `q` — quit
- Letter shortcuts (`j`/`k`, `i`, `m`, `n`, `x`, `w`, `z`, `s`, `r`, `q`, permission answers and the
  picker/confirmation keys) accept both Latin and Russian ЙЦУКЕН keys on the same physical keys;
  the prompt editor still inserts Cyrillic text as typed

The transcript wraps long agent messages, tool results and command output to the pane width, so
nothing is cut off at the right edge; scrolling counts the wrapped rows.

Stream cards on the left show key, label, status and last activity without repeating the
provider/model; a horizontal divider separates the `chief` stream from the worker streams, and
`started:` lines use their own blue color in the transcript; the selected stream's provider/model and workdir appear in the bottom info line,
and the line below it shows its usage metrics like pi's footer:
`↑268k ↓305k R71M CH100.0% $0.435 55.9%/1.0M (auto)` (input tokens, output tokens, cache read,
cache write `W`, latest cache-hit rate, cost, context used/window and auto-compaction); when the
backend reports its agent process id (pi does), the metrics line also shows the sampled process
memory and CPU, e.g. `CPU 12.5% · RAM 128M`. The sample covers the agent process and its child
processes and updates about once a second on Linux `/proc` (it is omitted where `/proc` is not
available). `orch status` appends the same `CPU … RAM …` figures.
Statuses and cards use explicit truecolor RGB colors (working bright yellow, waiting bright red,
idle/finished bright green, crashed bright magenta, resuming bright cyan, sleeping dim gray) so the palette stays
vivid regardless of the terminal's ANSI color0-15 theme. Transcript prefixes each have their own
bright color — `agent:` green, `tool call <name>:` cyan, `tool result <name> ok:` gold, `tool result
<name> error:` red, `permission <id>:` orange, `failed:` red, `exited` magenta, `started:` dim —
with the rest of the line in light text; the permission inbox and model picker are color-coded
too. When a permission request is
waiting, a centered `Permission Required` popup shows the stream, request id, full question and
multiline detail, the numbered options (`[1] ...`, `[2] ...`) and the answer keys (`a` allow once,
`f` for the session, `d` deny, `1..9` any offered option); the top banner also turns yellow with
the key hint. When an agent reads an image, the transcript shows a highlighted `image: <absolute path>` line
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
`permission_rules`). `instructions` is project-specific text added to the chief's system prompt;
the generic role/tool description is injected automatically through the backend's
`--append-system-prompt`. On a `pi` backend the supervisor writes/updates the `orch` entry in
`~/.pi/agent/mcp.json` when launching the chief stream, preserving other servers; ordinary streams
get `--exclude-tools mcp__orch__*`. It also writes/updates the chief workdir's pi permission config
(`<workdir>/.pi/extensions/pi-permission-system/config.json`) allowing the `orch` MCP server and
launches the chief with `--approve`, so the chief's own tool calls do not ask the owner once per
tool; other permission rules and fields are preserved, and ordinary streams are untouched.

For any other MCP client:

```sh
orch mcp --socket .orch/orch.sock --actor chief-agent [--permission-policy ask|auto]
```

Tools: `list_streams`, `list_permissions`, `get_stream_status`, `get_stream_log`,
`get_last_message`, `notify_owner`, `new_session`, `send_prompt`, `start_stream`, `stop_stream`
and `answer_permission` (the mutations require `"confirmed": true`; with policy `ask`,
`answer_permission` is refused). `start_stream`/`stop_stream` wake or park a stream process and
are journaled under the chief actor.
The chief does not poll: the supervisor sends it a short `[supervisor]` prompt when another stream
finishes its turn and settles idle, asks for a permission or crashes; the chief reads that stream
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
- `journal.jsonl` — permission decisions and non-person actions

On restart restored streams show `resuming` until the agent's first event; a backend that supports
resuming receives `--session-id <saved id>` (pi), others relaunch fresh. A stream whose workdir no
longer exists becomes `crashed` with a named error while other streams keep working.
