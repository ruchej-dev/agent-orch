//! `orch`: the terminal console over several agent streams.
//!
//! The supervisor (`orch serve`) owns the agent processes and stream state; the CLI clients
//! (`orch status`, `orch prompt`) talk to it through the local Unix socket and nothing else. The
//! terminal client (`orch tui`) is built by a later task.

#![forbid(unsafe_code)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable
)]

mod chief;
mod init;
mod man;
mod tui;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use orch_backend_pi::PiRpc;
use orch_core::json::Json;
use orch_core::{AgentEvent, StreamKey};
use orch_supervisor::protocol::{
    agent_event_from_json, model_catalog_from_json, open_permission_from_json, stream_view_from_json,
};
use orch_supervisor::{SocketClient, SocketServer, Supervisor, SupervisorConfig, WorkspaceConfig};

/// One line about the program, printed by `--version` and the help.
const VERSION: &str = concat!("orch ", env!("CARGO_PKG_VERSION"));

const USAGE: &str = "\
usage: orch <command>

commands:
  init [options]                              write orch.json from git worktrees or --workdir rows
  serve [--config <path>] [--socket <path>]   run the supervisor that owns the agent streams
  status [--socket <path>]                    print each stream's status and model
  prompt [--socket <path>] <stream> <text>    send a prompt and print its events
  permissions [--socket <path>]               list every open permission request across streams
  answer [--socket <path>] <stream> <id> <choice>   answer one open permission request
  new-session [--socket <path>] <stream>      start a fresh agent session in one stream (resets context)
  models [--socket <path>] <stream>           list the providers and models the stream's backend offers
  model [--socket <path>] <stream> <model> [--provider <name>]   switch the stream's model profile
  mcp [--socket <path>] [--actor <name>] [--permission-policy ask|auto]   serve the supervisor commands as MCP tools for the chief agent
  tui [--system-colors] [--socket <path>]     open the terminal console against a running supervisor
  man [--print]                               show the manual page through man (--print prints it raw)
  help                                        print this text
";

const DEFAULT_CONFIG: &str = "orch.json";
const DEFAULT_SOCKET: &str = ".orch/orch.sock";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("help" | "--help" | "-h") => print!("{USAGE}"),
        Some("--version" | "-V") => println!("{VERSION}"),
        Some("init") => finish(init::run(&args[1..])),
        Some("serve") => finish(run_serve(&args[1..])),
        Some("status") => finish(run_status(&args[1..])),
        Some("prompt") => finish(run_prompt(&args[1..])),
        Some("permissions") => finish(run_permissions(&args[1..])),
        Some("answer") => finish(run_answer(&args[1..])),
        Some("new-session") => finish(run_new_session(&args[1..])),
        Some("models") => finish(run_models(&args[1..])),
        Some("model") => finish(run_model(&args[1..])),
        Some("mcp") => finish(run_mcp(&args[1..])),
        Some("tui") => finish(run_tui(&args[1..])),
        Some("man") => finish(man::run(&args[1..])),
        Some(other) => {
            eprintln!("orch: unknown command `{other}`\n\n{USAGE}");
            std::process::exit(2);
        }
        None => {
            eprint!("{USAGE}");
            std::process::exit(2);
        }
    }
}

fn finish(result: Result<(), String>) {
    if let Err(message) = result {
        eprintln!("orch: {message}");
        std::process::exit(1);
    }
}

fn default_socket() -> PathBuf {
    PathBuf::from(DEFAULT_SOCKET)
}

