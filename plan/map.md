# Map

One row per feature: where it lives and the anchor to grep for. Before reading a large file, find
the feature here and read the range around its anchor. The plan gate does not check this file; a
stale row is a defect the reader fixes.

| Feature | Where | Notes |
|---|---|---|
| Stream key, status and model choice | `crates/orch-core/src/lib.rs` (`StreamKey`, `Status`, `ModelChoice`) | validated once at the edge; no I/O |
| Agent events and permission records | `crates/orch-core/src/lib.rs` (`AgentEvent`, `PermissionRequest`, `PermissionAnswer`, `PermissionRequest::accepts`) | the one vocabulary every backend normalises into; an answer names its request and an offered option |
| JSON value, parser and serializer | `crates/orch-core/src/json.rs` (`Json`, `Json::parse`, `Json::to_json_string`) | strict syntax, duplicate keys refused, depth capped; shared by config, backend wire and socket records |
| JSONL framing | `crates/orch-core/src/jsonl.rs` (`JsonlReader`, `LineError`) | splits only on LF, strips an optional CR, caps a record at 4 MiB, refuses invalid UTF-8 |
| Stream config and workspace config parsing | `crates/orch-supervisor/src/config.rs` (`StreamSpec`, `WorkspaceConfig`) | stream row is key, workdir, optional label, backend and model profile; unknown fields refused (ADR 0005); `to_json_string`/`save` round-trip the profile with an absent optional provider |
| Backend boundary and fake double | `crates/orch-backend/src/backend.rs` (`AgentBackend`, `AgentSession`, `EventSink`, `LaunchSpec`, `ModelCatalog`), `fake.rs` (`FakeBackend`, `FakeControl`, `FakeCall`) | agent program wire stays below the trait (ADR 0002); `available_models` reports providers and models; the fake advances only on test-emitted events |
| First agent backend (pi RPC) | `crates/orch-backend-pi/src/pi.rs` (`PiRpc`, `PiSession`) | the only module that names pi: spawns `pi --mode rpc`, maps records to `AgentEvent` and extension dialogs to `PermissionRequest`; answers `get_available_models` and waits for the `set_model` response reason |
| Stream runtime and event ring | `crates/orch-supervisor/src/runtime.rs` (`StreamRuntime`, `EventRing`, `StreamView`, `LoggedEvent`) | status, session handle, pending prompts and bounded recent events of one stream |
| Permission queue and journal | `crates/orch-supervisor/src/journal.rs` (`Journal`), `supervisor.rs` (`OpenPermission`, `Supervisor::open_permissions`, `answer_by`), `runtime.rs` (`clear_open_permissions`, `closed_reason`) | one queue across streams; accepted answers append `.orch/journal.jsonl` before the backend is unblocked; abort, exit, turn end and restart clear open requests with named stale reasons |
| Supervisor commands and state machine | `crates/orch-supervisor/src/supervisor.rs` (`Supervisor`, `SendCommand`, `SendOutcome`, `SupervisorEvent`) | one loop thread owns every stream; `add_stream`, `send`, `set_model`, `answer`, `open_permissions`, `restart`, `subscribe` |
| Socket wire protocol | `crates/orch-supervisor/src/protocol.rs` (`ok_response`, `error_response`, `supervisor_event_to_json`, `agent_event_to_json`, `stream_view_to_json`, `open_permission_to_json`, `model_catalog_to_json`) | JSONL records: requests with `id`, matching responses, pushed events with stream key and agent sequence number; `list_permissions` and `answer_permission` carry the queue; `list_models` reports the backend catalog |
| Socket server and client | `crates/orch-supervisor/src/server.rs` (`SocketServer`), `client.rs` (`SocketClient`) | one JSONL connection per client on the supervisor's Unix socket; `subscribe` pushes events; reconnect resubscribes; missing socket names `orch serve`; `get_stream_status`, `get_stream_log` and `send_prompt` map the chief's tool names one-to-one |
| Chief agent MCP surface | `crates/orch-mcp/src/lib.rs` (`McpServer`, `run_stdio`), `app/src/main.rs` (`run_mcp`) | JSON-RPC stdio tools over `SocketClient` only; mutations require `confirmed: true` and are journaled under the chief actor |
| Terminal console | `app/src/tui.rs` (`TuiApp`, `run`, `Action`, `RequestTag`) | ratatui/crossterm state machine over `SocketClient`: stream cards, transcript, one-keypress permission inbox, model picker, reconnect banner, j/k navigation; driven TestBackend snapshot test |
| Binary usage and subcommands | `app/src/main.rs` (`USAGE`, `main`, `run_serve`, `run_status`, `run_prompt`, `run_permissions`, `run_answer`, `run_models`, `run_model`, `run_mcp`, `run_tui`) | `serve` owns the supervisor socket and journal, `status`/`prompt`/`permissions`/`answer`/`models`/`model`/`mcp`/`tui` are clients |
| Plan host | `xtask/src/main.rs` (`workspace_root`, `root_of`) | resolves the checkout the command runs in; all plan verbs come from `state-contract` |
| Plan gate | `state-contract/src/lib.rs` (`check`, `check_text`, `analyze`) | this repository's development plan gate, a copy of the generic crate (ADR 0004, `plan/debt.md`); `orch` does not depend on it |
