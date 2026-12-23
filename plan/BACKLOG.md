# Backlog

One entry per task, stable id in front; a long entry may wrap onto indented lines. `[ ]` open, `[~]`
in progress (exactly one, in `## Now`, matching `plan/SESSION.md`), `[x]` done and in `## Done` with
the commit that closed it.

The `files:` hint names where the work starts and is required on every unfinished task: each path
must exist, so name a directory for a file the task creates.

Order is the order of work. The first unfinished task in `## Now` is the one `STATE: task=` must
name; `## Bugs` and `## Next` are not part of that order. Phases come from the legend below;
`cargo xtask task phase` owns this list.

Phases come from the shape-base plan; `cargo xtask task phase` owns this list:
`A` — the supervisor, its stream state and its socket API
`B` — the terminal console
`C` — agent backends and model profiles
`D` — the chief agent and restart recovery
`X` — a defect in behaviour that already shipped

## Now

## Bugs

## Next
- `[ ]` **C12** Add opencode as a second backend over its ACP server
  Why: Free opencode/* models are offered only through the opencode client, so pi cannot reach
   them and a second backend is needed for icon and model-bench streams.
  Shape: Add crates/orch-backend-opencode implementing AgentBackend and AgentSession over the
   opencode ACP stdio server (initialize, session/new configOptions for models and effort,
   session/prompt, session/update events, session/request_permission, set_config_option,
   cancel, load/resume and new_session), map provider/model ids to ModelChoice, register the
   opencode backend in app/src/main.rs, pass the chief/assistant MCP tool server through ACP
   where supported and state the opencode permission-profile limits explicitly, and cover the
   wire with a fake ACP script and tests so no live model is called.
  Done: A stream with backend opencode runs through the real opencode ACP wire behind the
   backend trait, lists and switches its models and thinking effort, streams messages,
   reasoning, tools and usage, routes permission requests through the one supervisor queue,
   aborts and starts a fresh session, has documented role-permission limits, and
   tests/README/man/CHANGELOG cover it.
  `files: crates,app/src/main.rs,README.md,man/man1/orch.1,CHANGELOG.md`
- `[ ]` **A6** Run a visible, controllable batch sandbox of streams from a manifest
  Why: Running many agents against copied seed directories currently needs a hidden ad-hoc
   harness outside the supervisor, so the owner cannot see or steer the runs.
  Shape: Add a first-class sandbox batch driven by a small manifest (seed directory, prompt,
   runs with key and model, output directory): the supervisor launches each run as an ordinary
   ephemeral stream in a collapsible sandbox group with its own copied workdir, collects each
   run's outputs and metadata, keeps permissions in the shared queue, and offers confirmed
   start/stop/status commands for the owner and chief while the assistant stays a client; state
   that isolation is workdir copies plus backend permission rules, not an OS namespace.
  Done: A sandbox manifest starts a visible group of controlled streams, each run works in its
   own seed copy with its model and prompt, outputs and status are collected and the group can
   be stopped and cleaned up, and tests/README/man/CHANGELOG cover the behaviour.
  `files: crates/orch-supervisor,crates/orch-core,app/src/main.rs,README.md,man/man1/orch.1,CHANGELOG.md`

## Done
- `[x]` **D10** Shift +/- also resize the focused task sidebar
  Why: Shift + / Shift - resized only the streams pane, so the task sidebar width still could
   not be adjusted.
  Shape: Make Shift + / Shift - resize the focused side pane: the streams pane when the streams
   or transcript pane is focused, and the chief task sidebar when it is focused; keep the 2%
   streams steps (15-70%) and use 2-column task sidebar steps clamped to 10-60 columns,
   preserving the previous defaults and clamp when the terminal shrinks.
  Done: With the task sidebar focused, Shift + widens and Shift - narrows it in 2-column steps
   within bounds while the streams width stays unchanged; with streams or transcript focused
   the streams pane resizes as before; tests, README, man page and CHANGELOG cover both.
  `files: app/src/tui.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `c3d4c93`

- `[x]` **D9** Active task status with graded colors, owner-language titles and resizable streams pane
  Why: The chief task list had no in-progress status, so active work looked queued, titles were
   written in whatever language the chief chose, and the streams pane could not be resized.
  Shape: Add an active task status (queued/active/done/cancelled) across the supervisor,
   protocol, MCP tools and TUI with a distinct color and glyph, tell the chief to mark the
   active task while its stream works and write titles in the owner's language, and let Shift
   +/- resize the streams pane in the split layout while keeping the defaults; document the
   keys and statuses.
  Done: The chief can mark a task active and the console shows queued, active, done and
   cancelled with graded colors and glyphs; the chief prompt asks for titles in the owner's
   language and truthful active marking; Shift +/- widen and narrow the streams pane with
   clamped bounds; tests, README, man page and CHANGELOG cover it.
  `files: crates/orch-supervisor,crates/orch-mcp,app/src/tui.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `5f9bd94`

- `[x]` **B40** Stop the supervisor from the console with a confirmed command
  Why: The Supervisor panel can reload and restart the supervisor, but there is no way to stop
   it from the console; closing the console leaves the detached supervisor and its agents
   running unless the owner sends a raw socket shutdown or kills the process.
  Shape: Add an explicit confirmed stop-supervisor action: a StopSupervisor TUI action and a
   stop_supervisor helper sharing the socket shutdown and wait with restart_supervisor, the
   Supervisor panel key S and a /stop-supervisor slash command opening a confirmation popup
   that warns active streams are interrupted and no supervisor stays in the background; on
   confirm close the panel, clear owned PID, show a stopped state and keep quit available,
   while R/restart still starts a fresh detached supervisor when none runs; cover keys, popup,
   cancellation, slash command, real socket shutdown and docs/CHANGELOG with tests.
  Done: From the Supervisor panel or /stop-supervisor the owner confirms stopping the
   supervisor, the socket is released and no background supervisor remains; Esc leaves it
   running; the console reports the stopped state instead of reconnecting blindly and can start
   a fresh supervisor with restart; tests, README, man page and CHANGELOG cover it.
  `files: app/src/tui.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `8b28168`

- `[x]` **D8** Show the chief's ordered task list in a collapsible TUI sidebar and chief MCP tools
  Why: The chief tracks a queue of work in its own memory, so the owner cannot see the order,
   status and per-stream grouping of tasks without asking it.
  Shape: Add a supervisor-owned task list (id, title, optional stream group, status
   queued/done/cancelled, ordered top-to-bottom) persisted in .orch/tasks.json and journaled,
   read-only list_tasks and confirmed add_task/update_task/remove_task MCP tools for the chief
   only, a tasks broadcast event, and a TUI sidebar with narrow (number and colored status),
   expanded (titles, stream group headers and counts, scrolling) and hidden modes toggled by a
   key and slash command; keep the console read-only and bound the list and text sizes.
  Done: The chief can list and confirm-mutate an ordered task list whose numbers are arbitrary
   strings, tasks carry a title, optional stream group and queued/done/cancelled status,
   changes persist across supervisor restart and journal under the chief actor, the TUI shows
   the list in a sidebar that hides/collapses/expands with status colors and stream groups, and
   tests/README/man/CHANGELOG cover it.
  `files: crates/orch-supervisor,crates/orch-mcp,app/src/tui.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `b4ccb06`

- `[x]` **X23** Isolate chief and assistant pi MCP tool configs per workdir and remove the shared global orch entry
  Why: The pi backend writes the orch MCP server entry into the shared global pi mcp.json, so
   launching the assistant stream overwrites the chief's tools with the restricted assistant
   server; after new_session the chief loses list_streams/send_prompt and falls back to bash
   nohup orch prompt, triggering permission prompts.
  Shape: Write each stream's tool server into its own workdir project config
   <workdir>/.pi/mcp.json so chief and assistant entries never share or overwrite each other
   and are loaded only for that trusted project (launch still passes --approve); remove the
   legacy global orch entry from pi's global mcp.json when present while preserving other
   servers and fields; keep ordinary streams excluded from orch tools and cover chief/assistant
   isolated configs, relaunch/new_session retention, legacy cleanup and malformed config
   preservation with tests; update README/man/CHANGELOG.
  Done: Chief and assistant tool servers live in their own workdir .pi/mcp.json files,
   launching or resetting one no longer changes the other's tools, the global legacy orch entry
   is removed safely, and tests/docs/CHANGELOG cover the isolation.
  `files: crates/orch-backend-pi/src/pi.rs,crates/orch-supervisor/tests/assistant.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `c04fb34`

- `[x]` **B39** Add a vim-like modal log cursor and visual selection mode
  Why: Идти по строкам и копировать фрагменты чата неудобно: J/K прыгают только по сообщениям,
   y/Y копируют сообщение целиком, а s лишь отпускает мышь.
  Shape: Add an explicit modal vim-like log cursor mode (s / /select) over rendered transcript
   rows: hjkl/arrows, w/b/e, 0/$/^, gg/G, counts, PgUp/PgDn, Ctrl+U/D move a visible cursor; v
   charwise and V linewise visual selection with o swap, y copies the selected rendered text
   through the existing clipboard path with bounded truncation and label, Esc cancels visual
   then leaves the mode, s also leaves; keep normal j/k scrolling untouched outside the mode,
   update footer/help/man/README and cover motions, selection, copy, clamping and highlight
   with TUI tests.
  Done: From the console, pressing s enters an explicit log cursor mode with a visible cursor
   over the transcript and vim-style motions, v/V select characterwise/linewise text, y copies
   the selection as plain text through OSC 52/helper with a notice, Esc steps back from visual
   then exits to normal fast scrolling, and tests/docs/CHANGELOG cover it.
  `files: app/src/tui.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `82171ae`

- `[x]` **B38** Render markdown-labelled fenced blocks and respect fence length
  Why: An assistant reply wrapped in a markdown fence (with nested three-backtick code blocks)
   renders as literal raw text because the parser ignores fence length and treats every fenced
   block as code.
  Shape: Parse fences by their opening character and count so a closing fence must have at
   least the same run, and render fenced blocks labelled markdown or md recursively as Markdown
   (with a depth cap) so chat answers wrapped in a markdown fence appear formatted; keep other
   code blocks literal and framed, and cover nested fences, tables/code inside markdown fences,
   tildes and malformed fallback with tests and docs.
  Done: A reply wrapped in a markdown fence renders its headings, lists, code blocks and tables
   formatted, nested shorter fences no longer close outer fences early, ordinary code blocks
   stay literal and framed, and tests/README/man/CHANGELOG cover it.
  `files: app/src/tui.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `e8e57fa`

- `[x]` **B37** Render Markdown in the person's own transcript messages
  Why: The person's highlighted transcript block renders its text literally, so Markdown in the
   owner's own messages is not formatted like agent replies.
  Shape: Render person Prompt events through the same Markdown subset as agent messages
   (headings, emphasis, inline code, links, lists, blockquotes, rules, code blocks and tables),
   keep the cyan framed highlight background on every line, keep raw text for yank and no
   sender prefix, and cover the rendered person block with tests and docs.
  Done: Markdown in the person's own messages renders formatted inside the framed highlighted
   block with code blocks and tables fitted to the pane width, raw yank text stays unchanged,
   and tests/README/man/CHANGELOG cover it.
  `files: app/src/tui.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `3e7a0ce`

- `[x]` **B36** Drop the redundant you: prefix from highlighted person messages
  Why: The person's messages are already framed and highlighted, but every source line still
   carries the redundant you: prefix.
  Shape: Drop the you: prefix from the person's prompt lines in event_lines, keeping the framed
   highlighted block and raw clipboard text unchanged; update the palette/prefix assertions,
   driven snapshot, README, man and CHANGELOG.
  Done: The person's own transcript messages appear as a framed highlighted block with no you:
   prefix on any line, other senders keep their name prefix, raw yank stays unchanged, and
   tests/docs/CHANGELOG cover it.
  `files: app/src/tui.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `23c5ab7`

- `[x]` **B35** Render Markdown formatting in agent transcript messages
  Why: Agent replies arrive as Markdown, but the transcript shows raw lines with repeated
   agent: prefixes, so tables, code blocks, lists and emphasis are hard to read.
  Shape: Render agent Message events (ordinary and chief) as a small Markdown subset in the
   transcript: headings, bold/italic, inline code and links, lists, blockquotes, horizontal
   rules, fenced code blocks with a framed background, and pipe tables with aligned box borders
   fitted to the pane width; keep the stream prefix on the first line, keep raw text for
   yank/search, and cover parser edge cases, wrapping, tables, code blocks, palettes and docs
   with tests.
  Done: Agent replies show readable formatted headings, emphasis, inline code, lists, code
   blocks and tables in the transcript, long lines wrap inside the pane, malformed markdown
   never breaks rendering, raw messages still yank unchanged, and tests/README/man/CHANGELOG
   cover it.
  `files: app/src/tui.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `bdb9986`

- `[x]` **B34** Highlight the chief stream's messages in the transcript
  Why: The chief's own messages to the owner use only a small robot icon and green prefix, so
   they blend into the rest of the transcript.
  Shape: Render the chief stream's messages as a highlighted block with green rules above and
   below and a distinct background plus bright bold text across wrapped rows, keeping the robot
   icon prefix; cover the truecolor and system palettes, wrapping, docs and CHANGELOG with
   tests.
  Done: The chief stream's messages stand out with visible green framing and a highlighted
   background in both palettes across wrapped rows, and tests/docs/CHANGELOG cover the
   behaviour.
  `files: app/src/tui.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `d31b968`

- `[x]` **B33** Create and assign stream groups from the console
  Why: The console can fold existing groups but gives no way to create one or assign a stream
   to it, so the groups help entry is misleading.
  Shape: Add a supervisor set_group command that validates the name, updates the matching
   orch.json stream row atomically, updates the live runtime and snapshot without relaunching
   the stream, broadcasts a stream update and returns the stream view; add client support; add
   the TUI /group [name] slash command for the selected stream (no name clears it), update the
   stream on response, mention groups in the help overlay, and cover the supervisor, socket and
   TUI paths with tests and docs.
  Done: From the console prompt, /group <name> assigns the selected stream to a named
   collapsible group and /group removes it, the change is saved in orch.json, appears live
   without relaunching the stream and survives reload/restart, invalid or non-config streams
   are refused with a readable sentence, and tests/help/README/man/CHANGELOG cover it.
  `files: app/src/tui.rs,crates/orch-supervisor/src/supervisor.rs,crates/orch-supervisor/src/server.rs,crates/orch-supervisor/src/client.rs,crates/orch-supervisor/tests,README.md,man/man1/orch.1,CHANGELOG.md` — `61eaae8`

- `[x]` **B32** Make the person's transcript messages stand out
  Why: The person's own prompts are hard to spot in the transcript because only the cyan you:
   prefix differs from agent and tool lines.
  Shape: Render each person's prompt as a highlighted block with a framed top and bottom rule
   and a distinct background plus bright bold text, keep the you: prefix, and cover the styling
   and wrapping with TUI tests.
  Done: The person's transcript prompts stand out with visible framing and highlight in both
   the truecolor and system palettes, wrapping keeps the block readable, and
   tests/docs/CHANGELOG cover the behaviour.
  `files: app/src/tui.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `d68f5c0`

- `[x]` **B31** Pin the assistant stream above the chief with a brain icon
  Why: The assistant should sit beside the chief at the bottom of the stream list with a brain
   icon, while Space keeps toggling only the chief and the previous stream.
  Shape: Pin the assistant stream above the chief in the bottom block with a brain icon,
   exclude it from the scrolling stream list and Space return target, keep it reachable by
   navigation keys, show its icon in transcript title and input target, and cover the layout
   and Space behaviour with TUI tests.
  Done: The assistant stream appears pinned above the chief with a brain icon, Space does not
   switch to it, it remains selectable by normal navigation, and tests/docs/CHANGELOG cover the
   behaviour.
  `files: app/src/tui.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `9658c81`

- `[x]` **B30** Chief row is one compact line and logs use icons for agent and tool
  Why: The chief row wastes space with a label and second detail line, and long words in
   transcripts are slower to scan than icons.
  Shape: Render the chief stream as one line with robot icon, name chief and status only (no
   label or detail line); hide the chief label in transcript title and info line and stop
   creating a default chief label; in transcripts replace the agent prefix with a robot icon
   only for the chief and the tool words with a tool icon everywhere, including collapsed tool
   summaries; update tests and docs.
  Done: The chief row shows only robot icon, chief name and status on one line without a label,
   and transcripts show the robot icon for the chief's agent messages and a tool icon instead
   of tool words while other streams keep the agent prefix; tests/docs/CHANGELOG cover the
   change.
  `files: app/src/tui.rs,crates/orch-supervisor/src/chief.rs,app/src/init.rs,app/src/chief.rs,app/tests/cli.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `53d2955`

- `[x]` **D7** Assistant stream with read-only project access, temp scratch and send_to_chief
  Why: The owner needs a scratch assistant to discuss ideas and run examples without polluting
   the chief's orchestration context or touching the project or other streams.
  Shape: Add an auto-created assistant stream in .orch/assistant with temp scratch
   .orch/assistant/tmp and a config assistant section; give it a role prompt,
   read-project/write-only-temp pi permissions, no stream tools beyond a confirmed journaled
   send_to_chief MCP tool that prompts the chief stream; exclude it from chief wake events;
   cover config, supervisor, mcp, backend permission tests and docs.
  Done: A workspace has an assistant stream that sleeps until prompted, reads the project but
   cannot edit it, writes examples only in its temp dir, knows no other streams, and can hand
   an idea to the chief via confirmed send_to_chief journaled under its actor without waking
   the chief on its turns.
  `files: crates/orch-supervisor/src,crates/orch-supervisor/src/config.rs,crates/orch-supervisor/src/supervisor.rs,crates/orch-supervisor/src/chief.rs,crates/orch-backend/src/backend.rs,crates/orch-backend/src/fake.rs,crates/orch-backend-pi/src/pi.rs,crates/orch-mcp/src/lib.rs,app/src/main.rs,app/src/chief.rs,app/src/init.rs,crates/orch-mcp/tests/mcp.rs,crates/orch-supervisor/tests,app/tests/cli.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `5d7a7a5`

- `[x]` **X22** A stream with a missing workdir prevents the supervisor from starting
  Why: A stream row whose workdir was deleted (for example a temporary stream left in orch.json
   after /tmp cleanup) makes orch serve fail during startup while validating model profiles:
   backend.available_models is called in the missing directory and the whole supervisor exits
   before listening, so orch tui cannot start and prints only 'supervisor exited before
   listening'. Existing restart recovery already isolates a missing-workdir stream as crashed,
   but initial config load and live reload do not.
  Shape: Check that a stream workdir exists before asking its backend to list models in initial
   config loading and live reload. On initial startup keep the supervisor listening and report
   only that stream as failed/crashed with a message naming its key and missing path while
   other streams work; on live reload refuse the new row with the same actionable sentence and
   keep the old config. Cover config-load/reload/restart paths with tests using a missing
   workdir directory and update README/man/CHANGELOG.
  Done: A stale stream with a deleted workdir no longer prevents the supervisor from listening
   or orch tui from starting, its status and log name the stream and missing path, live reload
   refuses it readably without disturbing other streams, and tests/docs/CHANGELOG cover the
   behaviour.
  `files: crates/orch-supervisor/src/supervisor.rs,crates/orch-supervisor/src/config.rs,crates/orch-supervisor/tests/config.rs,crates/orch-supervisor/tests/reload.rs,crates/orch-supervisor/tests/restart.rs,crates/orch-supervisor/tests/supervisor.rs,crates/orch-supervisor/tests/permissions.rs,crates/orch-supervisor/tests/socket.rs,crates/orch-mcp/tests/mcp.rs,app/tests/cli.rs,app/src/tui.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `975ae14`

- `[x]` **D6** Chief agent can power off the host when all tasks finish
  Why: The chief agent can coordinate streams and answer permissions but has no way to power
   the machine off after all work is finished, so an unattended batch still needs the owner to
   shut the host down.
  Shape: Add a confirmed MCP tool shutdown_host that maps to a journaled supervisor command,
   executes a configurable or default OS poweroff command (systemctl poweroff, falling back to
   shutdown -h now), refuses without confirmed: true, and tell the chief in its system prompt
   to use it only after the owner asked for automatic shutdown and all streams are idle with no
   open permissions and project tasks are complete; cover tool listing, confirmation,
   journaling and a fake poweroff command in tests.
  Done: The chief can call shutdown_host(confirmed: true), the request is journaled under its
   actor and triggers the configured/default poweroff command, missing confirmation is refused
   with a readable sentence, and README/man/CHANGELOG/tests cover the behavior.
  `files: crates/orch-supervisor/src/supervisor.rs,crates/orch-supervisor/src/server.rs,crates/orch-supervisor/src/journal.rs,crates/orch-supervisor/src/chief.rs,crates/orch-supervisor/tests/socket.rs,crates/orch-mcp/src/lib.rs,crates/orch-mcp/tests/mcp.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `3413e87`

- `[x]` **X21** Shift+Enter submits the prompt instead of inserting a newline
  Why: The help and footer promise Shift+Enter for a new input line, but the console never
   enables the terminal keyboard enhancement protocol, so most terminals send plain Enter and
   the prompt is submitted instead.
  Shape: Query keyboard enhancement support at TUI startup, push the disambiguate-escape-codes
   flag while the console runs and pop it on exit so Shift+Enter and Alt+Enter arrive as
   modified Enter key events; document the terminal support alongside the always-available
   Ctrl+J and trailing-backslash newline keys.
  Done: On terminals supporting the kitty keyboard protocol Shift+Enter inserts a newline
   instead of submitting, the enhancement flag is cleaned up on exit, and docs/CHANGELOG/tests
   cover the behavior.
  `files: app/src/tui.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `7255e07`

- `[x]` **X20** Permission popup is hidden unless the permissions pane has focus
  Why: The permission popup only appears when the permissions pane has focus, so an owner who
   does not know to press Tab sees only a red inbox line and cannot discover the offered
   answers.
  Shape: Render the Permission Required popup whenever a permission request is open in normal
   mode regardless of pane focus, let the a/f/d and 1..9 answer keys and PgUp/PgDn work while
   the popup is visible, and update the banner, help, docs and tests.
  Done: An open permission popup always appears over the normal console with its question and
   numbered options, answers work without switching focus, and docs/CHANGELOG/tests cover the
   behavior.
  `files: app/src/tui.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `7e3b832`

- `[x]` **B28** Group streams into named collapsible lists
  Why: The stream list is flat apart from the pinned chief, so with many streams across
   projects the owner scrolls one long list and cannot fold away streams that are not relevant
   right now.
  Shape: Add an optional non-empty `group` string to each stream config row (absent means
   ungrouped; unknown fields still refused) and carry it through StreamSpec, snapshots,
   StreamView and protocol, updating it on live reload without restarting the stream. Render
   named group headers in the TUI stream pane in config or first-seen order with the ungrouped
   streams and the pinned chief kept distinct; each header shows the group name, stream count
   and aggregated attention/unread badges. Make group headers navigable rows: Enter toggles
   collapse/expand, collapsing a group hides its member rows and moves selection to its header,
   a highlighted header keeps the transcript of the last selected stream, and [ / ] attention
   jumps expand a collapsed target group before selecting its stream. Keep collapse state in
   the console session, keyboard-only and Russian-layout friendly; tests cover config
   round-trip and reload, protocol snapshot, grouping order, collapse/expand navigation, badges
   on collapsed headers and attention jumps; README/man/CHANGELOG describe the field and keys.
  Done: Streams can be assigned to named groups in orch.json, the supervisor carries and
   reloads the group live, the console shows navigable named group headers with counts and
   attention/unread badges, Enter collapses and expands a group with sensible selection and
   attention-jump behavior, tests and docs/CHANGELOG cover it.
  `files: crates/orch-supervisor/src/config.rs,crates/orch-supervisor/src/runtime.rs,crates/orch-supervisor/src/supervisor.rs,crates/orch-supervisor/src/protocol.rs,crates/orch-supervisor/tests,app/src/tui.rs,app/src/main.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `61c9d00`

- `[x]` **B27** Edit the chief access policy from the console
  Why: After seeing the chief effective access in /access, changing the mode or a path or
   command override still means hand-editing orch.json and guessing the schema and validation
   rules.
  Shape: Add a validated supervisor write command for chief access that edits policy, rules and
   permission allow/deny overrides through WorkspaceConfig, saves atomically, reloads live and
   journals the actor, refusing while the chief is busy with a readable sentence; let /access
   toggle ask/auto with confirmation of the consequence, add and remove override rules via a
   type/action/pattern wizard with syntax hints, reset overrides, show dirty and error state
   inline and restore focus on cancel; tests cover validation, refusals, reload, journal and
   rendered interactions.
  Done: The owner can change permission_policy and add, remove or reset chief permission
   overrides in /access, writes are validated and persist as valid orch.json, live reload
   applies them and reports refusals while the chief is busy, changes are journaled with the
   actor, errors stay inline without losing the draft, and tests/docs/CHANGELOG cover it.
  `files: crates/orch-supervisor/src/config.rs,crates/orch-supervisor/src/supervisor.rs,crates/orch-supervisor/src/server.rs,crates/orch-supervisor/src/protocol.rs,crates/orch-supervisor/src/client.rs,app/src/tui.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `99a7eee`

- `[x]` **B26** Show the chief effective access policy in the console
  Why: Chief access settings exist only in orch.json and the pi permission config, so the owner
   cannot see from the TUI which policy is active, which built-in permissions the chief has or
   which overrides and deny-wins shadows apply.
  Shape: Add a supervisor query returning the chief policy, rules, overrides and the backend
   built-in chief permission summary as effective rules with sources; add a /access overlay in
   the TUI showing the mode and one-line consequence, grouped paths and commands allow/deny
   rules with built-in or orch.json source badges, shadowed allows and the config file path;
   keep it read-only first with tests covering protocol, fake backend and rendered overlay.
  Done: The supervisor reports the chief access state through the socket, /access renders
   policy mode, effective allow/deny paths and commands with sources, shadowed allows and the
   config source path, no write path is introduced yet, and tests/docs/CHANGELOG cover it.
  `files: crates/orch-backend/src/backend.rs,crates/orch-backend/src/fake.rs,crates/orch-backend-pi/src/pi.rs,crates/orch-supervisor/src/supervisor.rs,crates/orch-supervisor/src/server.rs,crates/orch-supervisor/src/protocol.rs,crates/orch-supervisor/src/client.rs,app/src/tui.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `af41af4`

- `[x]` **B24** Show live model reasoning so a working stream visibly thinks
  Why: While a model reasons before its next message the console shows only the working
   spinner; long reasoning turns look like a hung stream and the owner cannot quickly inspect
   what the model is thinking.
  Shape: Map backend reasoning deltas (pi message_update thinking deltas and final thinking
   content blocks) into a bounded ephemeral reasoning event; carry a bounded latest-reasoning
   buffer through supervisor stream state, StreamView and pushed protocol events without
   writing it to the durable journal or snapshots; show a compact last-line thinking indicator
   on the working card and let a key or slash command open a scrollable live reasoning overlay
   for the selected stream, cleared or marked finished at turn end and on new session; cap
   buffer and event text; tests cover backend mapping, supervisor/protocol buffer and TUI
   card/overlay.
  Done: A working stream streams live reasoning into a bounded buffer shown as a compact
   indicator on the card, a key opens a scrollable reasoning overlay for the selected stream,
   reasoning does not bloat journal or snapshots, it clears or marks finished at turn end,
   oversized text is bounded, and tests/docs/CHANGELOG cover it.
  `files: crates/orch-core/src/lib.rs,crates/orch-backend/src/backend.rs,crates/orch-backend/src/fake.rs,crates/orch-backend-pi/src/pi.rs,crates/orch-supervisor/src/runtime.rs,crates/orch-supervisor/src/supervisor.rs,crates/orch-supervisor/src/protocol.rs,crates/orch-supervisor/src/client.rs,app/src/tui.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `8b6b3c1`

- `[x]` **B23** Make permission answers focus-safe and interruption-free
  Why: A permission popup appears over the console whenever any request is open and single-key
   a/f/d/1..9 answers work globally, so an owner reading or working in normal mode can answer a
   request by accident or lose the screen they were reading.
  Shape: Bind answer keys only while the inbox or permission popup has focus, keep non-focused
   requests visible as badges in the header and cards without stealing the screen, keep full
   request details and options in focus, require confirmation for deny or remember-for-session
   decisions, and show who answered (owner or chief auto) in the transcript and inbox; tests
   cover focus-gated answers, badges, confirmation and rendering.
  Done: Permission answers only fire when the request is focused, open requests remain visible
   through badges and banner without a forced popup, irreversible or remembered choices
   confirm, the answer shows its actor, tests and docs/CHANGELOG cover the behavior.
  `files: app/src/tui.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `9b8fb69`

- `[x]` **B22** Show focus-aware key hints and a full help overlay
  Why: The single footer spells every shortcut at once, overflows on narrow terminals and does
   not tell the owner which keys act on the focused pane or mode.
  Shape: Replace the static footer with hints for the focused pane and active mode, add a
   full-screen ? help overlay grouped by pane and mode with close on Esc/?/q, extend the slash
   command menu to expose help and the new console actions, and keep the connection and
   permission banner separate from hints; tests cover footer per focus and help overlay
   rendering.
  Done: The footer changes with focus and mode without clipping, ? opens a grouped keyboard
   help overlay and closes cleanly, the slash menu points at it, snapshot tests cover the
   states, and README/man/CHANGELOG describe the overlay.
  `files: app/src/tui.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `6d5cb56`

- `[x]` **B21** Add a narrow-terminal layout and transcript zoom
  Why: The fixed 32/68 split and fixed 5-line inbox squeeze the transcript and clip the footer
   on small terminals, and reading a long reply benefits from a full-width view.
  Shape: When the terminal is narrower than a threshold, switch to a single-pane layout with
   Tab cycling streams/transcript/inbox and clear pane titles; add a zoom toggle that expands
   the transcript or focused pane to the full body and restores it; size the inbox from open
   requests up to a cap with a +N more row; tests render narrow and zoomed snapshots.
  Done: Narrow terminals show one focused pane at a time with all panes reachable, zoom expands
   and restores the transcript, the inbox grows up to a cap and shows overflow, snapshot tests
   cover narrow/zoomed layouts, and README/man/CHANGELOG describe the behavior.
  `files: app/src/tui.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `5b876ed`

- `[x]` **B29** Control and auto-start the supervisor from the TUI
  Why: TUI cannot start or restart the supervisor, so the owner needs a second terminal to run
   orch serve and must kill/relaunch it by hand; the supervisor must stay alive across TUI exit
   and the next TUI must attach to it.
  Shape: When the socket is absent, orch tui launches orch serve as a detached background
   process (current executable, --socket, stdin null, output to .orch/serve.log, separate
   process group) and waits for the socket; when a supervisor already serves the socket TUI
   simply attaches and never owns or kills it on exit. Add a socket shutdown command that
   answers and then stops the server/supervisor cleanly so a restart releases the socket. Add a
   supervisor overlay/panel in the TUI with connection state, socket path, PID when owned, log
   tail, reload and restart actions; restart asks confirmation and warns active turns interrupt
   before shutting down, respawning detached and reconnecting. Keep it usable over SSH/tmux, no
   embedded PTY. Tests cover shutdown protocol, detached launch, reattach, panel rendering and
   restart confirmation.
  Done: orch tui starts a detached supervisor when the socket is absent and attaches to an
   already-running one; killing or restarting the TUI leaves the supervisor alive and the next
   TUI reconnects to the same streams; a confirmed TUI restart cleanly shuts down, respawns and
   reconnects; the panel shows status and log tail with reload/restart; tests and
   docs/CHANGELOG cover it.
  `files: app/src/tui.rs,app/src/main.rs,crates/orch-supervisor/src/server.rs,crates/orch-supervisor/src/supervisor.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `6c331ce`

- `[x]` **B25** Keep the transcript reading position and collapse long tool output
  Why: New events shift the transcript while the owner reads history, and long tool results
   flood the pane with raw text that pushes messages far apart.
  Shape: Anchor the viewport to the current rows when scrolled away from the bottom and
   auto-follow only when at the bottom; add a per-event collapse toggle for long tool results
   and command output (summary row with line count and Enter to expand or collapse), keeping
   message cursor, yank and image hitboxes aligned with collapsed or expanded rows; tests cover
   anchored scroll, collapse state and re-render.
  Done: Scrolled-away history stays put when new events arrive while the bottom follows new
   events, long tool and command outputs collapse to a summary row and expand on demand, yank
   and image clicks still target the right content, tests/docs/CHANGELOG cover it.
  `files: app/src/tui.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `fdb5750`

- `[x]` **B20** Keep input drafts and history per stream with an explicit target
  Why: The input line is shared by every stream, so switching streams can send text to the
   wrong agent or lose a half-written prompt, and the editor does not clearly say which stream
   Enter will address.
  Shape: Store the input editor buffer, cursor and history per stream with a global history
   fallback, restore the draft on selection change, show the target stream in the input border
   or prompt line including the chief icon, preserve drafts across reconnect when possible, and
   keep ! commands scoped to the same target; tests cover switching with drafts and rendering
   the target.
  Done: Each stream keeps its own draft and history, switching streams restores the draft, the
   input clearly names the target stream, reconnect does not silently discard a draft, tests
   cover the behavior and docs/CHANGELOG mention it.
  `files: app/src/tui.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `c3a5c59`

- `[x]` **B19** Yank a stream message as plain contiguous text
  Why: The select/copy mode relies on the terminal mouse selection, which copies wrapped rows
   with the transcript prefix and loses the original message text; owners need an agent reply
   as one continuous text block in the clipboard.
  Shape: With the transcript message cursor, y yanks the selected message raw stored text to
   the clipboard through OSC 52 with a system clipboard helper fallback when available, and Y
   yanks the last assistant message of the stream; add no transcript prefix or TUI wrapping and
   keep the source newlines, with allocations bounded by event caps; show a notice naming the
   copied stream and message; tests cover raw text extraction, OSC 52 encoding and helper
   fallback.
  Done: y copies the message at the transcript cursor and Y the last agent reply as their
   original contiguous text without prefixes or TUI wrapping, the clipboard receives the full
   text through OSC 52 or a helper, the notice confirms what was copied, and
   tests/docs/CHANGELOG cover it.
  `files: app/src/tui.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `4716622`

- `[x]` **B18** Add vim-like motions, transcript search and a message cursor to the console
  Why: The console only supports j/k, Space and PgUp/PgDn; owners used to vim/tmux expect g/G,
   counts, pane motions, search and a cursor over transcript messages rather than only line
   scrolling, and keyboard-only copying does not exist.
  Shape: Add vim-style motions in normal and list/picker modes (gg/G, count prefixes where
   meaningful, Ctrl+U/Ctrl+D, h/l or pane switching), a transcript message cursor that moves
   between logged events and highlights the selected message, transcript search with
   next/previous match, follow-tail only while at the bottom, keep existing keys working and
   normalize Russian layout; tests cover motions, search, follow behavior and snapshots;
   README/man/CHANGELOG list the key map.
  Done: Vim-like motions work in stream list, permission inbox, pickers and transcript, a
   highlighted message cursor moves between messages, transcript search and follow-tail behave
   predictably, existing shortcuts and Russian layout still work, tests cover the motions and
   docs list the keys.
  `files: app/src/tui.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `6993856`

- `[x]` **B17** Show which stream needs the owner and jump to it
  Why: With several streams the board shows status per card, but nothing steers the eye to a
   stream that is waiting for a permission, crashed or produced events since the owner last
   read it, so the owner scans every card and can miss a stalled permission.
  Shape: Track the last seen sequence per stream in the TUI and mark cards with unread and
   attention badges (open permissions, crashed, waiting); show a short header summary of
   working/waiting/chief mode; add next/previous attention keys that select and load the next
   stream needing attention; allow an optional terminal bell or OSC notification for attention
   events behind a flag; tests cover badges, navigation and summary; README/man/CHANGELOG name
   the keys and badge.
  Done: Cards show unread/attention state, the header summarizes counts, the attention jump
   keys select the next/previous waiting or crashed stream and load its log, optional terminal
   notification works behind a flag, and tests/docs/CHANGELOG cover it.
  `files: app/src/tui.rs,app/src/main.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `3873648`

- `[x]` **B16** Move the chief icon left and animate working streams
  Why: The chief stream's robot icon sat to the right of the status word, and working streams
   showed only static text even while pi is streaming the agent's thinking.
  Shape: Put the chief icon to the left of the stream name in the card and at the left of the
   transcript title; show an animated braille spinner (pi's frames) before working in cards and
   the selected-stream info line, ticked by the console loop; tests cover both and
   docs/CHANGELOG mention them.
  Done: The chief icon is left of its caption, working streams animate a spinner like pi's
   working indicator, tests cover icon placement and animation only for working streams, and
   docs/CHANGELOG update.
  `files: app/src/tui.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `b89cd08`

- `[x]` **B15** Give the chief stream a robot icon in the console
  Why: The chief stream is distinguished only by its pinned row and key, and the owner asked
   for an icon such as a robot to make it visually recognizable.
  Shape: Show a robot icon next to the chief stream in the terminal console stream row/card and
   transcript title, using a unicode emoji/glyph that works in the text TUI, and cover it with
   snapshot tests plus a README note.
  Done: The chief stream shows a robot icon in its stream row and transcript title without
   shifting other streams, tests cover that only the chief gets it, and docs/CHANGELOG mention
   it.
  `files: app/src/tui.rs,README.md,CHANGELOG.md` — `fb8b861`

- `[x]` **X19** The chief stream asks the owner for its own routine tools instead of almost full freedom
  Why: The chief stream runs in its own workdir whose pi permission config only allows
   mcp.orch, so every bash/read/edit/external_directory action asks the owner (41 requests in
   z3l, 4 denied, a chief turn stalled for hours waiting for an answer);
   chief.permission_policy only controls answering other streams, not the chief's own tools.
  Shape: Install broad built-in chief permission rules in the pi backend for every project
   (path/write/edit/bash/external_directory allow * with critical denies for secrets,
   destructive commands and privilege escalation), keep mcp.orch allowed, and let orch.json
   chief.permission allow/deny paths and commands extend the defaults (deny wins); carry the
   overrides through LaunchSpec, reload them live and document them.
  Done: Any project's chief runs with the built-in broad rules and only asks for critical
   actions; chief.permission allow/deny entries extend the defaults and apply on launch and
   live reload; tests cover defaults, overrides, config parsing and reload; docs and CHANGELOG
   name the behaviour.
  `files: crates/orch-backend/src/backend.rs,crates/orch-backend-pi/src/pi.rs,crates/orch-supervisor/src/config.rs,crates/orch-supervisor/src/supervisor.rs,app/src/main.rs,README.md,CHANGELOG.md` — `16d622e`

- `[x]` **A5** The supervisor picks up config changes live without a restart: settings, new streams and models
  Why: orch.json is read only when orch serve starts: adding a stream (e.g. a temporary test
   stream), changing a model profile, chief instructions/rules or permission policy, or a
   workdir requires restarting the supervisor, which kills every live stream and can lose
   in-flight turns.
  Shape: Reload the config in the running supervisor (watch mtime/poll and/or an explicit
   reload command over the socket and CLI, e.g. orch reload): register new streams, update
   settings (models, workdirs, chief instructions/rules, permission policy, idle-sleep policy)
   on live streams, and name what is refused while a stream is working; keep runtimes, resume
   tokens, usage and journal for unchanged streams and never interrupt their turns; tests cover
   live add/update/remove and refusal; README/man/CHANGELOG updated.
  Done: Editing orch.json or running reload adds new streams and applies changed
   settings/policy/models without restarting the supervisor or interrupting unchanged live
   streams; conflicting changes are refused with a readable sentence; tests and docs cover the
   behaviour.
  `files: crates/orch-supervisor/src/config.rs,crates/orch-supervisor/src/supervisor.rs,crates/orch-supervisor/src/server.rs,app/src/main.rs,README.md` — `416be79`

- `[x]` **X18** A pi RPC record over 4 MiB kills the stream and leaves it stuck working
  Why: crates/orch-core/src/jsonl.rs caps a JSONL record at 4 MiB; pi sends a whole tool result
   in one event, so a large output (seen 2026-12-21: stream-core after N48/P36/V7, likely a big
   kb/ci output) made the reader return LineError::TooLong as 'pi RPC stream error: a record is
   larger than 4194304 bytes'; the reader died and the stream stayed in status working with no
   live session, so the supervisor lost a finished turn and could not hand its result on until
   a manual abort.
  Shape: Lift or make the record cap configurable (or bound/truncate oversized pi events in
   orch-backend-pi while keeping memory bounded so a huge tool output cannot wedge the wire);
   when a backend stream error occurs, the supervisor must record the failure event and move
   the stream out of working (crashed or idle) instead of leaving it stuck; tests cover an
   oversized record/event and the stream-error status transition; README/CHANGELOG name the
   behaviour.
  Done: An oversized pi record/event no longer wedges a stream: it is delivered under a
   raised/configurable cap or safely bounded/truncated with a logged notice; a reader failure
   records Failed and moves the stream to crashed or idle; tests cover both paths.
  `files: crates/orch-core/src/jsonl.rs,crates/orch-backend-pi/src/pi.rs,crates/orch-supervisor/src/supervisor.rs,crates/orch-supervisor/src/runtime.rs` — `e415bc9`

- `[x]` **B14** Space toggles between the chief stream and the last stream viewed before it
  Why: Space currently only jumps to the chief stream, so returning to the stream the person
   was reading takes a walk through the list.
  Shape: Space toggles between the chief stream and the last other stream selected before
   jumping to the chief, loading the selected transcript; tests and docs cover it.
  `files: app/src/tui.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `4342664`

- `[x]` **B13** The console shows and chanages the thinkng level o
  Why: the card shows the model but not the thinning level, and orch has no way to change that
   level
  Shape: Card lines show each streams thinking level; a kye opens a level picker beside the
   moel picker; transcript logs level changes; docs and changelg cover it
  `files: app/src/tui.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `f24d2ce`

- `[x]` **C11** Streams carry a thinking level between person and agen
  Why: pi picks a thinking level when the model switches, but orch can neither show it on the
   card nor change it
  Shape: A ThinkingLevelChanged agent event carries pi thinking_level_changed through the
   backend into supervisor stream state and the card JSON; a socket set_thinking_level command
   validates a level and sends it to the backend trait like pi RPC does; the CLI gains a
   thinking subcommand next to model
  `files: crates/orch-core,crates/orch-backend,crates/orch-backend-pi,crates/orch-supervisor,app` — `4d9bd2a`

- `[x]` **X17** A model switch keeps the old models state
  Why: set_model never re-reads state, so a stream keeps reporting the old model context window
   after a switch
  Shape: After set_model succeeds the pi backend re-reads get_state and refreshes the cached
   context window, auto-compaction and thinking level, like new_session does
  `files: crates/orch-backend-pi/src/pi.rs` — `2b87747`

- `[x]` **B12** Keep terminal commands out of the agent context and render their output as a framed ANSI block
  Why: A person's ! terminal command is sent to the backend with excludeFromContext=false, so
   pi records a bashExecution message that the model receives as a user message (Ran `git
   status`...), and its output is rendered as plain white text with raw ANSI escapes showing up
   as stray letters.
  Shape: Make TUI terminal commands always excluded from the agent context, group consecutive
   CommandOutput events into one block framed by green horizontal rules, parse ANSI SGR
   sequences in terminal output into terminal ANSI colors while stripping other escapes and
   controls, and update tests and docs.
  Done: Terminal commands no longer reach the agent context, output streams in one green-framed
   ANSI-colored block distinct from agent log lines, raw escape artifacts are gone, and
   tests/docs/CHANGELOG cover it.
  `files: app/src/tui.rs,app/src/main.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `a162184`

- `[x]` **B11** Pin the chief stream at the bottom, scroll the other streams and jump to the chief with Space
  Why: The stream list can grow past the left pane with no scrolling and the chief row is not
   fixed, so the owner loses sight of the chief and must step through every stream to reach it.
  Shape: Pin the chief stream row at the bottom of the stream list with a divider above it,
   render the other streams in a scrollable list above it that keeps the selected row visible,
   and bind Space to jump straight to the chief stream and load its log.
  Done: The chief row stays fixed at the bottom of the left pane while non-chief streams scroll
   above it, Space selects the chief stream and reloads its transcript, selection navigation
   follows the displayed order, and snapshot tests plus docs cover the pinned row, scrolling
   and the key.
  `files: app/src/tui.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `866fe06`

- `[x]` **X16** Split the permission popup into scrollable text and fixed answer options
  Why: A long permission question and detail fill the popup and push the options off-screen
   with no way to scroll, so the owner cannot read the request or see the offered choices.
  Shape: Split the permission popup into two parts: a scrollable text pane for the wrapped
   question and detail scrolled with PgUp/PgDn, and a fixed pane with the numbered options and
   answer keys; keep the scroll position bounded per selected request and reset it when the
   request changes.
  Done: Long permission text scrolls inside the upper pane while the options and key hints stay
   visible, the scroll clamps and resets on request changes, snapshot tests cover a long detail
   and scrolling, and docs are updated.
  `files: app/src/tui.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `11a930a`

- `[x]` **X15** Show person and chief prompts in the stream log
  Why: The supervisor logs agent messages, tool calls and terminal commands but never records a
   prompt or steering message sent to a stream, so the owner's own messages are absent from the
   transcript and the chief cannot see who asked what.
  Shape: Add AgentEvent::Prompt { sent_by, text }; the supervisor records, persists and
   broadcasts a Prompt event when a prompt is accepted (started or queued) or steered, without
   duplicating queued prompts on delivery; protocol, CLI and TUI render and label it (you: for
   person, name otherwise); tests cover supervisor log/restore, protocol round trip and
   transcript.
  Done: Sent prompts and steers appear in the stream log and survive a supervisor restart, TUI
   and CLI display them with the sender label, queued prompts appear once, tests and docs are
   updated.
  `files: crates/orch-core/src/lib.rs,crates/orch-supervisor/src/supervisor.rs,crates/orch-supervisor/src/protocol.rs,crates/orch-supervisor/tests,app/src/tui.rs,app/src/main.rs,README.md,man/man1/orch.1,CHANGELOG.md` — `8cbabbb`

- `[x]` **X14** Refresh README and man with diagrams and multi-project guidance
  Why: README and the manual page grew feature by feature; the sleeping/waking lifecycle,
   multi-project workspaces, TUI layout and permission/chief flow are hard to picture, and the
   runtime/restore notes still describe the old eager launch.
  Shape: Add Markdown Mermaid diagrams (architecture, stream lifecycle, multi-project
   workspace, permission/chief flow) and an ASCII TUI layout sketch to README; add matching
   ASCII schemes and a multi-project section to the roff manual; correct restore/runtime and
   config-snapshot notes in both.
  Done: README has architecture, lifecycle, multi-project and permission/chief diagrams plus a
   TUI layout sketch, its runtime/restore text matches sleeping/lazy wake, and the man page has
   matching ASCII architecture/state/TUI schemes, a multi-project section and corrected runtime
   notes; man builds/embeds and docs gates are green.
  `files: README.md,man/man1/orch.1` — `c22740d`

- `[x]` **X13** Let non-chief streams sleep lazily, wake on demand and stop when idle
  Why: The supervisor starts a pi process for every configured stream at serve start and keeps
   every idle process alive, so unused streams waste memory and there is no way to stop or
   start a stream process deliberately.
  Shape: Add Status::Sleeping for streams without a process: the chief stream always runs while
   other streams start sleeping (dim gray in the TUI); a prompt or terminal command wakes a
   sleeping stream lazily, manual start/stop keys and slash commands and chief MCP
   start_stream/stop_stream tools control it, and non-chief idle streams are stopped after a
   configurable idle timeout (default 30 minutes); stopping keeps the resume token so the next
   wake resumes the session.
  Done: Non-chief streams start and restore sleeping without launching a process, the chief
   always launches, prompts/commands wake sleeping streams, manual start/stop in the TUI,
   socket and chief MCP work with journaling, sleeping streams render dim gray, idle non-chief
   streams stop after the timeout, resume tokens are preserved, serve logs sleeping/status
   changes, tests cover sleeping/waking/manual/timeout/chief-always-up and docs/CHANGELOG
   describe it.
  `files: crates/orch-core/src/lib.rs,crates/orch-backend/src/fake.rs,crates/orch-supervisor/src,crates/orch-mcp/src/lib.rs,app/src/tui.rs,app/src/main.rs,README.md,man/man1/orch.1` — `3016063`

- `[x]` **X12** Add search filtering to the TUI model picker
  Why: The model picker only scrolls a long catalog; with many models and providers the owner
   has to step through every row instead of typing to find a model.
  Shape: Add a live search query to the model picker like pi's selector: printable keys append
   to the query and filter by case-insensitive tokens over provider/model, Backspace edits it
   and Ctrl+U clears it, the cursor moves with arrows/PgUp/PgDn/Home/End over the filtered
   list, Enter switches the selected filtered model, Esc closes the picker, and the popup shows
   the search line and filtered position.
  Done: Typing in the model picker filters the catalog by tokens, Backspace/Ctrl+U edit the
   query, navigation and Enter operate on the filtered list, no-match is shown explicitly,
   tests cover filtering/selection/clearing and existing picker tests use arrows, and
   README/man/CHANGELOG describe search.
  `files: app/src/tui.rs,README.md,man/man1/orch.1` — `e397d4b`

- `[x]` **X11** Log stream lifecycle lines from orch serve
  Why: orch serve only prints its startup line, so when it runs in a terminal the owner cannot
   tell which stream started, finished a turn, asked a permission, crashed or ran a command
   without opening the TUI.
  Shape: Have orch serve subscribe to the supervisor and print one concise timestamped
   lifecycle line per significant event to stderr: stream added, agent started,
   working/idle/crashed/resuming, permission asked/answered, failure, command start/finish,
   model switch, restart, new session and notice; skip messages, tool calls, usage and resource
   samples.
  Done: orch serve logs concise lifecycle lines to stderr with timestamps, noisy agent events
   stay out, tests cover the formatter/filtering, and README/man/CHANGELOG describe the serve
   log lines.
  `files: app/src/main.rs,README.md,man/man1/orch.1` — `940e945`

- `[x]` **X10** Show per-stream agent CPU and memory usage
  Why: The console and status show token usage and model but nothing about the resources each
   stream's agent process consumes, so the owner cannot see which stream is loading the CPU or
   using memory.
  Shape: Expose the backend session process id, sample the agent process tree from Linux /proc
   (RSS memory and CPU ticks) in the supervisor on a short interval, keep ResourceUsage on
   StreamView, push resources events to subscribers, show CPU and RAM for the selected stream
   in the TUI metrics line and in orch status.
  Done: A backend session reports its process id, the supervisor samples process-tree memory
   and CPU percent periodically (gracefully absent off Linux), StreamView/protocol carry
   resources and resources events reach clients, the TUI and orch status show memory/CPU when
   available, tests cover the sampler, protocol round trip, supervisor push and TUI render, and
   docs/CHANGELOG mention it.
  `files: crates/orch-core/src/lib.rs,crates/orch-backend/src/backend.rs,crates/orch-backend/src/fake.rs,crates/orch-backend-pi/src/pi.rs,crates/orch-supervisor/src,app/src/tui.rs,app/src/main.rs,README.md,man/man1/orch.1` — `618e010`

- `[x]` **X9** Accept Russian keyboard layout shortcuts in the TUI
  Why: With a Russian keyboard layout the TUI's letter shortcuts type Cyrillic characters (о,
   л, ш, ч, ь, т, ы, к, й, а, п, в) and do not navigate, pick models or answer permissions, so
   the console is unusable without switching layout.
  Shape: Map Russian ЙЦУКЕН letter keys to their Latin QWERTY physical counterparts for
   non-input shortcut modes (normal, model picker, confirmation popup) without touching text
   typed in the prompt editor; keep control/alt chords and digits unchanged.
  Done: Normal-mode navigation/actions, model picker j/k and the new-session y confirmation
   accept the corresponding Russian layout keys, prompt input still inserts Cyrillic text
   unchanged, tests cover the mapping, and docs mention it.
  `files: app/src/tui.rs,README.md,man/man1/orch.1` — `14c6e79`

- `[x]` **X8** Add a pi-like slash-command autocomplete menu and built-in console commands
  Why: Pi's editor opens a filtered slash-command menu when the text starts with / and runs
   built-in commands; orch's input treated every slash line as a plain prompt, so there was no
   command menu or keyboard shortcut.
  Shape: Add a built-in slash command table scoped to orch's console actions (/model, /new,
   /abort, /select, /refresh, /help, /quit), open a filtered menu while the slash command name
   is typed, let Up/Down choose, Tab complete with a space, Enter run the selected command, Esc
   close the menu first, and route unknown slash text to the agent as before.
  Done: Typing / shows the command menu inside the input box, typing filters it, Tab completes
   the selected command with a space, Up/Down move, Enter runs the command, Esc closes the menu
   before cancelling input, built-in commands perform their orch actions (/model opens the
   picker or sets provider/model, /new confirms, /abort, /select, /refresh, /help, /quit),
   unknown slash text stays a prompt, tests and docs cover the menu and commands.
  `files: app/src/tui.rs,README.md,man/man1/orch.1` — `1fd2209`

- `[x]` **X7** Run terminal ! and !! commands from the TUI through the backend
  Why: The TUI prompt input has no way to run a terminal command in the stream's work
   directory: pi lets the person type !command (and !!command without sending output to the
   model), but orch cannot.
  Shape: Add a supervisor run_command API and socket command delegating to the backend; the pi
   backend sends pi RPC bash and maps streamed bash_execution_update and the final bash
   response to command/output/finished events, fake records the call; the TUI routes ! and !!
   submissions through it, styles the input as bash mode, shows command events wrapped in the
   transcript, and reports errors.
  Done: The pi backend writes the bash RPC record with excludeFromContext, maps streamed and
   final output and exit/cancel events, the supervisor logs and broadcasts person command
   events, the fake records RunCommand, the TUI submits !/!! commands and shows bash-mode
   hint/transcript lines, tests cover backend, supervisor/socket and TUI, and docs/CHANGELOG
   describe ! and !!.
  `files: crates/orch-core/src/lib.rs,crates/orch-backend/src/backend.rs,crates/orch-backend/src/fake.rs,crates/orch-backend-pi/src/pi.rs,crates/orch-supervisor/src/supervisor.rs,crates/orch-supervisor/src/server.rs,crates/orch-supervisor/src/protocol.rs,crates/orch-supervisor/tests/socket.rs,app/src/tui.rs,README.md,man/man1/orch.1` — `69d7920`

- `[x]` **X6** TUI transcript wraps long log lines instead of clipping them
  Why: The transcript pane renders each log line as one unwrapped row, so long agent messages,
   tool results and commands are cut off at the pane edge and cannot be read in full.
  Shape: Wrap transcript lines to the pane width, keep scroll and image click hitboxes aligned
   with the wrapped rows, and let long messages, tool output and terminal command output be
   read across multiple rows.
  Done: The transcript wraps every line to the pane width, scrolling counts wrapped rows, image
   hitboxes stay on the right row, long text is fully readable in snapshots, and docs note the
   wrapped log pane.
  `files: app/src/tui.rs,README.md,man/man1/orch.1` — `1828cb5`

- `[x]` **X5** TUI prompt input gets a pi-like editor with cursor, editing and history
  Why: The prompt input only appends and deletes at the end: the cursor cannot move, edit words
   or lines, or browse previous prompts, unlike pi's editor.
  Shape: Give the TUI input a real editor state with a cursor, line and word movement,
   delete/backspace/delete-word/kill-to-line/yank, home/end, multi-line up/down and prompt
   history on up/down at the boundaries, plus Ctrl+C clear/quit and Ctrl+D exit/delete; keep
   the existing wrapped multi-line render and keep the cursor row visible.
  Done: The input supports cursor movement, word/line deletion, yank, multi-line navigation,
   prompt history with draft restore, Ctrl+C/Ctrl+D behavior and backslash-Enter newline; tests
   cover editing, history and rendering, README and man page list the keys.
  `files: app/src/tui.rs,README.md,man/man1/orch.1` — `ef6fe9c`

- `[x]` **X4** TUI reports a queued prompt and how to steer or abort
  Why: Sending a prompt to a busy stream queues it until the running turn ends, but the TUI
   only clears the error: the owner saw no sign the message was queued rather than delivered,
   thought the model ignored 'stop', and had to abort.
  Shape: When the supervisor answers a prompt with outcome queued, show a banner notice that
   the prompt waits for the turn and name Ctrl+S steer and x abort; show short notices for
   steered, aborted and idle outcomes; make the input hint say Enter queues while the selected
   stream is working.
  Done: Prompt outcome queued shows a notice naming the queued prompt and steer/abort keys,
   steered/aborted/idle outcomes report themselves, the busy-stream input hint mentions
   queueing, tests cover the responses and snapshot, and docs mention the outcome feedback.
  `files: app/src/tui.rs,README.md,man/man1/orch.1` — `f87fb66`

- `[x]` **X3** Model picker scrolls to keep the selection visible
  Why: The model picker lists every model in a fixed overlay without a window: moving the
   cursor past the visible rows leaves the selection off-screen and the list cannot be
   scrolled.
  Shape: Render a window of models around the cursor inside the picker popup, keep the selected
   row visible on j/k and PgDn/PgUp/Home/End, and show the cursor position and total in the
   title.
  Done: A catalog longer than the picker window scrolls with the selection, the title shows
   cursor/total, PgDn/PgUp/Home/End move without losing the selection, tests render a long
   catalog, and README and man page name the keys.
  `files: app/src/tui.rs,README.md,man/man1/orch.1` — `fe28f6c`

- `[x]` **X2** TUI prompt input wraps and accepts multiple lines
  Why: The prompt input is a single fixed 3-line field: long text is clipped horizontally and a
   prompt cannot contain line breaks, so the owner cannot see or write a multi-line
   instruction.
  Shape: In input mode wrap the text across as many rows as the terminal allows, grow the input
   area up to a cap, insert newlines with Shift+Enter, Alt+Enter, Ctrl+J or bracketed paste,
   and keep the cursor tail visible while scrolling long text.
  Done: Input mode wraps long lines, grows and scrolls its box, accepts multi-line text and
   pasted newlines, Enter still sends and Ctrl+S still steers; tests cover wrapping, newlines
   and the render; README and man page name the keys.
  `files: app/src/tui.rs,README.md,man/man1/orch.1` — `fe116a0`

- `[x]` **B10** Start a fresh stream session from the TUI
  Why: Starting a fresh session for a stream required running orch new-session from a terminal
   in the project directory; in the TUI the owner cannot clear a stream's context and
   transcript.
  Shape: Add n in the TUI: it opens a centered confirmation popup for the selected stream
   (y/Enter confirm, anything else cancels) and sends new_session over the socket as the
   person; the existing SessionReset event then clears the log, usage and status.
  Done: n asks to confirm a new session for the selected stream, y/Enter sends the new_session
   command, Esc cancels, tests and TUI docs cover the key.
  `files: app/src/tui.rs,README.md,man/man1/orch.1` — `6279614`

- `[x]` **B9** Let the terminal select and copy text in the log pane
  Why: The TUI captures the mouse for image clicks, so dragging over the log pane cannot select
   text in the terminal and the owner cannot copy log lines.
  Shape: Add a select/copy mode toggled with s: it releases terminal mouse capture so the
   terminal's native drag selection and copy shortcut work in the log pane, shows a hint line
   while active, and restores mouse capture (image clicks) on the next press.
  Done: s toggles mouse capture on and off, the hint names selection/copy while active, image
   clicks work only while capture is on, tests and docs cover the key.
  `files: app/src/tui.rs,README.md,man/man1/orch.1` — `af72867`

- `[x]` **D5** Coalesce chief wake events while it is busy and stop it polling after send_prompt
  Why: In the chief log after D3, a long chief turn that prompted two streams still polled
   status/log 14 times with a bash sleep, and the two streams settling during that turn queued
   two wake prompts that became two extra turns re-reading the same results.
  Shape: Hold supervisor wake events for the chief while it is busy and deliver them as one
   merged [supervisor] prompt when the chief settles idle; journal and send once. Tell the
   chief in its system prompt to end its turn after send_prompt instead of polling for the
   result.
  Done: Wake events during a busy chief turn make no extra prompt calls and merge into one
   prompt on settle; the prompt tells the chief to end after send_prompt; tests cover
   coalescing, docs and ADR updated.
  `files: crates,app/src/chief.rs,README.md,man/man1/orch.1,docs/decisions` — `8fb5591`

- `[x]` **D4** Grant the chief stream its orch MCP tools without per-tool pi permission prompts
  Why: On a pi install with the permission-system extension every orch MCP tool call is an ask,
   so the owner has to approve list_streams, get_stream_log, send_prompt and the others for the
   chief session one by one.
  Shape: When the pi backend launches the chief stream it also writes the project permission
   config in the chief workdir allowing the orch MCP server, and passes --approve so that
   project config is trusted for the chief run; ordinary streams keep their tools excluded and
   their permissions untouched. Existing fields in the target config are preserved; a malformed
   file is refused without writing.
  Done: A chief launch writes or updates the chief workdir's pi permission config with
   permission.mcp.orch=allow, preserves other fields, passes --approve, leaves mcp.json
   handling intact, and a fake-pi test pins the config and args.
  `files: crates/orch-backend-pi/src/pi.rs,README.md` — `30dfb73`

- `[x]` **D3** The supervisor wakes the chief with prompts on significant stream events instead of polling
  Why: The chief watches streams with an MCP wait_for_change tool: every tool return is a full
   LLM turn, so while any stream works the chief wakes on every agent event, pays a turn each
   time (~350 micros, 1.3k context tokens) and grows its session context without bound.
  Shape: Drop the wait_for_change tool and watch_state polling. The supervisor sends the chief
   a short prompt when another stream settles idle after a turn, asks for a permission or
   crashes; it names the stream and says to inspect with the read tools, act or notify_owner,
   and end the turn. Chief wake prompts are journaled under supervisor; the chief prompt
   describes event-driven watching instead of polling; map, README, man and an ADR record the
   boundary.
  Done: No wait_for_change tool is listed or implemented; a fake worker TurnEnded, Permission
   or Exited makes the supervisor send one prompt to the configured chief (and a stream's own
   events or an intermediate queued-prompt turn do not); supervisor, MCP and chief prompt tests
   cover it; docs and plan gate are green.
  `files: crates,app/src,README.md,man/man1/orch.1,docs/decisions` — `187f521`

- `[x]` **C10** Allow chief settings without an explicit chief stream row
  Why: An existing config should be able to add a chief settings block with stream chief
   without also hand-editing a chief stream row; serve can create the default chief stream.
  Shape: Allow config `chief` object to name stream chief even when streams lacks it, and let
   chief::ensure create the default chief stream in .orch/chief for that key; keep missing
   non-chief keys an error.
  Done: Config with chief.stream=chief and no chief row parses; serve/ensure creates the chief
   stream using the first stream backend/model in .orch/chief; missing custom chief keys still
   error; tests and cargo xtask plan are green.
  `files: crates,app/src` — `62cef5b`

- `[x]` **B8** Separate chief in the stream list and color started lines
  Why: In the stream list the chief blends with normal workers, and started lines look the same
   as other transcript entries.
  Shape: Draw a muted horizontal divider line above the chief stream card in the left list;
   give started: lines their own palette color (prefix and detail), both in truecolor and
   system palettes.
  Done: The stream list separates the chief with a visible rule above its card; started lines
   use a distinct color; snapshot/style tests cover both; cargo test and cargo xtask plan are
   green.
  `files: app/src,README.md` — `0036796`

- `[x]` **C9** Add new_session resetting a stream context like pi /new
  Why: The owner asked for new sessions equivalent to pi /new: at minimum the agent context is
   reset, and the chief should be able to start a fresh session after a stream finishes work.
  Shape: Add AgentSession::new_session (pi sends RPC new_session and refreshes state),
   Supervisor/socket/CLI/MCP new_session commands that refuse while working, reset the stream
   usage/event ring and archive+clear its log, reset resume token/status, persist the snapshot
   and broadcast SessionReset; MCP requires confirmed:true and journals the chief actor.
  Done: pi new_session resets context via RPC; supervisor new_session clears usage/events/log
   (archives old log), keeps config and journal, refuses working/crashed streams; CLI and MCP
   (confirmed) expose it; TUI clears the transcript on SessionReset; tests cover backend,
   supervisor, socket/MCP, CLI and TUI; cargo test and cargo xtask plan are green.
  `files: crates,app/src,README.md` — `300ca18`

- `[x]` **C8** Chief role prompt, project policy and watch/notify tools
  Why: The chief stream currently has tools but no role instructions, no project-level
   permission policy or rules, no way to watch changes, and no explicit notice to attract the
   owner when it delegates a question.
  Shape: Add chief settings in orch.json (instructions, permission_policy ask|auto,
   permission_rules), inject a generated chief system prompt through
   LaunchSpec/--append-system-prompt, add MCP tools wait_for_change, get_last_message and
   notify_owner, and a socket notify command with a Notice supervisor event shown in the TUI
   banner.
  Done: Chief launches receive role/tool/policy instructions; project settings carry
   instructions/policy/rules and policy ask refuses self-answering; wait_for_change,
   get_last_message and notify_owner work over the socket; notices are journaled, broadcast and
   shown in the TUI banner; tests and cargo xtask plan are green.
  `files: crates,app/src,README.md` — `eaed111`

- `[x]` **C7** Show image paths in the log and open them on click
  Why: When an agent reads an image, pi shows the image attachment; the Orch console drops the
   image block and the owner cannot tell which image was read or open it.
  Shape: Add AgentEvent::Image { path } from pi tool_execution_end image results using the path
   from the matching tool_execution_start args; show a highlighted image path line in the TUI
   transcript, enable mouse capture and open the path with xdg-open when clicked; keep raw
   image data out of events/logs.
  Done: pi image tool results emit an Image event with the resolved absolute path and a safe
   summary; protocol, logs and TUI show the image path line highlighted; clicking the path
   opens it with the system opener; tests cover pi path extraction, protocol round-trip, TUI
   hitbox click and snapshot line; cargo test and cargo xtask plan are green.
  `files: crates,app/src` — `82639b5`

- `[x]` **B7** Add a --system-colors flag for the TUI palette
  Why: The owner wants the current truecolor palette as the default but also a flag to follow
   the terminal theme ANSI colors.
  Shape: Introduce a Palette with truecolor (current RGB constants) and system (indexed ANSI
   colors); TuiApp holds the palette; orch tui gets --system-colors (default stays truecolor)
   and passes it through; usage/status/popup/prefix styles all read the palette.
  Done: Default TUI keeps the current truecolor RGB colors; orch tui --system-colors uses
   indexed system colors for all panes and transcript prefixes; help/man/README document the
   flag; tests pin both palettes; cargo test and cargo xtask plan are green.
  `files: app/src,README.md` — `e566326`

- `[x]` **C6** Show token, cache, cost and context usage metrics in the TUI
  Why: The console shows only status, model and workdir, not the token, cache, cost and context
   usage the owner sees in pi footer.
  Shape: Carry a generic AgentEvent::Usage from backend message usage, aggregate a UsageSummary
   in the stream runtime (totals, latest cache-hit rate, context tokens/window,
   auto-compaction), persist it in snapshots and StreamView, and render a metrics line in the
   TUI bottom info area formatted like up-input down-output Rcache CH% cost percent/window
   (auto).
  Done: pi message_end usage becomes a Usage event with context window and auto-compaction from
   get_state; supervisor aggregates and persists it; socket StreamView exposes usage; TUI shows
   up/down/R/W/CH/cost/context metrics for the selected stream and updates live; tests cover
   parsing, protocol, restart persistence and snapshot metrics; cargo test and cargo xtask plan
   are green.
  `files: crates,app/src` — `4e8cf89`

- `[x]` **B6** Use truecolor RGB palette and color transcript prefixes
  Why: The kitty theme maps ANSI colors 0-15 to muted pastels so the console looks monochrome,
   and transcript prefixes all read alike.
  Shape: Use explicit truecolor RGB colors for statuses, cards, borders, banners, inbox, picker
   and popup; color each transcript prefix (agent, tool call, tool result ok/error, permission,
   failed, exited, started) its own bright RGB color with the rest of the line in readable
   light text.
  Done: The TUI uses RGB colors independent of the terminal's ANSI palette; transcript prefixes
   have distinct colors and separate spans; style and snapshot tests pin the RGB colors and
   prefix text; README explains the truecolor palette; cargo test and cargo xtask plan are
   green.
  `files: app/src,README.md` — `7791157`

- `[x]` **B5** Move stream model to the info line and brighten stream status colors
  Why: The left stream cards repeat the provider/model on every row instead of showing the
   selected stream's profile in the info line, and status colors are too muted to tell working,
   waiting and finished streams apart.
  Shape: Remove model/provider from the left stream cards; show the selected stream's label,
   status, model (provider/model) and workdir in the bottom info line; brighten status colors
   to LightYellow for working, LightRed for waiting, LightGreen for idle/finished, LightMagenta
   for crashed and LightCyan for resuming, coloring the whole stream card head/activity.
  Done: Left stream cards no longer show provider/model; the bottom info line shows the
   selected stream's model/provider; working/waiting/idle cards use distinct bright colors;
   snapshot and style tests cover the layout and colors; cargo test and cargo xtask plan are
   green.
  `files: app/src,README.md` — `844a539`

- `[x]` **B4** Highlight the focused TUI pane on Tab
  Why: Pressing Tab moves focus between streams, log and permissions, but only the small banner
   text changes, so the owner cannot see which pane is active.
  Shape: Give the focused pane a bright bold yellow border and a star title marker (* Streams,
   * Stream ... — transcript, * Permissions (N)); keep the banner focus word and add the Tab
   hint.
  Done: The focused pane border and title marker change on every Tab, the driven snapshot
   asserts streams/log/permissions titles switch focus, README describes it, cargo test and
   cargo xtask plan are green.
  `files: app/src,README.md` — `9fb40a8`

- `[x]` **B3** Show a permission request popup with the full question and options
  Why: A waiting permission request is easy to miss in the inbox line and long
   questions/options are clipped, so the owner did not see what was asked or what to press.
  Shape: Render a prominent Permission Required popup over the console whenever a request is
   waiting: stream, request id, full title and multiline detail, numbered options, and the
   one-key answer footer; keep Esc/normal keys working.
  Done: A waiting request shows a centered popup with the question, detail, numbered options
   and key hints; the driven snapshot asserts the popup text appears for a request and
   disappears after answering; cargo test and cargo xtask plan are green.
  `files: app/src,README.md` — `5545d90`

- `[x]` **C5** Orch creates the chief stream and wires its MCP tools automatically
  Why: The chief agent works only after the owner manually adds a chief stream to orch.json and
   an orch entry to pi's mcp.json, which is exactly the setup friction the end goal should not
   have.
  Shape: orch init adds a chief stream and config.chief by default (opt out with --no-chief) in
   .orch/chief; orch serve ensures a chief stream exists for old configs, marks it chief in
   SupervisorConfig and passes a ToolServer to its launch; the pi backend writes/updates the
   orch entry in pi's mcp.json for the chief launch and hides orch MCP tools on ordinary
   streams with --exclude-tools.
  Done: orch init writes a chief stream plus chief reference; orch serve adds a default chief
   stream when old config lacks one; only the chief stream gets the orch ToolServer and pi
   mcp.json is updated automatically (preserving existing servers); ordinary pi streams exclude
   mcp__orch__*; tests cover config, init, pi config update and supervisor launch;
   docs/tests/plan green.
  `files: app/src,crates,PROJECT.md` — `bf623b4`

- `[x]` **B2** Color-code the TUI and guide permission answers
  Why: The console is monochrome, so stream cards blur together and transcript events and a
   waiting permission request are hard to tell apart at a glance.
  Shape: Color-code TUI panes: status colors and selected card highlight on the left, per-event
   colors in the transcript (messages, tool calls/results, permissions, failures, exits),
   colored permission inbox and model picker; show a bold permission-waiting banner with
   one-key instructions when the queue is non-empty and accept session-allow options with f.
  Done: Stream cards, transcript events, inbox and picker use distinct styles; a waiting
   permission request shows an instruction banner and answering shortcuts cover pi's
   Yes/session/No options; driven snapshot and style tests pass; cargo test and cargo xtask
   plan are green.
  `files: app/src,README.md` — `367f1be`

- `[x]` **X1** install script must build as the user and sudo only the install
  Why: Running scripts/install.sh under sudo builds with root's rustup environment, which has
   no default toolchain, so cargo fails before installing anything.
  Shape: Build the release binary as the invoking user and elevate only the directory/file
   install steps for a non-writable prefix; refuse a whole-script sudo run with a sentence
   pointing at running it without sudo.
  Done: Running ./scripts/install.sh as a user builds with the user's cargo and uses sudo only
   for /usr/local installs; sudo ./scripts/install.sh refuses with a clear sentence; --user
   still needs no privileges; script tests, README, cargo test and cargo xtask plan are green.
  `files: scripts,README.md` — `f9269b3`

- `[x]` **C4** Add an install script for the release binary and man page
  Why: Installing by hand means repeating the release build, copying the binary and remembering
   the man page location.
  Shape: Add scripts/install.sh: cargo build --release, install target/release/orch into
   /usr/local/bin and man/man1/orch.1 into /share/man/man1; --user selects ~/.local, --prefix
   and PREFIX override the root, --no-build skips cargo, and permission errors explain sudo
   versus --user.
  Done: scripts/install.sh builds the release binary and installs orch and its man page into
   the chosen local prefix, with --help, --user, --prefix, --no-build and clear permission
   hints; README and map mention it; shell syntax and a temp-prefix install are checked; cargo
   test and cargo xtask plan are green.
  `files: scripts,README.md` — `300c719`

- `[x]` **C3** orch ships a man page and orch man displays it
  Why: The help printed by orch help is a short usage line; people expect a manual page with
   flags, config, TUI keys and runtime files.
  Shape: Add man/man1/orch.1 roff manual and an orch man subcommand that displays it through
   man -l, with a --print fallback for tests and non-man environments.
  Done: orch man shows the manual page through man, orch man --print prints the embedded roff,
   man/man1/orch.1 is usable with MANPATH=./man man orch, help lists man, README explains both,
   tests and cargo xtask plan are green.
  `files: app/src,README.md` — `3022454`

- `[x]` **C2** orch init builds orch.json from git worktrees or explicit workdirs
  Why: Setting up a workspace by hand means listing every worktree and repeating the same
   provider/model.
  Shape: Add orch init: discover git worktrees via git worktree list --porcelain, prompt for
   provider/model when not passed as flags, and write orch.json; --workdir <key>=<path>
   (repeatable) skips git discovery; refuse to overwrite without --force.
  Done: orch init writes a valid orch.json with one stream per worktree/branch and asks for
   provider/model; --workdir builds streams without reading git; existing config is refused
   unless --force; README/USAGE and tests cover it; cargo test and cargo xtask plan are green.
  `files: app/src,PROJECT.md` — `bdc7f9a`

- `[x]` **D2** A stream survives a supervisor restart: its record and log are on disk, and the stream reattaches or relaunches its agent
  Why: Closing the console must not kill the agents, and restarting the supervisor (an update,
   a crash) must not lose which streams existed, what they were doing or the permission
   decisions already made (ADR 0001).
  Shape: The supervisor writes each stream's config snapshot, last status and an append-only
   event journal under .orch/; on start it rebuilds the list, marks streams whose agent process
   is gone, and relaunches them through their backend with their model profile; the console
   shows a stream as resuming until its first event; a stream whose workdir no longer exists is
   reported as a named error and not dropped silently.
  Done: After a supervisor restart, two streams are listed again with their labels, models and
   logs; an agent that can resume resumes, one that cannot is relaunched, and the task note
   records which pi mode does which; a decision from the permission journal survives the
   restart; a missing workdir is a named error while the other streams work; cargo test and
   cargo xtask plan are green.
  `files: crates,app/src/main.rs,PROJECT.md` — `cede642`

- `[x]` **B1** orch tui is the terminal console: streams on one side, the selected stream's log and chat, the permission inbox and the model switch
  Why: The owner's window: one place to watch every agent, talk to each and answer every
   request instead of switching terminals.
  Shape: ratatui and crossterm over the socket client: a stream list with key, label, status,
   model and last activity; the selected stream's transcript with tool calls and results; an
   input line for prompt/steer and abort; a permission inbox listing open requests across
   streams with allow-once/allow-for-stream/deny answered in one keypress; a model picker
   calling set_model; reconnect banner when the supervisor is absent; j/k navigation and
   scrolling the log.
  Done: With orch serve running, orch tui lists streams and updates their status live;
   selecting a stream shows its events and sends a prompt; a permission request appears in the
   inbox and answering unblocks the stream; switching the model shows on the card; closing and
   reopening orch tui loses nothing; the interface builds with cargo build and is verified by a
   driven terminal snapshot or a live run noted in the note; cargo test and cargo xtask plan
   are green.
  `files: app/src,crates,app,Cargo.toml` — `b751fea`

- `[x]` **D1** The chief agent watches all streams through supervisor commands exposed as MCP tools, read-only first, and acts only after confirmation
  Why: The owner's end goal: a chief agent that follows the process, the queue and the helpers
   while never having a private path into a stream.
  Shape: Add an MCP surface over the supervisor client with list_streams, get_stream_status,
   get_stream_log and answer_permission/send_prompt (the latter two only with a confirmation
   step); a config entry launches the chief agent as an ordinary stream through a backend; its
   tools map one-to-one to socket commands; every action it takes appears in the journal with
   who answered.
  Done: A scripted chief agent drives a fake supervisor through list_streams and
   get_stream_status and explains the board; send_prompt and answer_permission are refused
   without confirmation and pass with it, with one journal record; the chief agent uses no path
   except the socket API; cargo test and cargo xtask plan are green.
  `files: crates,app/src/main.rs,PROJECT.md` — `92eb3ac`

- `[x]` **C1** A stream's model and provider are its config profile: any backend model can be chosen per stream, switched at run time
  Why: The owner has one provider today and wants any model or provider later without code
   changes.
  Shape: A stream profile in the config carries backend, provider and model; the supervisor
   passes provider/model at launch and on set_model; the backend exposes the available models
   (pi: get_available_models) and names its providers; a model change is refused with the
   backend's reason and never silently keeps the old one; unknown provider or model is a config
   error naming the stream.
  Done: Two streams configured with different providers/models run side by side; orch prompt
   plus a model switch takes effect on the next turn; an unavailable model is refused with its
   reason; the profile round-trips in the config file and a missing optional provider is valid;
   cargo test and cargo xtask plan are green.
  `files: crates,app/src/main.rs,PROJECT.md` — `cd6587d`

- `[x]` **A4** Every permission question from every agent lands in one supervisor queue, and an answer is validated and journaled before the agent is unblocked
  Why: One inbox replaces approval dialogs scattered across terminals, and one audited answer
   path is what the chief agent will also use (ADR 0003).
  Shape: The supervisor keeps open PermissionRequests per stream; answer_permission names
   stream, request id and option and is refused unless it matches an open request and one
   offered option (PermissionRequest::accepts); the decision is appended to .orch/journal.jsonl
   (who answered, choice, time) before the backend is unblocked; cancelling or restarting
   clears a stream's open requests with a named reason.
  Done: Requests from two streams show as waiting in one list; an answer to the wrong stream,
   wrong id or an invented option is refused and changes nothing; an accepted answer unblocks
   only its stream and appends one journal record; a cancelled request is refused as stale;
   cargo test and cargo xtask plan are green.
  `files: crates,app/src/main.rs` — `f3fe176`

- `[x]` **A3** The supervisor serves its state and commands on a local Unix socket, and a CLI client proves the loop from another process
  Why: Clients must reach the supervisor and nothing else (ADR 0001); the socket is the one
   door the console and the chief agent will use.
  Shape: JSONL on a Unix socket: client commands with an id (list_streams, subscribe, get_log,
   prompt, steer, abort, set_model, answer_permission), responses matching the id, and pushed
   events with a stream key and sequence number; orch serve runs the supervisor, orch status
   and orch prompt <stream> <text> are the first CLI clients; a missing socket fails with a
   sentence that says to run orch serve; reconnecting resubscribes.
  Done: With orch serve running, orch status prints each stream's status and model, orch prompt
   works from a second terminal and its events arrive in order; two clients can watch one
   stream; a wrong command or bad record is a named error and the server keeps serving; cargo
   test and cargo xtask plan are green.
  `files: crates,app/src/main.rs` — `90d0c05`

- `[x]` **A2** pi is the first backend: the trait AgentBackend/AgentSession and an adapter over a child pi --mode rpc in the stream worktree
  Why: Every agent program must be replaceable behind one trait (ADR 0002); pi speaks JSONL on
   stdin/stdout in RPC mode, the documented integration path.
  Shape: Define the backend traits and LaunchSpec in orch-core or a crates/orch-backend crate;
   implement PiRpc: spawn pi --mode rpc with the stream's workdir, provider and model, strict
   JSONL framing on a byte reader split on LF, commands prompt, steer, abort, set_model and
   extension_ui_response, and map session events to AgentEvent; an extension_ui_request dialog
   becomes PermissionRequest; a failed spawn and an unexpected exit become Failed/Exited.
  Done: A recorded fixture of pi RPC records replays through PiRpc into the documented
   AgentEvent sequence, including a permission dialog and its answer and a process exit; the pi
   name appears in no module outside the adapter; launching a real pi is a manual check noted
   in the task note; cargo test and cargo xtask plan are green.
  `files: crates,app/src/main.rs` — `9e35cc4`

- `[x]` **A1** A stream record is owned by one supervisor: its config row, status, model and recent events are queryable, and two streams move independently over a fake backend
  Why: The first promise is one owner for all stream state (ADR 0001). Built against a fake
   backend first, so the state machine is tested before any agent program's wire is involved
   (ADR 0002).
  Shape: Add a crates/orch-supervisor crate: StreamSpec from a small workspace config (key,
   workdir, backend, model profile), StreamRuntime (status, session handle, bounded event
   ring), Supervisor with add_stream, send(Prompt|Steer|Abort), set_model, answer, subscribe,
   and a FakeBackend test double; status transitions Idle, Working, WaitingForPermission,
   Crashed; a crashed session keeps its exit code and can be restarted; no socket yet.
  Done: A supervisor over the fake backend moves two streams independently through idle,
   working, waiting and idle; a prompt during a turn is steered or queued by name; status
   reflects each stream; a crashed session is reported with its exit code and restarts; a test
   proves one stream's blocked turn does not block the other; cargo test and cargo xtask plan
   are green.
  `files: crates,app/src/main.rs` — `7356f39`