fn run_serve(args: &[String]) -> Result<(), String> {
    let mut config_path = None;
    let mut socket_path = None;
    let mut index = 0;
    while index < args.len() {
        match args.get(index).map(String::as_str) {
            Some("--config") => {
                let value = args.get(index + 1).ok_or("`--config` needs a path")?;
                config_path = Some(PathBuf::from(value));
                index += 2;
            }
            Some("--socket") => {
                let value = args.get(index + 1).ok_or("`--socket` needs a path")?;
                socket_path = Some(PathBuf::from(value));
                index += 2;
            }
            Some(other) => return Err(format!("`serve` does not take `{other}`\n\n{USAGE}")),
            None => break,
        }
    }
    let config_path = config_path.unwrap_or_else(|| PathBuf::from(DEFAULT_CONFIG));
    let root = config_path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let socket_path = socket_path.unwrap_or_else(|| root.join(DEFAULT_SOCKET));
    let abs_socket = std::path::absolute(&socket_path).unwrap_or_else(|_| socket_path.clone());
    let mut workspace = WorkspaceConfig::load(&config_path).map_err(|error| error.0)?;
    let root_abs = std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf());
    let chief_key = chief::ensure(&mut workspace, &root_abs)
        .map_err(|error| format!("cannot prepare the chief stream: {error}"))?;
    let state_dir = root.join(".orch");
    let exe = std::env::current_exe().map_err(|error| format!("cannot locate the orch executable: {error}"))?;
    let chief_instructions = chief::system_prompt(&workspace);
    let tool_server = orch_supervisor::ToolServer {
        name: orch_supervisor::TOOL_SERVER_NAME.to_owned(),
        command: exe,
        args: vec![
            "mcp".to_owned(),
            "--socket".to_owned(),
            abs_socket.to_string_lossy().into_owned(),
            "--actor".to_owned(),
            "chief-agent".to_owned(),
            "--permission-policy".to_owned(),
            workspace.chief_permission_policy.word().to_owned(),
        ],
    };
    let config = SupervisorConfig {
        journal: Some(state_dir.join("journal.jsonl")),
        state_dir: Some(state_dir),
        chief: Some(chief_key),
        tool_server: Some(tool_server),
        chief_instructions: Some(chief_instructions),
        ..SupervisorConfig::default()
    };
    let supervisor = Arc::new(Supervisor::with_config(config).map_err(|error| error.0)?);
    supervisor.register(Box::new(PiRpc::new())).map_err(|error| error.0)?;
    let restored = supervisor.list_streams().map_err(|error| error.0)?;
    for spec in &workspace.streams {
        if !restored.iter().any(|view| view.key == spec.key) {
            supervisor.add_stream(spec.clone()).map_err(|error| error.0)?;
        }
    }
    let views = supervisor.list_streams().map_err(|error| error.0)?;
    let server = SocketServer::start(&socket_path, Arc::clone(&supervisor)).map_err(|error| error.0)?;
    eprintln!("orch: serving {} stream(s) on {}", views.len(), server.path().display());
    loop {
        std::thread::park();
    }
}

fn run_status(args: &[String]) -> Result<(), String> {
    let mut socket_path = None;
    let mut index = 0;
    while index < args.len() {
        match args.get(index).map(String::as_str) {
            Some("--socket") => {
                let value = args.get(index + 1).ok_or("`--socket` needs a path")?;
                socket_path = Some(PathBuf::from(value));
                index += 2;
            }
            Some(other) => return Err(format!("`status` does not take `{other}`\n\n{USAGE}")),
            None => break,
        }
    }
    let socket_path = socket_path.unwrap_or_else(default_socket);
    let mut client = SocketClient::connect(&socket_path).map_err(|error| error.0)?;
    let result =
        client.request(Json::object(vec![("command", Json::string("list_streams"))])).map_err(|error| error.0)?;
    let streams = result
        .get("streams")
        .and_then(Json::as_array)
        .ok_or("the supervisor's `list_streams` response has no `streams` array")?;
    if streams.is_empty() {
        println!("no streams");
        return Ok(());
    }
    for stream in streams {
        let view = stream_view_from_json(stream).map_err(|error| error.0)?;
        let model = match &view.model.provider {
            Some(provider) => format!("{provider}/{}", view.model.model),
            None => view.model.model.clone(),
        };
        let mut line = format!("{:<12} {:<8} {}", view.key.as_str(), view.status.word(), model);
        if let Some(label) = &view.label {
            line.push_str(&format!("  ({label})"));
        }
        line.push_str(&format!("  {}", view.workdir.display()));
        if let Some(code) = view.exit_code {
            line.push_str(&format!("  exit {code}"));
        }
        if !view.open_permissions.is_empty() {
            line.push_str(&format!("  permissions {}", view.open_permissions.len()));
        }
        if let Some(resources) = view.resources {
            let cpu = match resources.cpu_tenths {
                Some(tenths) => format!("{}.{}%", tenths / 10, tenths % 10),
                None => "…".to_owned(),
            };
            line.push_str(&format!("  CPU {cpu}  RAM {}M", resources.memory_bytes / (1024 * 1024)));
        }
        println!("{line}");
    }
    Ok(())
}

fn run_prompt(args: &[String]) -> Result<(), String> {
    let mut socket_path = None;
    let mut words: Vec<&str> = Vec::new();
    let mut index = 0;
    while index < args.len() {
        match args.get(index).map(String::as_str) {
            Some("--socket") => {
                let value = args.get(index + 1).ok_or("`--socket` needs a path")?;
                socket_path = Some(PathBuf::from(value));
                index += 2;
            }
            Some(other) if other.starts_with("--") => {
                return Err(format!("`prompt` does not take `{other}`\n\n{USAGE}"));
            }
            Some(other) => {
                words.push(other);
                index += 1;
            }
            None => break,
        }
    }
    if words.len() != 2 {
        return Err(format!("`prompt` needs a stream key and a prompt text\n\n{USAGE}"));
    }
    let stream_text = words.first().copied().unwrap_or_default();
    let text = words.get(1).copied().unwrap_or_default();
    let key = StreamKey::new(stream_text).map_err(|error| error.0)?;
    let socket_path = socket_path.unwrap_or_else(default_socket);
    let mut client = SocketClient::connect(&socket_path).map_err(|error| error.0)?;
    client.subscribe().map_err(|error| error.0)?;
    let result = client
        .request(Json::object(vec![
            ("command", Json::string("prompt")),
            ("stream", Json::string(key.as_str())),
            ("text", Json::string(text)),
        ]))
        .map_err(|error| error.0)?;
    let outcome = result.get("outcome").and_then(Json::as_str).unwrap_or("started");
    let turns_needed = if outcome == "queued" { 2 } else { 1 };
    let mut turns_ended = 0usize;
    loop {
        let event = client.next_event().map_err(|error| error.0)?;
        if event.get("kind").and_then(Json::as_str) != Some("agent") {
            continue;
        }
        if event.get("stream").and_then(Json::as_str) != Some(key.as_str()) {
            continue;
        }
        let event_json = event.get("event").ok_or("an agent event record is missing `event`")?;
        let agent_event = agent_event_from_json(event_json).map_err(|error| error.0)?;
        print_agent_event(&key, &agent_event);
        match agent_event {
            AgentEvent::TurnEnded => {
                turns_ended = turns_ended.saturating_add(1);
                if turns_ended >= turns_needed {
                    return Ok(());
                }
            }
            AgentEvent::Exited { .. } => {
                return Err(format!("stream `{key}` exited before the turn ended"));
            }
            _ => {}
        }
    }
}

fn run_permissions(args: &[String]) -> Result<(), String> {
    let socket_path = parse_socket_only(args, "permissions")?.unwrap_or_else(default_socket);
    let mut client = SocketClient::connect(&socket_path).map_err(|error| error.0)?;
    let result =
        client.request(Json::object(vec![("command", Json::string("list_permissions"))])).map_err(|error| error.0)?;
    let permissions = result
        .get("permissions")
        .and_then(Json::as_array)
        .ok_or("the supervisor's `list_permissions` response has no `permissions` array")?;
    if permissions.is_empty() {
        println!("no open permissions");
        return Ok(());
    }
    for permission in permissions {
        let open = open_permission_from_json(permission).map_err(|error| error.0)?;
        let mut line = format!(
            "{:<12} {:<10} {} [{}]",
            open.stream.as_str(),
            open.request.id,
            open.request.title,
            open.request.options.join(", ")
        );
        if !open.request.detail.is_empty() {
            line.push_str(&format!("  {}", open.request.detail));
        }
        println!("{line}");
    }
    Ok(())
}

fn run_answer(args: &[String]) -> Result<(), String> {
    let (socket_path, words) = parse_socket_with_words(args, "answer")?;
    if words.len() != 3 {
        return Err(format!("`answer` needs a stream key, a request id and a choice\n\n{USAGE}"));
    }
    let stream_text = words.first().copied().unwrap_or_default();
    let request_id = words.get(1).copied().unwrap_or_default();
    let choice = words.get(2).copied().unwrap_or_default();
    let key = StreamKey::new(stream_text).map_err(|error| error.0)?;
    let socket_path = socket_path.unwrap_or_else(default_socket);
    let mut client = SocketClient::connect(&socket_path).map_err(|error| error.0)?;
    client
        .request(Json::object(vec![
            ("command", Json::string("answer_permission")),
            ("stream", Json::string(key.as_str())),
            ("request_id", Json::string(request_id)),
            ("choice", Json::string(choice)),
        ]))
        .map_err(|error| error.0)?;
    println!("answered `{request_id}` on `{key}`: {choice}");
    Ok(())
}

fn run_new_session(args: &[String]) -> Result<(), String> {
    let (socket_path, words) = parse_socket_with_words(args, "new-session")?;
    if words.len() != 1 {
        return Err(format!("`new-session` needs a stream key\n\n{USAGE}"));
    }
    let stream_text = words.first().copied().unwrap_or_default();
    let key = StreamKey::new(stream_text).map_err(|error| error.0)?;
    let socket_path = socket_path.unwrap_or_else(default_socket);
    let mut client = SocketClient::connect(&socket_path).map_err(|error| error.0)?;
    client
        .request(Json::object(vec![("command", Json::string("new_session")), ("stream", Json::string(key.as_str()))]))
        .map_err(|error| error.0)?;
    println!("started a new session in `{key}`");
    Ok(())
}

fn run_models(args: &[String]) -> Result<(), String> {
    let (socket_path, words) = parse_socket_with_words(args, "models")?;
    if words.len() != 1 {
        return Err(format!("`models` needs a stream key\n\n{USAGE}"));
    }
    let stream_text = words.first().copied().unwrap_or_default();
    let key = StreamKey::new(stream_text).map_err(|error| error.0)?;
    let socket_path = socket_path.unwrap_or_else(default_socket);
    let mut client = SocketClient::connect(&socket_path).map_err(|error| error.0)?;
    let result = client
        .request(Json::object(vec![("command", Json::string("list_models")), ("stream", Json::string(key.as_str()))]))
        .map_err(|error| error.0)?;
    let catalog = model_catalog_from_json(&result).map_err(|error| error.0)?;
    println!(
        "{}: providers: {}",
        key,
        if catalog.providers.is_empty() { "none".to_owned() } else { catalog.providers.join(", ") }
    );
    if catalog.models.is_empty() {
        println!("{}: no models reported", key);
    }
    for model in &catalog.models {
        match &model.provider {
            Some(provider) => println!("{key}: {provider}/{}", model.model),
            None => println!("{key}: {}", model.model),
        }
    }
    Ok(())
}

fn run_model(args: &[String]) -> Result<(), String> {
    let mut socket_path = None;
    let mut provider = None;
    let mut words: Vec<&str> = Vec::new();
    let mut index = 0;
    while index < args.len() {
        match args.get(index).map(String::as_str) {
            Some("--socket") => {
                let value = args.get(index + 1).ok_or("`--socket` needs a path")?;
                socket_path = Some(PathBuf::from(value));
                index += 2;
            }
            Some("--provider") => {
                let value = args.get(index + 1).ok_or("`--provider` needs a name")?;
                provider = Some(value.to_owned());
                index += 2;
            }
            Some(other) if other.starts_with("--") => {
                return Err(format!("`model` does not take `{other}`\n\n{USAGE}"));
            }
            Some(other) => {
                words.push(other);
                index += 1;
            }
            None => break,
        }
    }
    if words.len() != 2 {
        return Err(format!("`model` needs a stream key and a model name\n\n{USAGE}"));
    }
    let stream_text = words.first().copied().unwrap_or_default();
    let model = words.get(1).copied().unwrap_or_default();
    let key = StreamKey::new(stream_text).map_err(|error| error.0)?;
    let socket_path = socket_path.unwrap_or_else(default_socket);
    let mut client = SocketClient::connect(&socket_path).map_err(|error| error.0)?;
    let mut request = vec![
        ("command".to_owned(), Json::string("set_model")),
        ("stream".to_owned(), Json::string(key.as_str())),
        ("model".to_owned(), Json::string(model)),
    ];
    if let Some(provider) = provider {
        request.push(("provider".to_owned(), Json::string(provider)));
    }
    let result = client.request(Json::Object(request)).map_err(|error| error.0)?;
    let name = result.get("model").and_then(|model| model.get("model")).and_then(Json::as_str).unwrap_or(model);
    let provider = result.get("model").and_then(|model| model.get("provider")).and_then(Json::as_str);
    match provider {
        Some(provider) => println!("{key}: model set to {provider}/{name}"),
        None => println!("{key}: model set to {name}"),
    }
    Ok(())
}

fn run_tui(args: &[String]) -> Result<(), String> {
    let mut socket_path = None;
    let mut system_colors = false;
    let mut index = 0;
    while index < args.len() {
        match args.get(index).map(String::as_str) {
            Some("--socket") => {
                let value = args.get(index + 1).ok_or("`--socket` needs a path")?;
                socket_path = Some(PathBuf::from(value));
                index += 2;
            }
            Some("--system-colors") => {
                system_colors = true;
                index += 1;
            }
            Some(other) => return Err(format!("`tui` does not take `{other}`\n\n{USAGE}")),
            None => break,
        }
    }
    let socket_path = socket_path.unwrap_or_else(default_socket);
    tui::run(socket_path, system_colors)
}

fn run_mcp(args: &[String]) -> Result<(), String> {
    let mut socket_path = None;
    let mut actor = orch_mcp::DEFAULT_ACTOR.to_owned();
    let mut allow_answers = true;
    let mut index = 0;
    while index < args.len() {
        match args.get(index).map(String::as_str) {
            Some("--socket") => {
                let value = args.get(index + 1).ok_or("`--socket` needs a path")?;
                socket_path = Some(PathBuf::from(value));
                index += 2;
            }
            Some("--actor") => {
                let value = args.get(index + 1).ok_or("`--actor` needs a name")?;
                if value.trim().is_empty() {
                    return Err("`--actor` must not be empty".to_owned());
                }
                actor = value.to_owned();
                index += 2;
            }
            Some("--permission-policy") => {
                let value = args.get(index + 1).ok_or("`--permission-policy` needs `ask` or `auto`")?;
                allow_answers = match value.as_str() {
                    "ask" => false,
                    "auto" => true,
                    other => return Err(format!("`--permission-policy` takes `ask` or `auto`, not `{other}`")),
                };
                index += 2;
            }
            Some(other) => return Err(format!("`mcp` does not take `{other}`\n\n{USAGE}")),
            None => break,
        }
    }
    let socket_path = socket_path.unwrap_or_else(default_socket);
    orch_mcp::run_stdio(socket_path, actor, allow_answers)
}

fn parse_socket_only(args: &[String], command: &str) -> Result<Option<PathBuf>, String> {
    let (socket, words) = parse_socket_with_words(args, command)?;
    if let Some(other) = words.first() {
        return Err(format!("`{command}` does not take `{other}`\n\n{USAGE}"));
    }
    Ok(socket)
}

fn parse_socket_with_words<'a>(args: &'a [String], command: &str) -> Result<(Option<PathBuf>, Vec<&'a str>), String> {
    let mut socket_path = None;
    let mut words = Vec::new();
    let mut index = 0;
    while index < args.len() {
        match args.get(index).map(String::as_str) {
            Some("--socket") => {
                let value = args.get(index + 1).ok_or("`--socket` needs a path")?;
                socket_path = Some(PathBuf::from(value));
                index += 2;
            }
            Some(other) if other.starts_with("--") => {
                return Err(format!("`{command}` does not take `{other}`\n\n{USAGE}"));
            }
            Some(other) => {
                words.push(other);
                index += 1;
            }
            None => break,
        }
    }
    Ok((socket_path, words))
}

fn print_agent_event(key: &StreamKey, event: &AgentEvent) {
    match event {
        AgentEvent::Started { detail } => println!("{key}: started: {detail}"),
        AgentEvent::Message { text } => println!("{key}: message: {text}"),
        AgentEvent::ToolCall { name, summary } => println!("{key}: tool call {name}: {summary}"),
        AgentEvent::ToolResult { name, ok, summary } => {
            let status = if *ok { "ok" } else { "error" };
            println!("{key}: tool result {name} {status}: {summary}");
        }
        AgentEvent::Permission(request) => {
            println!("{key}: permission {}: {} [{}]", request.id, request.title, request.options.join(", "));
        }
        AgentEvent::TurnEnded => println!("{key}: turn ended"),
        AgentEvent::Usage(usage) => println!(
            "{key}: usage: input {} output {} cache read {} cache write {} total {} cost ${}.{:03}",
            usage.input,
            usage.output,
            usage.cache_read,
            usage.cache_write,
            usage.total_tokens,
            usage.cost_micros / 1_000_000,
            (usage.cost_micros % 1_000_000) / 1000
        ),
        AgentEvent::Image { path } => println!("{key}: image: {path}"),
        AgentEvent::Command { command, exclude_from_context } => {
            println!("{key}: command: {}{command}", if *exclude_from_context { "!! " } else { "" });
        }
        AgentEvent::CommandOutput { text } => println!("{key}: command output:\n{text}"),
        AgentEvent::CommandFinished { exit_code, cancelled } => {
            if *cancelled {
                println!("{key}: command cancelled");
            } else {
                match exit_code {
                    Some(code) => println!("{key}: command exited (code {code})"),
                    None => println!("{key}: command finished"),
                }
            }
        }
        AgentEvent::Failed { message } => println!("{key}: failed: {message}"),
        AgentEvent::Exited { code } => match code {
            Some(code) => println!("{key}: exited (code {code})"),
            None => println!("{key}: exited"),
        },
    }
}
