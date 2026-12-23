//! The terminal console: streams on the left, the selected stream's transcript on the right, the
//! permission inbox and the input line below, and a model picker overlay.
//!
//! The console is only a client: it reads and mutates state through the supervisor's Unix socket
//! (`SocketClient`) and renders what the supervisor reports. A background thread owns the subscribed
//! connection and pushes supervisor events into the UI loop; a second client connection sends
//! commands, so closing the console leaves every agent running and reopening it reloads the board.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant};

use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event, KeyCode,
    KeyEvent, KeyEventKind, KeyModifiers, KeyboardEnhancementFlags, MouseButton, MouseEventKind,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode, supports_keyboard_enhancement,
};
use orch_core::json::Json;
use orch_core::{AgentEvent, ModelChoice, ResourceUsage, Status, StreamKey, UsageSummary};
use orch_supervisor::protocol::{
    chief_access_from_json, logged_event_from_json, model_catalog_from_json, model_from_json,
    open_permission_from_json, permission_rules_to_json, resource_usage_from_json, stream_view_from_json,
    tasks_from_json,
};
use orch_supervisor::{
    ChiefAccess, LoggedEvent, OpenPermission, PermissionRules, SocketClient, StreamView, Task, TaskStatus,
};
use ratatui::Frame;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Wrap};

const COLOR_TEXT: Color = Color::Rgb(235, 238, 234);
const COLOR_DIM: Color = Color::Rgb(160, 172, 162);
const COLOR_MUTED: Color = Color::Rgb(105, 120, 110);
const COLOR_GREEN: Color = Color::Rgb(95, 235, 140);
const COLOR_IDLE: Color = Color::Rgb(95, 235, 140);
const COLOR_WORKING: Color = Color::Rgb(255, 200, 55);
const COLOR_WAITING: Color = Color::Rgb(255, 80, 90);
const COLOR_CRASHED: Color = Color::Rgb(255, 85, 225);
const COLOR_RESUMING: Color = Color::Rgb(80, 210, 255);
const COLOR_SLEEPING: Color = Color::Rgb(125, 128, 124);
const COLOR_CYAN: Color = Color::Rgb(90, 205, 255);
const COLOR_MODEL: Color = Color::Rgb(110, 200, 255);
const COLOR_YELLOW: Color = Color::Rgb(255, 210, 65);
const COLOR_RED: Color = Color::Rgb(255, 85, 95);
const COLOR_EXITED: Color = Color::Rgb(235, 110, 255);
const COLOR_AGENT: Color = Color::Rgb(105, 235, 145);
const COLOR_TOOL_CALL: Color = Color::Rgb(85, 200, 255);
const COLOR_TOOL_OK: Color = Color::Rgb(255, 205, 85);
const COLOR_TOOL_ERR: Color = Color::Rgb(255, 85, 90);
const COLOR_PERMISSION: Color = Color::Rgb(255, 150, 65);
const COLOR_FAILED: Color = Color::Rgb(255, 80, 90);
const COLOR_SELECTED_BG: Color = Color::Rgb(36, 62, 78);
const COLOR_FOCUS_BORDER: Color = Color::Rgb(255, 210, 65);
const COLOR_UNFOCUSED_BORDER: Color = Color::Rgb(80, 92, 84);
const COLOR_IMAGE: Color = Color::Rgb(255, 150, 230);
const COLOR_STARTED: Color = Color::Rgb(120, 170, 225);
const COLOR_USER_BG: Color = Color::Rgb(28, 58, 78);
const COLOR_CHIEF_BG: Color = Color::Rgb(26, 58, 44);
const COLOR_CODE_BG: Color = Color::Rgb(32, 38, 46);
const COLOR_CODE_FG: Color = Color::Rgb(222, 232, 238);

const INPUT_CHAR_LIMIT: usize = 32_000;
const INPUT_MAX_ROWS: usize = 8;
const SLASH_MENU_MAX_ROWS: usize = 6;
const CLIPBOARD_CHAR_LIMIT: usize = 1_000_000;
const COLLAPSE_LINE_THRESHOLD: usize = 6;
const NARROW_TERMINAL_WIDTH: u16 = 80;
const INBOX_MAX_CONTENT_ROWS: usize = 8;
const TASKS_NARROW_WIDTH: u16 = 14;
const TASKS_EXPANDED_MIN_WIDTH: u16 = 24;
const TASKS_EXPANDED_MAX_WIDTH: u16 = 40;
const TASKS_MIN_WIDTH: u16 = 10;
const TASKS_MAX_WIDTH: u16 = 60;
const TASKS_WIDTH_STEP: u16 = 2;
const STREAMS_DEFAULT_PERCENT: u16 = 32;
const STREAMS_DEFAULT_WITH_TASKS_PERCENT: u16 = 38;
const STREAMS_MIN_PERCENT: u16 = 15;
const STREAMS_MAX_PERCENT: u16 = 70;
const STREAMS_WIDTH_STEP: u16 = 2;

struct SlashCommand {
    name: &'static str,
    args: &'static str,
    description: &'static str,
}

const SLASH_COMMANDS: &[SlashCommand] = &[
    SlashCommand {
        name: "model",
        args: "[provider/model]",
        description: "Choose a model or switch the selected stream's model",
    },
    SlashCommand {
        name: "thinking",
        args: "[level]",
        description: "Choose or set the selected stream's thinking level",
    },
    SlashCommand {
        name: "group",
        args: "[name]",
        description: "Assign the selected stream to a group, or clear its group",
    },
    SlashCommand {
        name: "tasks",
        args: "[narrow|expanded|hidden]",
        description: "Cycle or set the chief's task sidebar (narrow, expanded or hidden)",
    },
    SlashCommand {
        name: "reasoning",
        args: "",
        description: "Open the live model reasoning overlay for the selected stream",
    },
    SlashCommand {
        name: "access",
        args: "",
        description: "Show the chief effective access policy and permission rules",
    },
    SlashCommand { name: "new", args: "", description: "Start a fresh session for the selected stream" },
    SlashCommand { name: "abort", args: "", description: "Abort the selected stream's running turn" },
    SlashCommand { name: "wake", args: "", description: "Start the selected sleeping stream's agent process" },
    SlashCommand { name: "sleep", args: "", description: "Stop the selected stream's agent process" },
    SlashCommand {
        name: "select",
        args: "",
        description: "Enter or leave the modal log cursor and visual select mode",
    },
    SlashCommand { name: "zoom", args: "", description: "Toggle zooming the focused pane to the full body" },
    SlashCommand { name: "refresh", args: "", description: "Reload streams, permissions and the selected log" },
    SlashCommand { name: "supervisor", args: "", description: "Open the supervisor panel (start/reload/restart/stop)" },
    SlashCommand {
        name: "stop-supervisor",
        args: "",
        description: "Stop the supervisor after confirmation, leaving no background process",
    },
    SlashCommand { name: "help", args: "", description: "Open the full keyboard help overlay (?)" },
    SlashCommand { name: "quit", args: "", description: "Quit the console" },
];

#[derive(Clone, Debug)]
struct Palette {
    text: Color,
    user_bg: Color,
    chief_bg: Color,
    code_bg: Color,
    code_fg: Color,
    dim: Color,
    muted: Color,
    green: Color,
    idle: Color,
    working: Color,
    waiting: Color,
    crashed: Color,
    resuming: Color,
    sleeping: Color,
    cyan: Color,
    model: Color,
    yellow: Color,
    red: Color,
    exited: Color,
    agent: Color,
    tool_call: Color,
    tool_ok: Color,
    tool_err: Color,
    image: Color,
    started: Color,
    permission: Color,
    failed: Color,
    selected_bg: Color,
    focus_border: Color,
    unfocused_border: Color,
}

impl Palette {
    fn truecolor() -> Self {
        Self {
            text: COLOR_TEXT,
            user_bg: COLOR_USER_BG,
            chief_bg: COLOR_CHIEF_BG,
            code_bg: COLOR_CODE_BG,
            code_fg: COLOR_CODE_FG,
            dim: COLOR_DIM,
            muted: COLOR_MUTED,
            green: COLOR_GREEN,
            idle: COLOR_IDLE,
            working: COLOR_WORKING,
            waiting: COLOR_WAITING,
            crashed: COLOR_CRASHED,
            resuming: COLOR_RESUMING,
            sleeping: COLOR_SLEEPING,
            cyan: COLOR_CYAN,
            model: COLOR_MODEL,
            yellow: COLOR_YELLOW,
            red: COLOR_RED,
            exited: COLOR_EXITED,
            agent: COLOR_AGENT,
            tool_call: COLOR_TOOL_CALL,
            tool_ok: COLOR_TOOL_OK,
            tool_err: COLOR_TOOL_ERR,
            image: COLOR_IMAGE,
            started: COLOR_STARTED,
            permission: COLOR_PERMISSION,
            failed: COLOR_FAILED,
            selected_bg: COLOR_SELECTED_BG,
            focus_border: COLOR_FOCUS_BORDER,
            unfocused_border: COLOR_UNFOCUSED_BORDER,
        }
    }

    fn system() -> Self {
        Self {
            text: Color::White,
            user_bg: Color::DarkGray,
            chief_bg: Color::DarkGray,
            code_bg: Color::DarkGray,
            code_fg: Color::White,
            dim: Color::Gray,
            muted: Color::DarkGray,
            green: Color::Green,
            idle: Color::Green,
            working: Color::Yellow,
            waiting: Color::Red,
            crashed: Color::Magenta,
            resuming: Color::Cyan,
            sleeping: Color::DarkGray,
            cyan: Color::Cyan,
            model: Color::Cyan,
            yellow: Color::Yellow,
            red: Color::Red,
            exited: Color::Magenta,
            agent: Color::Green,
            tool_call: Color::Cyan,
            tool_ok: Color::Yellow,
            tool_err: Color::Red,
            image: Color::Magenta,
            started: Color::Blue,
            permission: Color::Yellow,
            failed: Color::Red,
            selected_bg: Color::Blue,
            focus_border: Color::Yellow,
            unfocused_border: Color::DarkGray,
        }
    }

    /// Renders terminal command output with ANSI SGR colors mapped to the terminal's own palette.
    fn task_status_color(&self, status: TaskStatus) -> Color {
        match status {
            TaskStatus::Queued => self.cyan,
            TaskStatus::Active => self.yellow,
            TaskStatus::Done => self.green,
            TaskStatus::Cancelled => self.red,
        }
    }

    fn command_output_lines(&self, text: &str) -> Vec<Line<'static>> {
        let default_style = Style::default();
        let mut rows: Vec<Vec<(char, Style)>> = Vec::new();
        let mut line: Vec<(char, Style)> = Vec::new();
        let mut style = default_style;
        let mut chars = text.chars().peekable();
        while let Some(ch) = chars.next() {
            match ch {
                '\n' => rows.push(std::mem::take(&mut line)),
                '\r' => {
                    if chars.peek() != Some(&'\n') {
                        line.clear();
                    }
                }
                '\t' => {
                    let spaces = 8usize.saturating_sub(line.len() % 8);
                    for _ in 0..spaces {
                        line.push((' ', style));
                    }
                }
                '\u{8}' => {
                    line.pop();
                }
                '\u{1b}' => skip_ansi_escape(&mut chars, &mut style, default_style),
                c if c < ' ' || c == '\u{7f}' => {}
                c => line.push((c, style)),
            }
        }
        if !line.is_empty() || rows.is_empty() {
            rows.push(line);
        }
        rows.iter().map(|cells| styled_line_from_cells(cells)).collect()
    }

    fn status_color(&self, status: Status) -> Color {
        match status {
            Status::Idle => self.idle,
            Status::Working => self.working,
            Status::WaitingForPermission => self.waiting,
            Status::Crashed => self.crashed,
            Status::Resuming => self.resuming,
            Status::Sleeping => self.sleeping,
        }
    }

    fn pane_border_style(&self, focused: bool) -> Style {
        if focused {
            Style::default().fg(self.focus_border).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(self.unfocused_border)
        }
    }

    fn message_lines(&self, text: &str, chief: bool, width: usize) -> Vec<Line<'static>> {
        let prefix = if chief { format!("{CHIEF_ICON} ") } else { "agent: ".to_owned() };
        let prefix_chars = prefix.chars().count();
        let content_width = width.saturating_sub(prefix_chars).max(4);
        let mut lines = render_markdown(text, self, content_width);
        if lines.is_empty() {
            lines.push(Line::default());
        }
        let prefix_style = Style::default().fg(self.agent).add_modifier(Modifier::BOLD);
        if let Some(first) = lines.first_mut() {
            first.spans.insert(0, Span::styled(prefix, prefix_style));
        }
        if chief {
            for line in &mut lines {
                for span in &mut line.spans {
                    if span.style.bg.is_none() {
                        span.style = span.style.bg(self.chief_bg);
                    }
                    span.style = span.style.add_modifier(Modifier::BOLD);
                }
            }
        }
        lines
    }

    fn event_lines(&self, event: &AgentEvent, chief: bool) -> Vec<Line<'static>> {
        self.event_lines_with_width(event, chief, 80)
    }

    fn event_lines_with_width(&self, event: &AgentEvent, chief: bool, width: usize) -> Vec<Line<'static>> {
        match event {
            AgentEvent::Started { detail } => {
                vec![prefixed("started: ".to_owned(), self.started, detail.clone(), self.started)]
            }
            AgentEvent::Message { text } => self.message_lines(text, chief, width),
            AgentEvent::Prompt { sent_by, text } => {
                if sent_by == "person" {
                    let mut lines = render_markdown(text, self, width);
                    if lines.is_empty() {
                        lines.push(Line::default());
                    }
                    for line in &mut lines {
                        for span in &mut line.spans {
                            if span.style.bg.is_none() {
                                span.style = span.style.bg(self.user_bg);
                            }
                            span.style = span.style.add_modifier(Modifier::BOLD);
                        }
                    }
                    lines
                } else {
                    let prefix = format!("{sent_by}: ");
                    text.lines().map(|part| prefixed(prefix.clone(), self.cyan, part.to_owned(), self.text)).collect()
                }
            }
            AgentEvent::ToolCall { name, summary } => {
                vec![prefixed(format!("{TOOL_ICON} {name}: "), self.tool_call, summary.clone(), self.text)]
            }
            AgentEvent::ToolResult { name, ok, summary } => {
                if *ok {
                    vec![prefixed(format!("{TOOL_ICON} {name} ok: "), self.tool_ok, summary.clone(), self.text)]
                } else {
                    vec![prefixed(format!("{TOOL_ICON} {name} error: "), self.tool_err, summary.clone(), self.text)]
                }
            }
            AgentEvent::Permission(request) => vec![prefixed(
                format!("permission {}: ", request.id),
                self.permission,
                format!("{} [{}]", request.title, request.options.join(", ")),
                self.text,
            )],
            AgentEvent::TurnEnded => vec![Line::styled("— turn ended —", Style::default().fg(self.muted))],
            AgentEvent::Usage(_) => Vec::new(),
            AgentEvent::ThinkingLevelChanged { level } => {
                vec![Line::styled(format!("— thinking level: {level} —"), Style::default().fg(self.muted))]
            }
            AgentEvent::Image { path } => vec![Line::from(vec![
                Span::styled(
                    "image: ".to_owned(),
                    Style::default().fg(self.image).add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
                ),
                Span::styled(path.clone(), Style::default().fg(self.image).add_modifier(Modifier::UNDERLINED)),
            ])],
            AgentEvent::Command { command, .. } => vec![Line::from(vec![
                Span::styled("$ ".to_owned(), Style::default().fg(self.yellow).add_modifier(Modifier::BOLD)),
                Span::styled(command.clone(), Style::default().fg(self.text)),
            ])],
            AgentEvent::CommandOutput { text } => self.command_output_lines(text),
            AgentEvent::CommandFinished { exit_code, cancelled } => {
                if *cancelled {
                    vec![Line::styled("— command cancelled —", Style::default().fg(self.muted))]
                } else {
                    match exit_code {
                        Some(0) | None => {
                            vec![Line::styled("— command finished —", Style::default().fg(self.muted))]
                        }
                        Some(code) => {
                            vec![Line::styled(format!("— command exited {code} —"), Style::default().fg(self.failed))]
                        }
                    }
                }
            }
            AgentEvent::Reasoning { text } => {
                vec![prefixed("thinking: ".to_owned(), self.muted, text.clone(), self.dim)]
            }
            AgentEvent::Failed { message } => {
                vec![prefixed("failed: ".to_owned(), self.failed, message.clone(), self.text)]
            }
            AgentEvent::Exited { code } => {
                let rest = match code {
                    Some(code) => format!("(code {code})"),
                    None => String::new(),
                };
                vec![prefixed("exited ".to_owned(), self.exited, rest, self.text)]
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    Streams,
    Log,
    Tasks,
    Inbox,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TasksPanel {
    Hidden,
    Narrow,
    Expanded,
}

impl TasksPanel {
    fn cycle(self) -> Self {
        match self {
            Self::Hidden => Self::Narrow,
            Self::Narrow => Self::Expanded,
            Self::Expanded => Self::Hidden,
        }
    }

    fn from_word(word: &str) -> Option<Self> {
        match word {
            "hidden" => Some(Self::Hidden),
            "narrow" => Some(Self::Narrow),
            "expanded" => Some(Self::Expanded),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum StreamRow {
    Group(String),
    Stream(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Normal,
    Input,
    Search,
    ModelPicker,
    ThinkingPicker,
}

const THINKING_LEVELS: &[&str] = &["off", "minimal", "low", "medium", "high", "xhigh", "max"];

#[derive(Clone, Debug, PartialEq, Eq)]
struct PickerState {
    key: StreamKey,
    providers: Vec<String>,
    models: Vec<ModelChoice>,
    query: String,
    cursor: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ThinkingPickerState {
    key: StreamKey,
    levels: Vec<String>,
    current: Option<String>,
    query: String,
    cursor: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingPermissionAnswer {
    open: OpenPermission,
    choice: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum AccessConfirm {
    Policy(String),
    ResetOverrides,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AccessWizardMode {
    Add,
    Remove,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AccessWizardStep {
    Kind,
    Action,
    Pattern,
}

struct AccessWizard {
    mode: AccessWizardMode,
    step: AccessWizardStep,
    kind: Option<String>,
    action: Option<String>,
    pattern: InputEditor,
    remove_cursor: usize,
    pending: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LastPermissionAnswer {
    stream: StreamKey,
    request_id: String,
    choice: String,
    actor: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LogVisualKind {
    Char,
    Line,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LogVisual {
    anchor_row: usize,
    anchor_col: usize,
    kind: LogVisualKind,
}

/// The explicit modal cursor over the rendered transcript used by select/copy mode.
#[derive(Clone, Debug, PartialEq, Eq)]
struct LogCursor {
    row: usize,
    col: usize,
    visual: Option<LogVisual>,
}

fn thinking_picker_filtered(picker: &ThinkingPickerState) -> Vec<&String> {
    let tokens: Vec<String> = picker.query.split_whitespace().map(|token| token.to_lowercase()).collect();
    if tokens.is_empty() {
        return picker.levels.iter().collect();
    }
    picker.levels.iter().filter(|level| tokens.iter().all(|token| level.to_lowercase().contains(token))).collect()
}

fn picker_filtered(picker: &PickerState) -> Vec<&ModelChoice> {
    let tokens: Vec<String> = picker.query.split_whitespace().map(|token| token.to_lowercase()).collect();
    if tokens.is_empty() {
        return picker.models.iter().collect();
    }
    picker
        .models
        .iter()
        .filter(|model| {
            let haystack = format_model(model).to_lowercase();
            tokens.iter().all(|token| haystack.contains(token))
        })
        .collect()
}

/// The prompt editor: multi-line text with a cursor, prompt history and a small kill buffer.
#[derive(Clone, Debug, Default)]
struct InputEditor {
    chars: Vec<char>,
    cursor: usize,
    history: Vec<String>,
    history_index: Option<usize>,
    history_draft: Option<Vec<char>>,
    kill: Vec<char>,
}

impl InputEditor {
    fn text(&self) -> String {
        self.chars.iter().collect()
    }

    fn text_before_cursor(&self) -> String {
        let cursor = self.cursor.min(self.chars.len());
        self.chars.iter().take(cursor).collect()
    }

    fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }

    fn clear(&mut self) {
        self.chars.clear();
        self.cursor = 0;
        self.exit_history();
    }

    #[cfg(test)]
    fn set_text(&mut self, text: &str) {
        self.chars = text.chars().take(INPUT_CHAR_LIMIT).collect();
        self.cursor = self.chars.len();
        self.exit_history();
    }

    fn exit_history(&mut self) {
        self.history_index = None;
        self.history_draft = None;
    }

    fn is_browsing_history(&self) -> bool {
        self.history_index.is_some()
    }

    fn line_col(&self) -> usize {
        let cursor = self.cursor.min(self.chars.len());
        self.chars.iter().take(cursor).rev().take_while(|ch| **ch != '\n').count()
    }

    fn char_before_cursor(&self) -> Option<char> {
        let cursor = self.cursor.min(self.chars.len());
        if cursor == 0 { None } else { self.chars.get(cursor.saturating_sub(1)).copied() }
    }

    fn insert_char(&mut self, ch: char) {
        if self.chars.len() >= INPUT_CHAR_LIMIT {
            return;
        }
        let cursor = self.cursor.min(self.chars.len());
        self.chars.insert(cursor, ch);
        self.cursor = cursor.saturating_add(1);
        self.exit_history();
    }

    fn insert_text(&mut self, text: &str) {
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let mut cursor = self.cursor.min(self.chars.len());
        for ch in normalized.chars() {
            if ch != '\n' && ch.is_control() {
                continue;
            }
            if self.chars.len() >= INPUT_CHAR_LIMIT {
                break;
            }
            self.chars.insert(cursor, ch);
            cursor = cursor.saturating_add(1);
        }
        self.cursor = cursor;
        self.exit_history();
    }

    fn backspace(&mut self) {
        let cursor = self.cursor.min(self.chars.len());
        if cursor == 0 {
            return;
        }
        self.chars.remove(cursor.saturating_sub(1));
        self.cursor = cursor.saturating_sub(1);
        self.exit_history();
    }

    fn delete_forward(&mut self) {
        let cursor = self.cursor.min(self.chars.len());
        if cursor >= self.chars.len() {
            return;
        }
        self.chars.remove(cursor);
        self.exit_history();
    }

    fn line_start_index(&self) -> usize {
        let cursor = self.cursor.min(self.chars.len());
        let mut start = 0;
        for (index, ch) in self.chars.iter().enumerate().take(cursor) {
            if *ch == '\n' {
                start = index.saturating_add(1);
            }
        }
        start
    }

    fn line_end_index(&self) -> usize {
        let cursor = self.cursor.min(self.chars.len());
        let mut end = self.chars.len();
        for (index, ch) in self.chars.iter().enumerate().skip(cursor) {
            if *ch == '\n' {
                end = index;
                break;
            }
        }
        end
    }

    fn move_left(&mut self) {
        self.cursor = self.cursor.min(self.chars.len()).saturating_sub(1);
    }

    fn move_right(&mut self) {
        let len = self.chars.len();
        self.cursor = self.cursor.min(len).saturating_add(1).min(len);
    }

    fn move_line_start(&mut self) {
        self.cursor = self.line_start_index();
    }

    fn move_line_end(&mut self) {
        self.cursor = self.line_end_index();
    }

    fn move_up(&mut self) -> bool {
        let cursor = self.cursor.min(self.chars.len());
        let line_start = self.line_start_index();
        if line_start == 0 {
            return false;
        }
        let prev_end = line_start.saturating_sub(1);
        let mut prev_start = 0;
        for (index, ch) in self.chars.iter().enumerate().take(prev_end) {
            if *ch == '\n' {
                prev_start = index.saturating_add(1);
            }
        }
        let col = cursor.saturating_sub(line_start);
        let prev_len = prev_end.saturating_sub(prev_start);
        self.cursor = prev_start.saturating_add(col.min(prev_len));
        true
    }

    fn move_down(&mut self) -> bool {
        let cursor = self.cursor.min(self.chars.len());
        let line_end = self.line_end_index();
        if line_end >= self.chars.len() {
            return false;
        }
        let line_start = self.line_start_index();
        let col = cursor.saturating_sub(line_start);
        let next_start = line_end.saturating_add(1);
        let mut next_end = self.chars.len();
        for (index, ch) in self.chars.iter().enumerate().skip(next_start) {
            if *ch == '\n' {
                next_end = index;
                break;
            }
        }
        let next_len = next_end.saturating_sub(next_start);
        self.cursor = next_start.saturating_add(col.min(next_len));
        true
    }

    fn is_word_char(ch: char) -> bool {
        ch.is_alphanumeric() || ch == '_'
    }

    fn move_word_left(&mut self) {
        let mut cursor = self.cursor.min(self.chars.len());
        while cursor > 0 {
            let Some(prev) = self.chars.get(cursor.saturating_sub(1)).copied() else {
                break;
            };
            if Self::is_word_char(prev) {
                break;
            }
            cursor = cursor.saturating_sub(1);
        }
        while cursor > 0 {
            let Some(prev) = self.chars.get(cursor.saturating_sub(1)).copied() else {
                break;
            };
            if !Self::is_word_char(prev) {
                break;
            }
            cursor = cursor.saturating_sub(1);
        }
        self.cursor = cursor;
    }

    fn move_word_right(&mut self) {
        let len = self.chars.len();
        let mut cursor = self.cursor.min(len);
        while cursor < len {
            let Some(next) = self.chars.get(cursor).copied() else {
                break;
            };
            if Self::is_word_char(next) {
                break;
            }
            cursor = cursor.saturating_add(1);
        }
        while cursor < len {
            let Some(next) = self.chars.get(cursor).copied() else {
                break;
            };
            if !Self::is_word_char(next) {
                break;
            }
            cursor = cursor.saturating_add(1);
        }
        self.cursor = cursor;
    }

    fn delete_word_backward(&mut self) {
        let end = self.cursor.min(self.chars.len());
        let mut start = end;
        while start > 0 {
            let Some(prev) = self.chars.get(start.saturating_sub(1)).copied() else {
                break;
            };
            if Self::is_word_char(prev) {
                break;
            }
            start = start.saturating_sub(1);
        }
        while start > 0 {
            let Some(prev) = self.chars.get(start.saturating_sub(1)).copied() else {
                break;
            };
            if !Self::is_word_char(prev) {
                break;
            }
            start = start.saturating_sub(1);
        }
        if start < end {
            self.kill = self.chars.drain(start..end).collect();
            self.cursor = start;
            self.exit_history();
        }
    }

    fn delete_word_forward(&mut self) {
        let start = self.cursor.min(self.chars.len());
        let len = self.chars.len();
        let mut end = start;
        while end < len {
            let Some(next) = self.chars.get(end).copied() else {
                break;
            };
            if Self::is_word_char(next) {
                break;
            }
            end = end.saturating_add(1);
        }
        while end < len {
            let Some(next) = self.chars.get(end).copied() else {
                break;
            };
            if !Self::is_word_char(next) {
                break;
            }
            end = end.saturating_add(1);
        }
        if start < end {
            self.kill = self.chars.drain(start..end).collect();
            self.exit_history();
        }
    }

    fn delete_to_line_start(&mut self) {
        let start = self.line_start_index();
        let end = self.cursor.min(self.chars.len());
        if start < end {
            self.kill = self.chars.drain(start..end).collect();
            self.cursor = start;
            self.exit_history();
        }
    }

    fn delete_to_line_end(&mut self) {
        let start = self.cursor.min(self.chars.len());
        let end = self.line_end_index();
        if start < end {
            self.kill = self.chars.drain(start..end).collect();
            self.exit_history();
        }
    }

    fn yank(&mut self) {
        if self.kill.is_empty() {
            return;
        }
        let kill = self.kill.clone();
        let mut cursor = self.cursor.min(self.chars.len());
        for ch in kill {
            if self.chars.len() >= INPUT_CHAR_LIMIT {
                break;
            }
            self.chars.insert(cursor, ch);
            cursor = cursor.saturating_add(1);
        }
        self.cursor = cursor;
        self.exit_history();
    }

    fn remember(&mut self, text: &str) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        self.history.retain(|entry| entry != trimmed);
        self.history.insert(0, trimmed.to_owned());
        if self.history.len() > 100 {
            self.history.truncate(100);
        }
        self.exit_history();
    }

    fn merge_history(&mut self, global: &[String]) {
        for entry in global {
            if self.history.len() >= 100 {
                break;
            }
            if !self.history.iter().any(|existing| existing == entry) {
                self.history.push(entry.clone());
            }
        }
        self.history.truncate(100);
        self.exit_history();
    }

    fn history_previous(&mut self) {
        if self.history.is_empty() {
            return;
        }
        let next = match self.history_index {
            None => Some(0),
            Some(index) if index.saturating_add(1) < self.history.len() => Some(index.saturating_add(1)),
            Some(_) => None,
        };
        let Some(next) = next else {
            return;
        };
        if self.history_index.is_none() {
            self.history_draft = Some(self.chars.clone());
        }
        self.history_index = Some(next);
        if let Some(entry) = self.history.get(next).cloned() {
            self.chars = entry.chars().take(INPUT_CHAR_LIMIT).collect();
            self.cursor = self.chars.len();
        }
    }

    fn history_next(&mut self) {
        let Some(index) = self.history_index else {
            return;
        };
        if index == 0 {
            self.history_index = None;
            if let Some(draft) = self.history_draft.take() {
                self.chars = draft;
                self.cursor = self.chars.len();
            }
            return;
        }
        let next = index.saturating_sub(1);
        if let Some(entry) = self.history.get(next).cloned() {
            self.chars = entry.chars().take(INPUT_CHAR_LIMIT).collect();
            self.cursor = self.chars.len();
            self.history_index = Some(next);
        }
    }
}

/// The request a TUI action was made for, so the response updates the right pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestTag {
    ListStreams,
    ListPermissions,
    ListTasks,
    GetLog(StreamKey),
    ListModels(StreamKey),
    Prompt(StreamKey),
    Steer(StreamKey),
    Abort(StreamKey),
    RunCommand(StreamKey),
    StartStream(StreamKey),
    StopStream(StreamKey),
    NewSession(StreamKey),
    SetModel,
    SetGroup { key: StreamKey },
    SetThinkingLevel { key: StreamKey, level: String },
    Reload,
    ChiefAccess,
    UpdateChiefAccess,
    Answer { stream: StreamKey, request_id: String },
}

/// One thing the UI loop should do after a key press.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Request { tag: RequestTag, command: Json },
    Copy { text: String, stream: String, label: String },
    RestartSupervisor,
    StopSupervisor,
    Quit,
}

/// The console's testable state: the board it renders and the keys it understands.
pub struct TuiApp {
    streams: Vec<StreamView>,
    last_activity: HashMap<StreamKey, String>,
    spinner_frame: usize,
    logs: HashMap<StreamKey, Vec<LoggedEvent>>,
    last_seen: HashMap<StreamKey, u64>,
    permissions: Vec<OpenPermission>,
    tasks: Vec<Task>,
    tasks_panel: TasksPanel,
    streams_width: Option<u16>,
    tasks_width: Option<u16>,
    terminal_width: Cell<u16>,
    tasks_scroll: usize,
    tasks_scroll_limit: Cell<usize>,
    selected: usize,
    selected_group: Option<String>,
    collapsed_groups: HashSet<String>,
    return_stream: Option<StreamKey>,
    permission_cursor: usize,
    permission_scroll: usize,
    permission_scroll_limit: Cell<usize>,
    focus: Focus,
    scroll: usize,
    mode: Mode,
    input: InputEditor,
    drafts: HashMap<StreamKey, InputEditor>,
    global_history: Vec<String>,
    autocomplete_cursor: usize,
    autocomplete_hidden: bool,
    message_cursor: Option<usize>,
    pending_count: Option<usize>,
    pending_g: bool,
    search_query: String,
    last_search: Option<String>,
    transcript_width: Cell<usize>,
    transcript_height: Cell<usize>,
    transcript_max_scroll: Cell<usize>,
    transcript_total_lines: Cell<usize>,
    expanded_blocks: HashSet<(StreamKey, u64)>,
    picker: Option<PickerState>,
    thinking_picker: Option<ThinkingPickerState>,
    reconnect: bool,
    last_error: Option<String>,
    notice: Option<String>,
    notify: bool,
    pending_notification: bool,
    refresh_needed: bool,
    select_mode: bool,
    log_cursor: Option<LogCursor>,
    zoom: bool,
    confirm_new_session: Option<StreamKey>,
    confirm_stop_stream: Option<StreamKey>,
    palette: Palette,
    image_hits: RefCell<Vec<(Rect, String)>>,
    supervisor_socket: PathBuf,
    supervisor_log: PathBuf,
    supervisor_owned_pid: Option<u32>,
    supervisor_panel: bool,
    confirm_restart_supervisor: bool,
    confirm_stop_supervisor: bool,
    supervisor_stopped: bool,
    help_overlay: bool,
    help_scroll: usize,
    help_scroll_limit: Cell<usize>,
    confirm_permission_answer: Option<PendingPermissionAnswer>,
    last_permission_answer: Option<LastPermissionAnswer>,
    answered_permission_ids: HashSet<(StreamKey, String)>,
    reasoning_overlay: bool,
    reasoning_scroll: usize,
    reasoning_scroll_limit: Cell<usize>,
    access_overlay: bool,
    access_scroll: usize,
    access_scroll_limit: Cell<usize>,
    access: Option<ChiefAccess>,
    access_dirty: bool,
    access_error: Option<String>,
    access_confirm: Option<AccessConfirm>,
    access_wizard: Option<AccessWizard>,
}

impl TuiApp {
    /// Creates an empty console before the first supervisor reply.
    pub fn new() -> Self {
        Self {
            streams: Vec::new(),
            last_activity: HashMap::new(),
            spinner_frame: 0,
            logs: HashMap::new(),
            last_seen: HashMap::new(),
            permissions: Vec::new(),
            tasks: Vec::new(),
            tasks_panel: TasksPanel::Narrow,
            streams_width: None,
            tasks_width: None,
            terminal_width: Cell::new(100),
            tasks_scroll: 0,
            tasks_scroll_limit: Cell::new(0),
            selected: 0,
            selected_group: None,
            collapsed_groups: HashSet::new(),
            return_stream: None,
            permission_cursor: 0,
            permission_scroll: 0,
            permission_scroll_limit: Cell::new(0),
            focus: Focus::Streams,
            scroll: 0,
            mode: Mode::Normal,
            input: InputEditor::default(),
            drafts: HashMap::new(),
            global_history: Vec::new(),
            autocomplete_cursor: 0,
            autocomplete_hidden: false,
            message_cursor: None,
            pending_count: None,
            pending_g: false,
            search_query: String::new(),
            last_search: None,
            transcript_width: Cell::new(80),
            transcript_height: Cell::new(20),
            transcript_max_scroll: Cell::new(0),
            transcript_total_lines: Cell::new(0),
            expanded_blocks: HashSet::new(),
            picker: None,
            thinking_picker: None,
            reconnect: false,
            last_error: None,
            notice: None,
            notify: false,
            pending_notification: false,
            refresh_needed: false,
            select_mode: false,
            log_cursor: None,
            zoom: false,
            confirm_new_session: None,
            confirm_stop_stream: None,
            palette: Palette::truecolor(),
            image_hits: RefCell::new(Vec::new()),
            supervisor_socket: PathBuf::new(),
            supervisor_log: PathBuf::new(),
            supervisor_owned_pid: None,
            supervisor_panel: false,
            confirm_restart_supervisor: false,
            confirm_stop_supervisor: false,
            supervisor_stopped: false,
            help_overlay: false,
            help_scroll: 0,
            help_scroll_limit: Cell::new(0),
            confirm_permission_answer: None,
            last_permission_answer: None,
            answered_permission_ids: HashSet::new(),
            reasoning_overlay: false,
            reasoning_scroll: 0,
            reasoning_scroll_limit: Cell::new(0),
            access_overlay: false,
            access_scroll: 0,
            access_scroll_limit: Cell::new(0),
            access: None,
            access_dirty: false,
            access_error: None,
            access_confirm: None,
            access_wizard: None,
        }
    }

    /// Creates a console with either the explicit truecolor palette or the terminal's indexed colors.
    pub fn with_system_colors(system_colors: bool) -> Self {
        let mut app = Self::new();
        if system_colors {
            app.palette = Palette::system();
        }
        app
    }

    /// Enables the optional terminal bell when a stream starts needing the owner.
    pub fn with_notify(mut self, notify: bool) -> Self {
        self.notify = notify;
        self
    }

    /// Takes whether the terminal should ring the bell for an attention event.
    pub fn take_notification(&mut self) -> bool {
        let pending = self.pending_notification;
        self.pending_notification = false;
        pending
    }

    /// Marks the supervisor connection absent and shows the reconnect banner.
    pub fn mark_disconnected(&mut self, reason: impl Into<String>) {
        self.reconnect = true;
        self.last_error = Some(reason.into());
    }

    /// Marks the supervisor reachable again and clears the reconnect banner.
    pub fn mark_connected(&mut self) {
        self.reconnect = false;
        self.last_error = None;
        self.supervisor_stopped = false;
    }

    /// Whether the UI loop should reload the board from the supervisor.
    pub fn take_refresh(&mut self) -> bool {
        let needed = self.refresh_needed;
        self.refresh_needed = false;
        needed
    }

    /// Whether the terminal should capture mouse clicks (false in select/copy mode).
    pub fn mouse_capture_enabled(&self) -> bool {
        !self.select_mode
    }

    /// Advances the working spinner one frame; the console loop calls this on a timer.
    fn advance_spinner(&mut self) {
        let next = self.spinner_frame.saturating_add(1);
        self.spinner_frame = if next < SPINNER_FRAMES.len() { next } else { 0 };
    }

    fn spinner_frame(&self) -> &'static str {
        SPINNER_FRAMES.get(self.spinner_frame).copied().unwrap_or("⠋")
    }

    fn status_label(&self, status: Status) -> String {
        match status {
            Status::Working => format!("{} {}", self.spinner_frame(), status.word()),
            _ => status.word().to_owned(),
        }
    }

    /// The currently selected stream key, when any stream exists.
    pub fn selected_key(&self) -> Option<StreamKey> {
        self.streams.get(self.selected).map(|view| view.key.clone())
    }

    /// Whether the task sidebar is currently drawn (the chief has queued tasks and the owner did not hide it).
    fn tasks_visible(&self) -> bool {
        self.tasks_panel != TasksPanel::Hidden && !self.tasks.is_empty()
    }

    /// Replaces the task list from the supervisor and keeps focus and scrolling valid.
    fn set_tasks(&mut self, tasks: Vec<Task>) {
        self.tasks = tasks;
        if !self.tasks_visible() && self.focus == Focus::Tasks {
            self.focus = Focus::Streams;
        }
    }

    fn ensure_focus_visible(&mut self) {
        if self.focus == Focus::Tasks && !self.tasks_visible() {
            self.focus = Focus::Streams;
        }
    }

    fn next_focus(&self) -> Focus {
        match self.focus {
            Focus::Streams => Focus::Log,
            Focus::Log if self.tasks_visible() => Focus::Tasks,
            Focus::Log => Focus::Inbox,
            Focus::Tasks => Focus::Inbox,
            Focus::Inbox => Focus::Streams,
        }
    }

    fn previous_focus(&self) -> Focus {
        match self.focus {
            Focus::Streams => Focus::Inbox,
            Focus::Log => Focus::Streams,
            Focus::Tasks => Focus::Log,
            Focus::Inbox if self.tasks_visible() => Focus::Tasks,
            Focus::Inbox => Focus::Log,
        }
    }

    fn scroll_tasks_by(&mut self, down: bool, lines: usize) {
        let max_scroll = self.tasks_scroll_limit.get();
        if down {
            self.tasks_scroll = self.tasks_scroll.saturating_add(lines).min(max_scroll);
        } else {
            self.tasks_scroll = self.tasks_scroll.saturating_sub(lines);
        }
    }

    fn streams_percent(&self) -> u16 {
        self.streams_width.unwrap_or(if self.tasks_visible() {
            STREAMS_DEFAULT_WITH_TASKS_PERCENT
        } else {
            STREAMS_DEFAULT_PERCENT
        })
    }

    fn adjust_streams_width(&mut self, grow: bool) {
        let current = self.streams_percent();
        let next = if grow {
            current.saturating_add(STREAMS_WIDTH_STEP).min(STREAMS_MAX_PERCENT)
        } else {
            current.saturating_sub(STREAMS_WIDTH_STEP).max(STREAMS_MIN_PERCENT)
        };
        self.streams_width = Some(next);
    }

    fn tasks_width(&self) -> u16 {
        self.tasks_width.unwrap_or(match self.tasks_panel {
            TasksPanel::Narrow => TASKS_NARROW_WIDTH,
            TasksPanel::Expanded => {
                (self.terminal_width.get() / 3).clamp(TASKS_EXPANDED_MIN_WIDTH, TASKS_EXPANDED_MAX_WIDTH)
            }
            TasksPanel::Hidden => TASKS_NARROW_WIDTH,
        })
    }

    fn adjust_tasks_width(&mut self, grow: bool) {
        let current = self.tasks_width();
        let max_width = TASKS_MAX_WIDTH.min(self.terminal_width.get().saturating_sub(20).max(TASKS_MIN_WIDTH));
        let next = if grow {
            current.saturating_add(TASKS_WIDTH_STEP).min(max_width)
        } else {
            current.saturating_sub(TASKS_WIDTH_STEP).max(TASKS_MIN_WIDTH)
        };
        self.tasks_width = Some(next);
    }

    fn apply_tasks_panel(&mut self, mode: TasksPanel) {
        self.tasks_panel = mode;
        self.ensure_focus_visible();
        if mode != TasksPanel::Hidden && self.tasks.is_empty() {
            self.notice = Some("the chief has not queued any tasks yet".to_owned());
        }
    }

    fn cycle_tasks_panel(&mut self) {
        let next = self.tasks_panel.cycle();
        self.apply_tasks_panel(next);
    }

    fn slash_tasks(&mut self, args: &str) -> Option<Action> {
        let trimmed = args.trim();
        if trimmed.is_empty() {
            self.cycle_tasks_panel();
            return None;
        }
        match TasksPanel::from_word(&trimmed.to_ascii_lowercase()) {
            Some(mode) => self.apply_tasks_panel(mode),
            None => {
                self.last_error = Some(format!("`/tasks` takes narrow, expanded or hidden, not `{trimmed}`"));
            }
        }
        None
    }

    /// How many events of one stream the owner has not seen yet.
    fn unread_count(&self, key: &StreamKey) -> usize {
        let seen = self.last_seen.get(key).copied().unwrap_or(0);
        self.logs.get(key).map(|events| events.iter().filter(|logged| logged.seq > seen).count()).unwrap_or(0)
    }

    /// Marks every event currently loaded for a stream as seen.
    fn mark_seen(&mut self, key: &StreamKey) {
        let latest = self.logs.get(key).and_then(|events| events.last()).map(|logged| logged.seq).unwrap_or(0);
        let seen = self.last_seen.entry(key.clone()).or_insert(0);
        *seen = (*seen).max(latest);
    }

    /// Whether a stream needs the owner: an open permission, a crash or unread events.
    fn needs_attention(&self, view: &StreamView) -> bool {
        !view.open_permissions.is_empty()
            || matches!(view.status, Status::WaitingForPermission | Status::Crashed)
            || self.unread_count(&view.key) > 0
    }

    /// A short board summary for the header: working, waiting and the chief's state.
    fn header_summary(&self) -> String {
        if self.streams.is_empty() {
            return "no streams".to_owned();
        }
        let working = self.streams.iter().filter(|view| view.status == Status::Working).count();
        let waiting = self
            .streams
            .iter()
            .filter(|view| view.status == Status::WaitingForPermission || !view.open_permissions.is_empty())
            .count();
        let crashed = self.streams.iter().filter(|view| view.status == Status::Crashed).count();
        let unread = self.streams.iter().filter(|view| self.unread_count(&view.key) > 0).count();
        let mut parts = vec![format!("{working} working"), format!("{waiting} waiting")];
        if crashed > 0 {
            parts.push(format!("{crashed} crashed"));
        }
        if unread > 0 {
            parts.push(format!("{unread} unread"));
        }
        let chief = match self.streams.iter().find(|view| is_chief_stream(&view.key)) {
            Some(view) => format!("chief {}", view.status.word()),
            None => "chief none".to_owned(),
        };
        parts.push(chief);
        parts.join(" · ")
    }

    /// Selects one stream, marks it seen and reloads its transcript.
    fn select_stream(&mut self, index: usize) {
        if index >= self.streams.len() {
            return;
        }
        self.selected_group = None;
        if let Some(group) = self.streams.get(index).and_then(|view| view.group.clone()) {
            self.collapsed_groups.remove(&group);
        }
        let previous_key = self.selected_key();
        let new_key = self.streams.get(index).map(|view| view.key.clone());
        if previous_key != new_key {
            if let Some(key) = previous_key {
                self.drafts.insert(key, self.input.clone());
            }
            self.selected = index;
            self.restore_draft_for(new_key.as_ref());
        } else {
            self.selected = index;
        }
        self.scroll = 0;
        self.message_cursor = None;
        self.log_cursor = None;
        if self.select_mode {
            let lines = self.selected_log_text_lines();
            self.log_cursor = Some(self.initial_log_cursor(&lines));
        }
        self.pending_count = None;
        self.pending_g = false;
        if let Some(key) = self.selected_key() {
            self.mark_seen(&key);
        }
        self.refresh_needed = true;
        self.remember_selection();
    }

    fn save_draft_for_selected(&mut self) {
        if let Some(key) = self.selected_key() {
            self.drafts.insert(key, self.input.clone());
        }
    }

    fn restore_draft_for(&mut self, key: Option<&StreamKey>) {
        let mut editor = key.and_then(|key| self.drafts.get(key).cloned()).unwrap_or_default();
        editor.merge_history(&self.global_history);
        self.input = editor;
        self.autocomplete_cursor = 0;
        self.autocomplete_hidden = false;
    }

    fn input_target_label(&self) -> String {
        match self.selected_key() {
            Some(key) if is_chief_stream(&key) => format!("{CHIEF_ICON} {key}"),
            Some(key) if is_assistant_stream(&key) => format!("{ASSISTANT_ICON} {key}"),
            Some(key) => key.to_string(),
            None => "no stream".to_owned(),
        }
    }

    fn reload_supervisor_action(&mut self) -> Option<Action> {
        let command = Json::object(vec![("command", Json::string("reload"))]);
        Some(Action::Request { tag: RequestTag::Reload, command })
    }

    fn set_supervisor_info(&mut self, socket: PathBuf, log: PathBuf, owned_pid: Option<u32>) {
        self.supervisor_socket = socket;
        self.supervisor_log = log;
        self.supervisor_owned_pid = owned_pid;
    }

    fn remember_prompt(&mut self, text: &str) {
        self.input.remember(text);
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Some(position) = self.global_history.iter().position(|entry| entry == trimmed) {
            self.global_history.remove(position);
        }
        self.global_history.insert(0, trimmed.to_owned());
        if self.global_history.len() > 100 {
            self.global_history.truncate(100);
        }
    }

    /// Feeds one pushed supervisor event record into the board.
    pub fn apply_event(&mut self, record: &Json) {
        let Some(kind) = record.get("kind").and_then(Json::as_str) else {
            return;
        };
        if kind == "notice" {
            let from = record.get("from").and_then(Json::as_str).unwrap_or("?");
            let message = record.get("message").and_then(Json::as_str).unwrap_or("");
            self.notice = Some(format!("NOTICE from {from}: {message}"));
            return;
        }
        if kind == "tasks" {
            match tasks_from_json(record) {
                Ok(tasks) => self.set_tasks(tasks),
                Err(error) => self.last_error = Some(error.0),
            }
            return;
        }
        let Some(stream_text) = record.get("stream").and_then(Json::as_str) else {
            return;
        };
        let Ok(key) = StreamKey::new(stream_text) else {
            return;
        };
        match kind {
            "status" => {
                let word = record.get("status").and_then(Json::as_str).unwrap_or("unknown");
                if let Some(status) = status_from_word(word) {
                    let mut entered_attention = false;
                    if let Some(view) = self.streams.iter_mut().find(|view| view.key == key) {
                        let before = view.status;
                        view.status = status;
                        entered_attention = !matches!(before, Status::WaitingForPermission | Status::Crashed)
                            && matches!(status, Status::WaitingForPermission | Status::Crashed);
                    }
                    if entered_attention && self.notify {
                        self.pending_notification = true;
                    }
                }
                self.last_activity.insert(key, format!("status {word}"));
            }
            "resources" => {
                let resources = match record.get("resources") {
                    None | Some(Json::Null) => None,
                    Some(value) => resource_usage_from_json(value).ok(),
                };
                if let Some(view) = self.streams.iter_mut().find(|view| view.key == key) {
                    view.resources = resources;
                }
            }
            "reasoning" => {
                let reasoning = record.get("reasoning").and_then(Json::as_str).map(str::to_owned);
                let finished = record.get("finished").and_then(Json::as_bool).unwrap_or(false);
                if let Some(view) = self.streams.iter_mut().find(|view| view.key == key) {
                    view.reasoning = reasoning;
                    view.reasoning_finished = finished;
                }
                if finished {
                    self.last_activity.insert(key, "reasoning finished".to_owned());
                }
            }
            "agent" => {
                let Ok(logged) = logged_event_from_json(record) else {
                    return;
                };
                let event = logged.event.clone();
                let summary = event_summary(&event);
                self.last_activity.insert(key.clone(), summary);
                let mut new_permission = false;
                match &event {
                    AgentEvent::Permission(request) => {
                        let open = OpenPermission { stream: key.clone(), request: request.clone() };
                        if !self
                            .permissions
                            .iter()
                            .any(|existing| existing.stream == open.stream && existing.request.id == open.request.id)
                        {
                            if self.permissions.is_empty() {
                                self.reset_permission_scroll();
                            }
                            self.permissions.push(open);
                            new_permission = true;
                        }
                        if let Some(view) = self.streams.iter_mut().find(|view| view.key == key) {
                            if !view.open_permissions.iter().any(|existing| existing.id == request.id) {
                                view.open_permissions.push(request.clone());
                            }
                            view.status = Status::WaitingForPermission;
                        }
                    }
                    AgentEvent::Usage(usage) => {
                        if let Some(view) = self.streams.iter_mut().find(|view| view.key == key) {
                            view.usage.apply(usage);
                        }
                    }
                    AgentEvent::ThinkingLevelChanged { level } => {
                        if let Some(view) = self.streams.iter_mut().find(|view| view.key == key) {
                            view.thinking_level = Some(level.clone());
                        }
                    }
                    AgentEvent::TurnEnded | AgentEvent::Exited { .. } => {
                        self.permissions.retain(|open| open.stream != key);
                        if let Some(view) = self.streams.iter_mut().find(|view| view.key == key) {
                            view.open_permissions.clear();
                        }
                    }
                    _ => {}
                }
                if new_permission && self.notify {
                    self.pending_notification = true;
                }
                let mut dropped = 0usize;
                {
                    let log = self.logs.entry(key.clone()).or_default();
                    log.push(logged);
                    if log.len() > 1000 {
                        dropped = log.len().saturating_sub(1000);
                        log.drain(..dropped);
                    }
                }
                if self.selected_key().as_ref() == Some(&key) {
                    if dropped > 0 {
                        self.message_cursor = self
                            .message_cursor
                            .and_then(|cursor| cursor.checked_sub(dropped))
                            .map(|cursor| cursor.min(self.logs.get(&key).map_or(0, Vec::len).saturating_sub(1)));
                    }
                    let was_scrolled = self.scroll > 0;
                    let old_total = self.transcript_total_lines.get();
                    let width = self.transcript_width.get().max(1);
                    let new_total = self.transcript_entries(&key, width).len();
                    self.transcript_total_lines.set(new_total);
                    if was_scrolled {
                        let added = new_total.saturating_sub(old_total);
                        let visible = self.transcript_height.get().max(1);
                        let max_scroll = new_total.saturating_sub(visible);
                        self.scroll = self.scroll.saturating_add(added).min(max_scroll);
                    }
                    if self.scroll == 0 {
                        self.mark_seen(&key);
                    }
                }
            }
            "model" => {
                if let Some(model_json) = record.get("model")
                    && let Ok(model) = model_from_json(model_json)
                {
                    if let Some(view) = self.streams.iter_mut().find(|view| view.key == key) {
                        view.model = model.clone();
                    }
                    self.last_activity.insert(key, format!("model {}", format_model(&model)));
                }
            }
            "permission_answered" => {
                let request_id = record.get("request_id").and_then(Json::as_str).unwrap_or_default().to_owned();
                let choice = record.get("choice").and_then(Json::as_str).unwrap_or_default().to_owned();
                let answered_by = record.get("answered_by").and_then(Json::as_str).unwrap_or("person");
                self.record_permission_answer(&key, &request_id, &choice, answered_by);
            }
            "stream_added" | "stream_updated" | "stream_removed" | "restarted" => {
                self.refresh_needed = true;
            }
            "session_reset" => {
                self.logs.insert(key.clone(), Vec::new());
                self.last_seen.remove(&key);
                if self.selected_key().as_ref() == Some(&key) {
                    self.message_cursor = None;
                }
                self.permissions.retain(|open| open.stream != key);
                self.last_activity.insert(key.clone(), "new session".to_owned());
                if let Some(view) = self.streams.iter_mut().find(|view| view.key == key) {
                    view.usage = UsageSummary::default();
                    view.open_permissions.clear();
                    view.reasoning = None;
                    view.reasoning_finished = false;
                    if view.status != Status::Sleeping {
                        view.status = Status::Idle;
                    }
                }
                if self.selected_key().as_ref() == Some(&key) {
                    self.scroll = 0;
                }
            }
            "notice" => {
                let from = record.get("from").and_then(Json::as_str).unwrap_or("?");
                let message = record.get("message").and_then(Json::as_str).unwrap_or("");
                self.notice = Some(format!("NOTICE from {from}: {message}"));
            }
            _ => {}
        }
    }

    /// Applies the supervisor's response to a request the UI made.
    pub fn apply_response(&mut self, tag: RequestTag, result: Result<Json, String>) {
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                if matches!(&tag, RequestTag::UpdateChiefAccess) {
                    self.access_error = Some(error);
                    self.access_dirty = true;
                    if let Some(wizard) = self.access_wizard.as_mut() {
                        wizard.pending = false;
                    }
                    return;
                }
                if matches!(&tag, RequestTag::ChiefAccess) && self.access_overlay {
                    self.access_error = Some(error);
                    return;
                }
                self.last_error = Some(error);
                return;
            }
        };
        match tag {
            RequestTag::ListStreams => {
                let Some(items) = result.get("streams").and_then(Json::as_array) else {
                    self.last_error = Some("the supervisor's `list_streams` reply has no `streams` array".to_owned());
                    return;
                };
                let selected_key = self.selected_key();
                let mut streams = Vec::with_capacity(items.len());
                for item in items {
                    match stream_view_from_json(item) {
                        Ok(view) => {
                            self.last_activity
                                .entry(view.key.clone())
                                .or_insert_with(|| format!("status {}", view.status.word()));
                            for request in &view.open_permissions {
                                let open = OpenPermission { stream: view.key.clone(), request: request.clone() };
                                if !self.permissions.iter().any(|existing| {
                                    existing.stream == open.stream && existing.request.id == open.request.id
                                }) {
                                    self.permissions.push(open);
                                }
                            }
                            streams.push(view);
                        }
                        Err(error) => {
                            self.last_error = Some(error.0);
                            return;
                        }
                    }
                }
                self.streams = streams;
                if let Some(group) = self.selected_group.clone()
                    && !self
                        .streams
                        .iter()
                        .any(|view| !is_pinned_stream(&view.key) && view.group.as_deref() == Some(group.as_str()))
                {
                    self.selected_group = None;
                }
                let mut selected = selected_key
                    .as_ref()
                    .and_then(|key| self.streams.iter().position(|view| &view.key == key))
                    .unwrap_or(0);
                if selected >= self.streams.len() {
                    selected = self.streams.len().saturating_sub(1);
                }
                let new_key = self.streams.get(selected).map(|view| view.key.clone());
                if new_key != selected_key {
                    if let Some(key) = selected_key {
                        self.drafts.insert(key, self.input.clone());
                    }
                    self.selected = selected;
                    self.restore_draft_for(new_key.as_ref());
                } else {
                    self.selected = selected;
                }
                self.last_error = None;
                self.remember_selection();
            }
            RequestTag::ListPermissions => {
                let Some(items) = result.get("permissions").and_then(Json::as_array) else {
                    self.last_error = Some("the supervisor's reply has no `permissions` array".to_owned());
                    return;
                };
                let mut permissions = Vec::with_capacity(items.len());
                for item in items {
                    match open_permission_from_json(item) {
                        Ok(open) => permissions.push(open),
                        Err(error) => {
                            self.last_error = Some(error.0);
                            return;
                        }
                    }
                }
                let selected = self
                    .permissions
                    .get(self.permission_cursor)
                    .map(|open| (open.stream.clone(), open.request.id.clone()));
                let same = selected.is_some_and(|(stream, id)| {
                    permissions.iter().any(|open| open.stream == stream && open.request.id == id)
                });
                self.permissions = permissions;
                if self.permission_cursor >= self.permissions.len() {
                    self.permission_cursor = self.permissions.len().saturating_sub(1);
                }
                if !same {
                    self.reset_permission_scroll();
                }
                self.last_error = None;
            }
            RequestTag::ListTasks => match tasks_from_json(&result) {
                Ok(tasks) => {
                    self.set_tasks(tasks);
                    self.last_error = None;
                }
                Err(error) => self.last_error = Some(error.0),
            },
            RequestTag::GetLog(key) => {
                let Some(items) = result.get("events").and_then(Json::as_array) else {
                    self.last_error = Some("the supervisor's reply has no `events` array".to_owned());
                    return;
                };
                let mut events = Vec::with_capacity(items.len());
                for item in items {
                    match logged_event_from_json(item) {
                        Ok(logged) => events.push(logged),
                        Err(error) => {
                            self.last_error = Some(error.0);
                            return;
                        }
                    }
                }
                if let Some(last) = events.last() {
                    self.last_activity.insert(key.clone(), event_summary(&last.event));
                }
                self.logs.insert(key.clone(), events);
                if self.selected_key().as_ref() == Some(&key) {
                    self.scroll = 0;
                    if let Some(cursor) = self.message_cursor {
                        let len = self.logs.get(&key).map_or(0, Vec::len);
                        self.message_cursor = if len == 0 { None } else { Some(cursor.min(len - 1)) };
                    }
                    self.mark_seen(&key);
                }
                self.last_error = None;
            }
            RequestTag::ListModels(key) => {
                let catalog = match model_catalog_from_json(&result) {
                    Ok(catalog) => catalog,
                    Err(error) => {
                        self.last_error = Some(error.0);
                        return;
                    }
                };
                self.picker = Some(PickerState {
                    key,
                    providers: catalog.providers,
                    models: catalog.models,
                    query: String::new(),
                    cursor: 0,
                });
                self.mode = Mode::ModelPicker;
                self.last_error = None;
            }
            RequestTag::Prompt(key) => {
                let outcome = result.get("outcome").and_then(Json::as_str).unwrap_or("started");
                self.notice = match outcome {
                    "started" => None,
                    "queued" => Some(format!(
                        "stream `{key}` is busy: prompt queued until the turn ends — Ctrl+S steers the running turn, x aborts"
                    )),
                    other => Some(format!("prompt {other} for `{key}`")),
                };
                self.last_error = None;
            }
            RequestTag::Steer(key) => {
                let outcome = result.get("outcome").and_then(Json::as_str).unwrap_or("steered");
                self.notice = Some(if outcome == "steered" {
                    format!("steering delivered to `{key}`")
                } else {
                    format!("steer {outcome} for `{key}`")
                });
                self.last_error = None;
            }
            RequestTag::Abort(key) => {
                let outcome = result.get("outcome").and_then(Json::as_str).unwrap_or("aborted");
                self.notice = Some(match outcome {
                    "idle" => format!("stream `{key}` had no running turn to abort"),
                    "aborted" => format!("aborted `{key}`"),
                    other => format!("abort {other} for `{key}`"),
                });
                self.last_error = None;
            }
            RequestTag::RunCommand(_) => {
                self.last_error = None;
            }
            RequestTag::StartStream(_) | RequestTag::StopStream(_) => {
                self.last_error = None;
            }
            RequestTag::NewSession(_) => {
                self.last_error = None;
            }
            RequestTag::SetModel => {
                if let Some(model_json) = result.get("model")
                    && let Ok(model) = model_from_json(model_json)
                    && let Some(key) = self.selected_key()
                    && let Some(view) = self.streams.iter_mut().find(|view| view.key == key)
                {
                    view.model = model;
                }
                self.picker = None;
                self.mode = Mode::Normal;
                self.last_error = None;
            }
            RequestTag::SetGroup { key } => match stream_view_from_json(&result) {
                Ok(view) => {
                    if let Some(existing) = self.streams.iter_mut().find(|existing| existing.key == key) {
                        *existing = view.clone();
                    }
                    if let Some(group) = &view.group {
                        self.notice = Some(format!("stream `{key}` is in group `{group}`"));
                    } else {
                        self.notice = Some(format!("stream `{key}` is no longer in a group"));
                    }
                    self.refresh_needed = true;
                    self.last_error = None;
                }
                Err(error) => {
                    self.last_error = Some(error.0);
                }
            },
            RequestTag::SetThinkingLevel { key, level } => {
                if let Some(view) = self.streams.iter_mut().find(|view| view.key == key) {
                    view.thinking_level = Some(level.clone());
                }
                self.thinking_picker = None;
                self.mode = Mode::Normal;
                self.last_error = None;
            }
            RequestTag::ChiefAccess => match chief_access_from_json(&result) {
                Ok(access) => {
                    self.access = Some(access);
                    self.access_error = None;
                    self.access_dirty = false;
                    self.last_error = None;
                }
                Err(error) => {
                    self.access_error = Some(error.0);
                }
            },
            RequestTag::UpdateChiefAccess => match chief_access_from_json(&result) {
                Ok(access) => {
                    self.access = Some(access);
                    self.access_error = None;
                    self.access_dirty = false;
                    self.access_confirm = None;
                    self.access_wizard = None;
                    self.last_error = None;
                }
                Err(error) => {
                    self.access_error = Some(error.0);
                    self.access_dirty = true;
                }
            },
            RequestTag::Answer { stream, request_id } => {
                self.remove_permission(&stream, &request_id);
                self.last_error = None;
            }
            RequestTag::Reload => {
                let count = |field: &str| -> usize {
                    result.get(field).and_then(Json::as_array).map(<[Json]>::len).unwrap_or(0)
                };
                self.notice = Some(format!(
                    "config reloaded: {} added, {} updated, {} removed",
                    count("added"),
                    count("updated"),
                    count("removed")
                ));
                self.refresh_needed = true;
                self.last_error = None;
            }
        }
    }

    fn record_permission_answer(&mut self, stream: &StreamKey, request_id: &str, choice: &str, answered_by: &str) {
        if !self.answered_permission_ids.insert((stream.clone(), request_id.to_owned())) {
            self.remove_permission(stream, request_id);
            return;
        }
        self.remove_permission(stream, request_id);
        let actor = permission_actor_label(answered_by);
        self.last_permission_answer = Some(LastPermissionAnswer {
            stream: stream.clone(),
            request_id: request_id.to_owned(),
            choice: choice.to_owned(),
            actor: actor.clone(),
        });
        let seq = self.logs.get(stream).and_then(|events| events.last()).map(|logged| logged.seq).unwrap_or(0);
        let text = if choice.is_empty() {
            format!("permission {request_id} answered")
        } else {
            format!("permission {request_id} answered: {choice}")
        };
        let logged = LoggedEvent { seq, event: AgentEvent::Prompt { sent_by: actor.clone(), text } };
        let log = self.logs.entry(stream.clone()).or_default();
        log.push(logged);
        if log.len() > 1000 {
            log.drain(..log.len().saturating_sub(1000));
        }
        self.last_activity.insert(stream.clone(), format!("permission {request_id} answered by {actor}"));
    }

    fn remove_permission(&mut self, stream: &StreamKey, request_id: &str) {
        self.permissions.retain(|open| !(open.stream == *stream && open.request.id == request_id));
        if let Some(view) = self.streams.iter_mut().find(|view| view.key == *stream) {
            view.open_permissions.retain(|request| request.id != request_id);
        }
        if self.permission_cursor >= self.permissions.len() {
            self.permission_cursor = self.permissions.len().saturating_sub(1);
        }
        self.reset_permission_scroll();
    }

    /// Handles one key press and returns the action the UI loop must execute, if any.
    pub fn handle_key(&mut self, key: KeyEvent) -> Option<Action> {
        if self.help_overlay {
            return self.handle_help_key(normalize_shortcut_key(key));
        }
        if self.reasoning_overlay {
            return self.handle_reasoning_key(normalize_shortcut_key(key));
        }
        if self.access_confirm.is_some() {
            return self.handle_access_confirm_key(normalize_shortcut_key(key));
        }
        if self.access_wizard.is_some() {
            return self.handle_access_wizard_key(normalize_shortcut_key(key));
        }
        if self.access_overlay {
            return self.handle_access_key(normalize_shortcut_key(key));
        }
        if self.confirm_permission_answer.is_some() {
            return self.handle_permission_confirm(normalize_shortcut_key(key));
        }
        if self.confirm_stop_supervisor {
            return self.handle_stop_supervisor_confirm(normalize_shortcut_key(key));
        }
        if self.confirm_restart_supervisor {
            return self.handle_restart_confirm(normalize_shortcut_key(key));
        }
        if let Some(stream) = self.confirm_stop_stream.clone() {
            return self.handle_stop_stream_confirm(normalize_shortcut_key(key), stream);
        }
        if let Some(stream) = self.confirm_new_session.clone() {
            return self.handle_new_session_confirm(normalize_shortcut_key(key), stream);
        }
        match self.mode {
            Mode::Input => self.handle_input_key(key),
            Mode::Search => self.handle_search_key(key),
            Mode::ModelPicker => self.handle_picker_key(normalize_shortcut_key(key)),
            Mode::ThinkingPicker => self.handle_thinking_picker_key(normalize_shortcut_key(key)),
            Mode::Normal => self.handle_normal_key(normalize_shortcut_key(key)),
        }
    }

    fn handle_help_key(&mut self, key: KeyEvent) -> Option<Action> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let limit = self.help_scroll_limit.get();
        match key.code {
            KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q') | KeyCode::Char('Q') => {
                self.help_overlay = false;
                self.help_scroll = 0;
            }
            KeyCode::PageDown => {
                self.help_scroll = self.help_scroll.saturating_add(10).min(limit);
            }
            KeyCode::PageUp => {
                self.help_scroll = self.help_scroll.saturating_sub(10);
            }
            KeyCode::Char('d') if ctrl => {
                self.help_scroll = self.help_scroll.saturating_add(10).min(limit);
            }
            KeyCode::Char('u') if ctrl => {
                self.help_scroll = self.help_scroll.saturating_sub(10);
            }
            KeyCode::Char('j') | KeyCode::Down => {
                self.help_scroll = self.help_scroll.saturating_add(1).min(limit);
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.help_scroll = self.help_scroll.saturating_sub(1);
            }
            KeyCode::Char('g') => self.help_scroll = 0,
            KeyCode::Char('G') => self.help_scroll = limit,
            _ => {}
        }
        None
    }

    fn handle_reasoning_key(&mut self, key: KeyEvent) -> Option<Action> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let limit = self.reasoning_scroll_limit.get();
        match key.code {
            KeyCode::Esc | KeyCode::Char('v') | KeyCode::Char('q') | KeyCode::Char('Q') => {
                self.reasoning_overlay = false;
                self.reasoning_scroll = 0;
            }
            KeyCode::PageDown => {
                self.reasoning_scroll = self.reasoning_scroll.saturating_add(10).min(limit);
            }
            KeyCode::PageUp => {
                self.reasoning_scroll = self.reasoning_scroll.saturating_sub(10);
            }
            KeyCode::Char('d') if ctrl => {
                self.reasoning_scroll = self.reasoning_scroll.saturating_add(10).min(limit);
            }
            KeyCode::Char('u') if ctrl => {
                self.reasoning_scroll = self.reasoning_scroll.saturating_sub(10);
            }
            KeyCode::Char('j') | KeyCode::Down => {
                self.reasoning_scroll = self.reasoning_scroll.saturating_add(1).min(limit);
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.reasoning_scroll = self.reasoning_scroll.saturating_sub(1);
            }
            KeyCode::Char('g') => self.reasoning_scroll = 0,
            KeyCode::Char('G') => self.reasoning_scroll = limit,
            _ => {}
        }
        None
    }

    fn handle_access_key(&mut self, key: KeyEvent) -> Option<Action> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let limit = self.access_scroll_limit.get();
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('Q') => {
                self.access_overlay = false;
                self.access_scroll = 0;
                self.access_confirm = None;
                self.access_wizard = None;
                self.access_error = None;
                self.access_dirty = false;
            }
            KeyCode::Char('p') => {
                let Some(access) = &self.access else {
                    self.access_error =
                        Some("no chief access summary loaded yet — wait for /access to reply".to_owned());
                    return None;
                };
                let next = if access.policy == "auto" { "ask" } else { "auto" };
                self.access_confirm = Some(AccessConfirm::Policy(next.to_owned()));
                self.access_error = None;
            }
            KeyCode::Char('a') => {
                self.access_wizard = Some(AccessWizard {
                    mode: AccessWizardMode::Add,
                    step: AccessWizardStep::Kind,
                    kind: None,
                    action: None,
                    pattern: InputEditor::default(),
                    remove_cursor: 0,
                    pending: false,
                });
                self.access_error = None;
            }
            KeyCode::Char('x') => {
                self.access_wizard = Some(AccessWizard {
                    mode: AccessWizardMode::Remove,
                    step: AccessWizardStep::Kind,
                    kind: None,
                    action: None,
                    pattern: InputEditor::default(),
                    remove_cursor: 0,
                    pending: false,
                });
                self.access_error = None;
            }
            KeyCode::Char('r') => {
                if self.access.is_none() {
                    self.access_error =
                        Some("no chief access summary loaded yet — wait for /access to reply".to_owned());
                    return None;
                }
                self.access_confirm = Some(AccessConfirm::ResetOverrides);
                self.access_error = None;
            }
            KeyCode::PageDown => {
                self.access_scroll = self.access_scroll.saturating_add(10).min(limit);
            }
            KeyCode::PageUp => {
                self.access_scroll = self.access_scroll.saturating_sub(10);
            }
            KeyCode::Char('d') if ctrl => {
                self.access_scroll = self.access_scroll.saturating_add(10).min(limit);
            }
            KeyCode::Char('u') if ctrl => {
                self.access_scroll = self.access_scroll.saturating_sub(10);
            }
            KeyCode::Char('j') | KeyCode::Down => {
                self.access_scroll = self.access_scroll.saturating_add(1).min(limit);
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.access_scroll = self.access_scroll.saturating_sub(1);
            }
            KeyCode::Char('g') => self.access_scroll = 0,
            KeyCode::Char('G') => self.access_scroll = limit,
            _ => {}
        }
        None
    }

    fn send_access_update(&mut self, fields: Vec<(String, Json)>) -> Option<Action> {
        let mut object = vec![
            ("command".to_owned(), Json::string("update_chief_access")),
            ("actor".to_owned(), Json::string("person")),
        ];
        object.extend(fields);
        self.access_dirty = true;
        self.access_error = None;
        Some(Action::Request { tag: RequestTag::UpdateChiefAccess, command: Json::Object(object) })
    }

    fn handle_access_confirm_key(&mut self, key: KeyEvent) -> Option<Action> {
        let confirm = self.access_confirm.take()?;
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => match confirm {
                AccessConfirm::Policy(policy) => {
                    self.send_access_update(vec![("policy".to_owned(), Json::string(policy))])
                }
                AccessConfirm::ResetOverrides => {
                    let empty = PermissionRules::default();
                    self.send_access_update(vec![("overrides".to_owned(), permission_rules_to_json(&empty))])
                }
            },
            _ => {
                self.access_error = None;
                self.access_dirty = false;
                None
            }
        }
    }

    fn override_patterns(&self, kind: &str, action: &str) -> Vec<String> {
        let Some(access) = &self.access else {
            return Vec::new();
        };
        match (kind, action) {
            ("path", "allow") => access.overrides.allow_paths.clone(),
            ("path", "deny") => access.overrides.deny_paths.clone(),
            ("command", "allow") => access.overrides.allow_commands.clone(),
            ("command", "deny") => access.overrides.deny_commands.clone(),
            _ => Vec::new(),
        }
    }

    fn handle_access_wizard_key(&mut self, key: KeyEvent) -> Option<Action> {
        let mut wizard = self.access_wizard.take()?;
        if wizard.pending {
            self.access_wizard = Some(wizard);
            return None;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let submit = match wizard.step {
            AccessWizardStep::Kind => {
                match key.code {
                    KeyCode::Esc => {
                        self.access_error = None;
                        self.access_dirty = false;
                        return None;
                    }
                    KeyCode::Char('p') | KeyCode::Char('1') => {
                        wizard.kind = Some("path".to_owned());
                        wizard.step = AccessWizardStep::Action;
                        self.access_error = None;
                    }
                    KeyCode::Char('c') | KeyCode::Char('2') => {
                        wizard.kind = Some("command".to_owned());
                        wizard.step = AccessWizardStep::Action;
                        self.access_error = None;
                    }
                    _ => {}
                }
                None
            }
            AccessWizardStep::Action => {
                match key.code {
                    KeyCode::Esc => {
                        self.access_error = None;
                        self.access_dirty = false;
                        return None;
                    }
                    KeyCode::Char('a') | KeyCode::Char('1') => {
                        wizard.action = Some("allow".to_owned());
                        wizard.step = AccessWizardStep::Pattern;
                        wizard.remove_cursor = 0;
                        self.access_error = None;
                    }
                    KeyCode::Char('d') | KeyCode::Char('2') => {
                        wizard.action = Some("deny".to_owned());
                        wizard.step = AccessWizardStep::Pattern;
                        wizard.remove_cursor = 0;
                        self.access_error = None;
                    }
                    _ => {}
                }
                None
            }
            AccessWizardStep::Pattern => match wizard.mode {
                AccessWizardMode::Remove => {
                    let kind = wizard.kind.clone().unwrap_or_default();
                    let action = wizard.action.clone().unwrap_or_default();
                    let patterns = self.override_patterns(&kind, &action);
                    match key.code {
                        KeyCode::Esc => {
                            self.access_error = None;
                            self.access_dirty = false;
                            return None;
                        }
                        KeyCode::Char('j') | KeyCode::Down => {
                            if !patterns.is_empty() {
                                wizard.remove_cursor =
                                    wizard.remove_cursor.saturating_add(1).min(patterns.len().saturating_sub(1));
                            }
                        }
                        KeyCode::Char('k') | KeyCode::Up => {
                            wizard.remove_cursor = wizard.remove_cursor.saturating_sub(1);
                        }
                        KeyCode::Char('g') => wizard.remove_cursor = 0,
                        KeyCode::Char('G') => wizard.remove_cursor = patterns.len().saturating_sub(1),
                        KeyCode::Enter => {
                            let Some(pattern) =
                                patterns.get(wizard.remove_cursor.min(patterns.len().saturating_sub(1)))
                            else {
                                self.access_error = Some(format!("no {action} {kind} override rules to remove"));
                                self.access_wizard = Some(wizard);
                                return None;
                            };
                            let pattern = pattern.clone();
                            let Some(access) = &self.access else {
                                self.access_error = Some("no chief access summary loaded yet".to_owned());
                                self.access_wizard = Some(wizard);
                                return None;
                            };
                            let mut overrides = access.overrides.clone();
                            let list = match (kind.as_str(), action.as_str()) {
                                ("path", "allow") => &mut overrides.allow_paths,
                                ("path", "deny") => &mut overrides.deny_paths,
                                ("command", "allow") => &mut overrides.allow_commands,
                                ("command", "deny") => &mut overrides.deny_commands,
                                _ => {
                                    self.access_wizard = Some(wizard);
                                    return None;
                                }
                            };
                            if let Some(index) = list.iter().position(|item| item == &pattern) {
                                list.remove(index);
                            }
                            wizard.pending = true;
                            self.access_wizard = Some(wizard);
                            return self.send_access_update(vec![(
                                "overrides".to_owned(),
                                permission_rules_to_json(&overrides),
                            )]);
                        }
                        KeyCode::Char(ch) if !ctrl && !ch.is_control() => {
                            let len = self.override_patterns(&kind, &action).len();
                            if len > 0 {
                                let filter = wizard.pattern.text();
                                let _ = filter;
                                wizard.pattern.insert_char(ch);
                            }
                        }
                        _ => {}
                    }
                    self.access_wizard = Some(wizard);
                    return None;
                }
                AccessWizardMode::Add => {
                    match key.code {
                        KeyCode::Esc => {
                            self.access_error = None;
                            self.access_dirty = false;
                            return None;
                        }
                        KeyCode::Backspace => wizard.pattern.backspace(),
                        KeyCode::Delete => wizard.pattern.delete_forward(),
                        KeyCode::Left => wizard.pattern.move_left(),
                        KeyCode::Right => wizard.pattern.move_right(),
                        KeyCode::Home => wizard.pattern.move_line_start(),
                        KeyCode::End => wizard.pattern.move_line_end(),
                        KeyCode::Char('u') if ctrl => wizard.pattern.clear(),
                        KeyCode::Enter => {
                            let pattern = wizard.pattern.text().trim().to_owned();
                            if pattern.is_empty() {
                                self.access_error = Some("pattern must not be empty".to_owned());
                                self.access_wizard = Some(wizard);
                                return None;
                            }
                            let kind = wizard.kind.clone().unwrap_or_default();
                            let action = wizard.action.clone().unwrap_or_default();
                            {
                                let existing = self.override_patterns(&kind, &action);
                                if existing.iter().any(|item| item == &pattern) {
                                    self.access_error =
                                        Some(format!("{action} {kind} rule `{pattern}` already exists"));
                                    self.access_wizard = Some(wizard);
                                    return None;
                                }
                            }
                            let Some(access) = &self.access else {
                                self.access_error = Some("no chief access summary loaded yet".to_owned());
                                self.access_wizard = Some(wizard);
                                return None;
                            };
                            let mut overrides = access.overrides.clone();
                            let list = match (kind.as_str(), action.as_str()) {
                                ("path", "allow") => &mut overrides.allow_paths,
                                ("path", "deny") => &mut overrides.deny_paths,
                                ("command", "allow") => &mut overrides.allow_commands,
                                ("command", "deny") => &mut overrides.deny_commands,
                                _ => {
                                    self.access_wizard = Some(wizard);
                                    return None;
                                }
                            };
                            list.push(pattern);
                            wizard.pending = true;
                            self.access_wizard = Some(wizard);
                            return self.send_access_update(vec![(
                                "overrides".to_owned(),
                                permission_rules_to_json(&overrides),
                            )]);
                        }
                        KeyCode::Char(ch)
                            if !ctrl && !ch.is_control() && wizard.pattern.text().chars().count() < 512 =>
                        {
                            wizard.pattern.insert_char(ch);
                        }
                        _ => {}
                    }
                    self.access_wizard = Some(wizard);
                    return None;
                }
            },
        };
        self.access_wizard = Some(wizard);
        submit
    }

    fn handle_permission_confirm(&mut self, key: KeyEvent) -> Option<Action> {
        let pending = self.confirm_permission_answer.take()?;
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                self.make_answer_action(&pending.open, &pending.choice)
            }
            _ => None,
        }
    }

    fn handle_restart_confirm(&mut self, key: KeyEvent) -> Option<Action> {
        self.confirm_restart_supervisor = false;
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => Some(Action::RestartSupervisor),
            _ => None,
        }
    }

    fn handle_stop_supervisor_confirm(&mut self, key: KeyEvent) -> Option<Action> {
        self.confirm_stop_supervisor = false;
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => Some(Action::StopSupervisor),
            _ => None,
        }
    }

    fn handle_new_session_confirm(&mut self, key: KeyEvent, stream: StreamKey) -> Option<Action> {
        self.confirm_new_session = None;
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                let command = Json::object(vec![
                    ("command", Json::string("new_session")),
                    ("stream", Json::string(stream.as_str())),
                ]);
                Some(Action::Request { tag: RequestTag::NewSession(stream), command })
            }
            _ => None,
        }
    }

    fn handle_stop_stream_confirm(&mut self, key: KeyEvent, stream: StreamKey) -> Option<Action> {
        self.confirm_stop_stream = None;
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => self.stop_stream_action_for(&stream),
            _ => None,
        }
    }

    /// Inserts pasted text into an open input box at the cursor, keeping line breaks and the cap.
    pub fn apply_paste(&mut self, text: &str) {
        if self.mode != Mode::Input {
            return;
        }
        self.input.insert_text(text);
    }

    fn input_height(&self, width: u16, height: u16) -> u16 {
        if self.mode != Mode::Input {
            return 3;
        }
        let wrap_width = usize::from(width.saturating_sub(2)).max(1);
        let (rows, _) = wrapped_input_display(&self.input.text(), self.input.cursor, wrap_width);
        let rows = rows.len().min(INPUT_MAX_ROWS);
        let menu_rows = self.visible_slash_matches().len().min(SLASH_MENU_MAX_ROWS);
        let cap = usize::from(height.saturating_sub(11))
            .clamp(3, INPUT_MAX_ROWS.saturating_add(SLASH_MENU_MAX_ROWS).saturating_add(2));
        let height = rows.saturating_add(menu_rows).saturating_add(2).max(3).min(cap);
        u16::try_from(height).unwrap_or(3)
    }

    fn slash_query(&self) -> Option<String> {
        if self.mode != Mode::Input {
            return None;
        }
        let before = self.input.text_before_cursor();
        if before.contains('\n') {
            return None;
        }
        let trimmed = before.trim_start();
        let name = trimmed.strip_prefix('/')?;
        if name.chars().any(char::is_whitespace) {
            return None;
        }
        Some(name.to_ascii_lowercase())
    }

    fn visible_slash_matches(&self) -> Vec<&'static SlashCommand> {
        if self.autocomplete_hidden {
            return Vec::new();
        }
        let Some(query) = self.slash_query() else {
            return Vec::new();
        };
        SLASH_COMMANDS.iter().filter(|command| command.name.to_ascii_lowercase().contains(&query)).collect()
    }

    fn selected_slash_command(&self) -> Option<&'static SlashCommand> {
        let matches = self.visible_slash_matches();
        if matches.is_empty() {
            return None;
        }
        let index = self.autocomplete_cursor.min(matches.len().saturating_sub(1));
        matches.get(index).copied()
    }

    fn slash_model(&mut self, args: &str) -> Option<Action> {
        let key = match self.selected_key() {
            Some(key) => key,
            None => {
                self.last_error = Some("no stream is selected".to_owned());
                return None;
            }
        };
        let arg = args.trim();
        if arg.is_empty() {
            return self.model_list_action();
        }
        let (provider, model) = match arg.split_once('/') {
            Some((provider, model)) if !provider.is_empty() && !model.is_empty() => {
                (Some(provider.to_owned()), model.to_owned())
            }
            Some(_) => {
                self.last_error = Some(format!("`/model` expects `provider/model`, not `{arg}`"));
                return None;
            }
            None => (None, arg.to_owned()),
        };
        let mut fields = vec![
            ("command".to_owned(), Json::string("set_model")),
            ("stream".to_owned(), Json::string(key.as_str())),
            ("model".to_owned(), Json::string(model)),
        ];
        if let Some(provider) = provider {
            fields.push(("provider".to_owned(), Json::string(provider)));
        }
        Some(Action::Request { tag: RequestTag::SetModel, command: Json::Object(fields) })
    }

    fn slash_group(&mut self, args: &str) -> Option<Action> {
        let key = match self.selected_key() {
            Some(key) => key,
            None => {
                self.last_error = Some("no stream is selected".to_owned());
                return None;
            }
        };
        let name = args.trim();
        let group = if name.is_empty() { Json::Null } else { Json::string(name.to_owned()) };
        let command = Json::object(vec![
            ("command", Json::string("set_group")),
            ("stream", Json::string(key.as_str())),
            ("group", group),
        ]);
        Some(Action::Request { tag: RequestTag::SetGroup { key }, command })
    }

    fn slash_thinking(&mut self, args: &str) -> Option<Action> {
        let key = match self.selected_key() {
            Some(key) => key,
            None => {
                self.last_error = Some("no stream is selected".to_owned());
                return None;
            }
        };
        let level = args.trim();
        if level.is_empty() {
            self.open_thinking_picker();
            return None;
        }
        if level.chars().any(char::is_whitespace) {
            self.last_error = Some(format!("`/thinking` expects one level name, not `{level}`"));
            return None;
        }
        let command = Json::object(vec![
            ("command", Json::string("set_thinking_level")),
            ("stream", Json::string(key.as_str())),
            ("level", Json::string(level.to_owned())),
        ]);
        Some(Action::Request { tag: RequestTag::SetThinkingLevel { key, level: level.to_owned() }, command })
    }

    fn open_thinking_picker(&mut self) {
        let Some(view) = self.streams.get(self.selected) else {
            self.last_error = Some("no stream is selected".to_owned());
            return;
        };
        let mut levels: Vec<String> = THINKING_LEVELS.iter().map(|level| (*level).to_owned()).collect();
        if let Some(current) = &view.thinking_level
            && !levels.contains(current)
        {
            levels.insert(0, current.clone());
        }
        let cursor = view
            .thinking_level
            .as_ref()
            .and_then(|current| levels.iter().position(|level| level == current))
            .unwrap_or(0);
        self.thinking_picker = Some(ThinkingPickerState {
            key: view.key.clone(),
            levels,
            current: view.thinking_level.clone(),
            query: String::new(),
            cursor,
        });
        self.mode = Mode::ThinkingPicker;
        self.last_error = None;
    }

    fn move_thinking_picker_cursor(&mut self, forward: bool, step: usize) {
        let Some(picker) = self.thinking_picker.as_ref() else {
            return;
        };
        let total = thinking_picker_filtered(picker).len();
        let Some(picker) = self.thinking_picker.as_mut() else {
            return;
        };
        if total == 0 {
            return;
        }
        let last = total.saturating_sub(1);
        picker.cursor =
            if forward { picker.cursor.saturating_add(step).min(last) } else { picker.cursor.saturating_sub(step) };
    }

    fn handle_thinking_picker_key(&mut self, key: KeyEvent) -> Option<Action> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Esc => {
                self.thinking_picker = None;
                self.mode = Mode::Normal;
                None
            }
            KeyCode::Up => {
                self.move_thinking_picker_cursor(false, 1);
                None
            }
            KeyCode::Down => {
                self.move_thinking_picker_cursor(true, 1);
                None
            }
            KeyCode::PageDown => {
                self.move_thinking_picker_cursor(true, 10);
                None
            }
            KeyCode::PageUp => {
                self.move_thinking_picker_cursor(false, 10);
                None
            }
            KeyCode::Home => {
                if let Some(picker) = self.thinking_picker.as_mut() {
                    picker.cursor = 0;
                }
                None
            }
            KeyCode::End => {
                let picker = self.thinking_picker.as_ref()?;
                let last = thinking_picker_filtered(picker).len().saturating_sub(1);
                if let Some(picker) = self.thinking_picker.as_mut() {
                    picker.cursor = last;
                }
                None
            }
            KeyCode::Enter => {
                let picker = self.thinking_picker.as_ref()?;
                let filtered = thinking_picker_filtered(picker);
                let level = filtered.get(picker.cursor).map(|level| (*level).clone())?;
                let key = picker.key.clone();
                self.thinking_picker = None;
                self.mode = Mode::Normal;
                let command = Json::object(vec![
                    ("command", Json::string("set_thinking_level")),
                    ("stream", Json::string(key.as_str())),
                    ("level", Json::string(level.clone())),
                ]);
                Some(Action::Request { tag: RequestTag::SetThinkingLevel { key, level }, command })
            }
            KeyCode::Backspace => {
                if let Some(picker) = self.thinking_picker.as_mut() {
                    picker.query.pop();
                    picker.cursor = 0;
                }
                None
            }
            KeyCode::Char('n') if ctrl => {
                self.move_thinking_picker_cursor(true, 1);
                None
            }
            KeyCode::Char('p') if ctrl => {
                self.move_thinking_picker_cursor(false, 1);
                None
            }
            KeyCode::Char('d') if ctrl => {
                self.move_thinking_picker_cursor(true, 10);
                None
            }
            KeyCode::Char('u') if ctrl => {
                if let Some(picker) = self.thinking_picker.as_mut() {
                    picker.query.clear();
                    picker.cursor = 0;
                }
                None
            }
            KeyCode::Char(ch) if !ctrl && !alt => {
                if let Some(picker) = self.thinking_picker.as_mut() {
                    if picker.query.chars().count() < 128 {
                        picker.query.push(ch);
                    }
                    picker.cursor = 0;
                }
                None
            }
            _ => None,
        }
    }

    fn submit_prompt(&mut self) -> Option<Action> {
        let text = self.input.text().trim().to_owned();
        self.remember_prompt(&text);
        self.input.clear();
        self.save_draft_for_selected();
        self.mode = Mode::Normal;
        if text.is_empty() {
            self.last_error = Some("an empty prompt is not sent".to_owned());
            return None;
        }
        if text.starts_with('/')
            && let Some((command, args)) = parse_slash_command(&text)
        {
            if command.args.is_empty() && !args.trim().is_empty() {
                self.last_error = Some(format!("`/{}` takes no arguments", command.name));
                return None;
            }
            match command.name {
                "model" => return self.slash_model(args),
                "thinking" => return self.slash_thinking(args),
                "group" => return self.slash_group(args),
                "tasks" => return self.slash_tasks(args),
                "reasoning" => {
                    self.reasoning_overlay = true;
                    self.reasoning_scroll = 0;
                    return None;
                }
                "access" => {
                    self.access_overlay = true;
                    self.access_scroll = 0;
                    let command = Json::object(vec![("command", Json::string("chief_access"))]);
                    return Some(Action::Request { tag: RequestTag::ChiefAccess, command });
                }
                "new" => {
                    let _ = self.new_session_action();
                    return None;
                }
                "abort" => return self.abort_action(),
                "wake" => return self.start_stream_action(),
                "sleep" => {
                    self.request_stop_stream();
                    return None;
                }
                "select" => {
                    self.toggle_select_mode();
                    return None;
                }
                "zoom" => {
                    self.zoom = !self.zoom;
                    return None;
                }
                "refresh" => {
                    self.refresh_needed = true;
                    return None;
                }
                "supervisor" => {
                    self.supervisor_panel = true;
                    return None;
                }
                "stop-supervisor" => {
                    self.confirm_stop_supervisor = true;
                    return None;
                }
                "help" => {
                    self.help_overlay = true;
                    self.help_scroll = 0;
                    return None;
                }
                "quit" => return Some(Action::Quit),
                _ => {}
            }
        }
        let key = self.selected_key()?;
        if text.starts_with('!') {
            let command = text.strip_prefix("!!").or_else(|| text.strip_prefix('!')).unwrap_or_default().trim();
            if command.is_empty() {
                self.last_error = Some("a terminal command after `!` is empty".to_owned());
                return None;
            }
            let shell = Json::object(vec![
                ("command", Json::string("run_command")),
                ("stream", Json::string(key.as_str())),
                ("text", Json::string(command.to_owned())),
                ("exclude_from_context", Json::Bool(true)),
            ]);
            return Some(Action::Request { tag: RequestTag::RunCommand(key), command: shell });
        }
        let command = Json::object(vec![
            ("command", Json::string("prompt")),
            ("stream", Json::string(key.as_str())),
            ("text", Json::string(text)),
        ]);
        Some(Action::Request { tag: RequestTag::Prompt(key), command })
    }

    fn submit_steer(&mut self) -> Option<Action> {
        let text = self.input.text().trim().to_owned();
        self.remember_prompt(&text);
        self.input.clear();
        self.save_draft_for_selected();
        self.mode = Mode::Normal;
        if text.is_empty() {
            self.last_error = Some("an empty steering message is not sent".to_owned());
            return None;
        }
        let key = self.selected_key()?;
        let command = Json::object(vec![
            ("command", Json::string("steer")),
            ("stream", Json::string(key.as_str())),
            ("text", Json::string(text)),
        ]);
        Some(Action::Request { tag: RequestTag::Steer(key), command })
    }

    fn handle_input_key(&mut self, key: KeyEvent) -> Option<Action> {
        let before = self.input.text();
        let result = self.handle_input_key_inner(key);
        if self.input.text() != before {
            self.autocomplete_cursor = 0;
            self.autocomplete_hidden = false;
        }
        result
    }

    fn handle_input_key_inner(&mut self, key: KeyEvent) -> Option<Action> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let menu_matches = self.visible_slash_matches();
        let menu_open = !menu_matches.is_empty();
        match key.code {
            KeyCode::Esc => {
                if menu_open {
                    self.autocomplete_hidden = true;
                    return None;
                }
                self.mode = Mode::Normal;
                self.input.exit_history();
                self.save_draft_for_selected();
                None
            }
            KeyCode::Tab if menu_open => {
                if let Some(command) = self.selected_slash_command() {
                    self.input.clear();
                    self.input.insert_text(&format!("/{} ", command.name));
                    self.autocomplete_hidden = true;
                    self.autocomplete_cursor = 0;
                }
                None
            }
            KeyCode::Char('c') if ctrl => {
                if self.input.is_empty() {
                    Some(Action::Quit)
                } else {
                    self.input.clear();
                    None
                }
            }
            KeyCode::Char('d') if ctrl => {
                if self.input.is_empty() {
                    Some(Action::Quit)
                } else {
                    self.input.delete_forward();
                    None
                }
            }
            KeyCode::Char('j') if ctrl => {
                self.input.insert_char('\n');
                None
            }
            KeyCode::Char('s') if ctrl => self.submit_steer(),
            KeyCode::Char('a') if ctrl => {
                self.input.move_line_start();
                None
            }
            KeyCode::Char('e') if ctrl => {
                self.input.move_line_end();
                None
            }
            KeyCode::Char('b') if ctrl => {
                self.input.move_left();
                None
            }
            KeyCode::Char('f') if ctrl => {
                self.input.move_right();
                None
            }
            KeyCode::Char('b') if alt => {
                self.input.move_word_left();
                None
            }
            KeyCode::Char('f') if alt => {
                self.input.move_word_right();
                None
            }
            KeyCode::Char('w') if ctrl => {
                self.input.delete_word_backward();
                None
            }
            KeyCode::Char('u') if ctrl => {
                self.input.delete_to_line_start();
                None
            }
            KeyCode::Char('k') if ctrl => {
                self.input.delete_to_line_end();
                None
            }
            KeyCode::Char('y') if ctrl => {
                self.input.yank();
                None
            }
            KeyCode::Char('d') if alt => {
                self.input.delete_word_forward();
                None
            }
            KeyCode::Enter => {
                if shift || alt {
                    self.input.insert_char('\n');
                    return None;
                }
                if menu_open && let Some(command) = self.selected_slash_command() {
                    self.input.clear();
                    self.input.insert_text(&format!("/{}", command.name));
                    return self.submit_prompt();
                }
                if self.input.char_before_cursor() == Some('\\') {
                    self.input.backspace();
                    self.input.insert_char('\n');
                    return None;
                }
                self.submit_prompt()
            }
            KeyCode::Backspace => {
                self.input.backspace();
                None
            }
            KeyCode::Delete => {
                self.input.delete_forward();
                None
            }
            KeyCode::Left => {
                self.input.move_left();
                None
            }
            KeyCode::Right => {
                self.input.move_right();
                None
            }
            KeyCode::Home => {
                self.input.move_line_start();
                None
            }
            KeyCode::End => {
                self.input.move_line_end();
                None
            }
            KeyCode::Up => {
                if menu_open {
                    let last = menu_matches.len().saturating_sub(1);
                    self.autocomplete_cursor = if self.autocomplete_cursor == 0 {
                        last
                    } else {
                        self.autocomplete_cursor.saturating_sub(1).min(last)
                    };
                    return None;
                }
                if self.input.move_up() {
                    return None;
                }
                if self.input.is_empty() || self.input.is_browsing_history() || self.input.line_col() == 0 {
                    self.input.history_previous();
                } else {
                    self.input.move_line_start();
                }
                None
            }
            KeyCode::Down => {
                if menu_open {
                    let last = menu_matches.len().saturating_sub(1);
                    self.autocomplete_cursor = self.autocomplete_cursor.saturating_add(1).min(last);
                    return None;
                }
                if self.input.move_down() {
                    return None;
                }
                if self.input.is_browsing_history() {
                    self.input.history_next();
                } else {
                    self.input.move_line_end();
                }
                None
            }
            KeyCode::Char(ch) if !ctrl => {
                self.input.insert_char(ch);
                None
            }
            _ => None,
        }
    }

    fn move_picker_cursor(&mut self, forward: bool, step: usize) {
        let Some(picker) = self.picker.as_ref() else {
            return;
        };
        let total = picker_filtered(picker).len();
        let Some(picker) = self.picker.as_mut() else {
            return;
        };
        if total == 0 {
            return;
        }
        let last = total.saturating_sub(1);
        picker.cursor =
            if forward { picker.cursor.saturating_add(step).min(last) } else { picker.cursor.saturating_sub(step) };
    }

    fn handle_picker_key(&mut self, key: KeyEvent) -> Option<Action> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Esc => {
                self.picker = None;
                self.mode = Mode::Normal;
                None
            }
            KeyCode::Up => {
                self.move_picker_cursor(false, 1);
                None
            }
            KeyCode::Down => {
                self.move_picker_cursor(true, 1);
                None
            }
            KeyCode::PageDown => {
                self.move_picker_cursor(true, 10);
                None
            }
            KeyCode::PageUp => {
                self.move_picker_cursor(false, 10);
                None
            }
            KeyCode::Home => {
                if let Some(picker) = self.picker.as_mut() {
                    picker.cursor = 0;
                }
                None
            }
            KeyCode::End => {
                let picker = self.picker.as_ref()?;
                let last = picker_filtered(picker).len().saturating_sub(1);
                if let Some(picker) = self.picker.as_mut() {
                    picker.cursor = last;
                }
                None
            }
            KeyCode::Enter => {
                let picker = self.picker.as_ref()?;
                let filtered = picker_filtered(picker);
                let model = filtered.get(picker.cursor).map(|model| (*model).clone())?;
                let key = picker.key.clone();
                self.picker = None;
                self.mode = Mode::Normal;
                let mut fields = vec![
                    ("command".to_owned(), Json::string("set_model")),
                    ("stream".to_owned(), Json::string(key.as_str())),
                    ("model".to_owned(), Json::string(model.model.clone())),
                ];
                if let Some(provider) = &model.provider {
                    fields.push(("provider".to_owned(), Json::string(provider.clone())));
                }
                Some(Action::Request { tag: RequestTag::SetModel, command: Json::Object(fields) })
            }
            KeyCode::Backspace => {
                if let Some(picker) = self.picker.as_mut() {
                    picker.query.pop();
                    picker.cursor = 0;
                }
                None
            }
            KeyCode::Char('n') if ctrl => {
                self.move_picker_cursor(true, 1);
                None
            }
            KeyCode::Char('p') if ctrl => {
                self.move_picker_cursor(false, 1);
                None
            }
            KeyCode::Char('d') if ctrl => {
                self.move_picker_cursor(true, 10);
                None
            }
            KeyCode::Char('u') if ctrl => {
                if let Some(picker) = self.picker.as_mut() {
                    picker.query.clear();
                    picker.cursor = 0;
                }
                None
            }
            KeyCode::Char(ch) if !ctrl && !alt => {
                if let Some(picker) = self.picker.as_mut() {
                    if picker.query.chars().count() < 128 {
                        picker.query.push(ch);
                    }
                    picker.cursor = 0;
                }
                None
            }
            _ => None,
        }
    }

    fn toggle_select_mode(&mut self) {
        if self.select_mode {
            self.leave_select_mode();
        } else {
            self.enter_select_mode();
        }
    }

    fn enter_select_mode(&mut self) {
        self.select_mode = true;
        self.pending_count = None;
        self.pending_g = false;
        let lines = self.selected_log_text_lines();
        let cursor = self.initial_log_cursor(&lines);
        let row = cursor.row;
        self.log_cursor = Some(cursor);
        self.reveal_log_row(row, lines.len());
    }

    fn leave_select_mode(&mut self) {
        self.select_mode = false;
        self.log_cursor = None;
        self.pending_count = None;
        self.pending_g = false;
    }

    fn initial_log_cursor(&self, lines: &[String]) -> LogCursor {
        let mut row = lines.len().saturating_sub(1);
        if let (Some(key), Some(message_index)) = (self.selected_key(), self.message_cursor) {
            let width = self.transcript_width.get().max(1);
            let entries = self.transcript_entries(&key, width);
            if let Some(position) = entries.iter().position(|(_, _, tag)| *tag == Some(message_index)) {
                row = position;
            }
        }
        LogCursor { row, col: 0, visual: None }
    }

    fn selected_log_text_lines(&self) -> Vec<String> {
        let Some(key) = self.selected_key() else {
            return Vec::new();
        };
        let width = self.transcript_width.get().max(1);
        self.transcript_entries(&key, width).into_iter().map(|(line, _, _)| log_line_text(&line)).collect()
    }

    fn reveal_log_row(&mut self, row: usize, total: usize) {
        let visible = self.transcript_height.get().max(1);
        let max_scroll = total.saturating_sub(visible);
        let scroll = self.scroll.min(max_scroll);
        let end = total.saturating_sub(scroll);
        let start = end.saturating_sub(visible);
        let new_scroll = if row < start {
            let desired_end = row.saturating_add(visible).min(total);
            total.saturating_sub(desired_end)
        } else if row >= end {
            let desired_end = row.saturating_add(1).min(total);
            total.saturating_sub(desired_end)
        } else {
            scroll
        };
        self.scroll = new_scroll.min(max_scroll);
        self.transcript_max_scroll.set(max_scroll);
        if self.scroll == 0
            && let Some(key) = self.selected_key()
        {
            self.mark_seen(&key);
        }
    }

    fn handle_log_vim_key(&mut self, key: KeyEvent) -> Option<Action> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if key.code == KeyCode::Char('c') && ctrl {
            return Some(Action::Quit);
        }
        match key.code {
            KeyCode::Esc => {
                let had_visual = self.log_cursor.as_mut().is_some_and(|cursor| cursor.visual.take().is_some());
                self.pending_count = None;
                self.pending_g = false;
                if !had_visual {
                    self.leave_select_mode();
                }
                return None;
            }
            KeyCode::Char('s') if !ctrl => {
                self.leave_select_mode();
                return None;
            }
            _ => {}
        }
        if let KeyCode::Char(ch) = key.code
            && ch.is_ascii_digit()
            && !ctrl
        {
            if ch == '0' && self.pending_count.is_none() {
                // Zero is the line-start motion unless a count is already being typed.
            } else {
                if let Some(digit) = ch.to_digit(10) {
                    let count =
                        self.pending_count.unwrap_or(0).saturating_mul(10).saturating_add(digit as usize).min(9999);
                    self.pending_count = Some(count);
                }
                return None;
            }
        }
        if self.pending_g {
            self.pending_g = false;
            if key.code == KeyCode::Char('g') {
                let count = self.pending_count.take();
                let lines = self.selected_log_text_lines();
                if lines.is_empty() {
                    self.last_error = Some("this stream has no transcript text to move through".to_owned());
                    return None;
                }
                let row = count.map(|n| n.saturating_sub(1)).unwrap_or(0);
                let mut cursor = self.log_cursor.clone().unwrap_or(LogCursor { row, col: 0, visual: None });
                cursor.row = row;
                cursor.col = 0;
                let cursor = clamp_log_cursor(cursor, &lines);
                let target = cursor.row;
                self.log_cursor = Some(cursor);
                self.reveal_log_row(target, lines.len());
                return None;
            }
        }
        if key.code == KeyCode::Char('g') && !ctrl {
            self.pending_g = true;
            return None;
        }
        let count_opt = self.pending_count.take();
        let count = count_opt.unwrap_or(1).max(1);
        let lines = self.selected_log_text_lines();
        if lines.is_empty() {
            self.last_error = Some("this stream has no transcript text to move through".to_owned());
            return None;
        }
        let mut cursor = self.log_cursor.clone().unwrap_or_else(|| self.initial_log_cursor(&lines));
        cursor = clamp_log_cursor(cursor, &lines);
        let half = (self.transcript_height.get().max(1) / 2).max(1);
        match key.code {
            KeyCode::Char('h') | KeyCode::Left => {
                cursor.col = cursor.col.saturating_sub(count);
            }
            KeyCode::Char('l') | KeyCode::Right => {
                cursor.col = cursor.col.saturating_add(count);
            }
            KeyCode::Char('j') | KeyCode::Down => {
                cursor.row = cursor.row.saturating_add(count).min(lines.len().saturating_sub(1));
            }
            KeyCode::Char('k') | KeyCode::Up => {
                cursor.row = cursor.row.saturating_sub(count);
            }
            KeyCode::Char('0') | KeyCode::Home => cursor.col = 0,
            KeyCode::Char('^') => {
                cursor.col = lines
                    .get(cursor.row)
                    .map(|line| line.chars().take_while(|ch| ch.is_whitespace()).count())
                    .unwrap_or(0);
            }
            KeyCode::Char('$') | KeyCode::End => {
                cursor.col = lines.get(cursor.row).map(|line| line.chars().count().saturating_sub(1)).unwrap_or(0);
            }
            KeyCode::Char('w') => {
                let (row, col) = log_word_forward(&lines, cursor.row, cursor.col, count);
                cursor.row = row;
                cursor.col = col;
            }
            KeyCode::Char('b') => {
                let (row, col) = log_word_backward(&lines, cursor.row, cursor.col, count);
                cursor.row = row;
                cursor.col = col;
            }
            KeyCode::Char('e') => {
                let (row, col) = log_word_end(&lines, cursor.row, cursor.col, count);
                cursor.row = row;
                cursor.col = col;
            }
            KeyCode::Char('G') => {
                cursor.row = if count_opt.is_some() {
                    count.saturating_sub(1).min(lines.len().saturating_sub(1))
                } else {
                    lines.len().saturating_sub(1)
                };
            }
            KeyCode::PageDown => {
                let page = self.transcript_height.get().max(1);
                cursor.row = cursor.row.saturating_add(page.saturating_mul(count)).min(lines.len().saturating_sub(1));
            }
            KeyCode::PageUp => {
                let page = self.transcript_height.get().max(1);
                cursor.row = cursor.row.saturating_sub(page.saturating_mul(count));
            }
            KeyCode::Char('d') if ctrl => {
                cursor.row = cursor.row.saturating_add(half.saturating_mul(count)).min(lines.len().saturating_sub(1));
            }
            KeyCode::Char('u') if ctrl => {
                cursor.row = cursor.row.saturating_sub(half.saturating_mul(count));
            }
            KeyCode::Char('v') if !ctrl => {
                cursor.visual = match cursor.visual {
                    Some(visual) if visual.kind == LogVisualKind::Char => None,
                    Some(visual) => Some(LogVisual {
                        anchor_row: visual.anchor_row,
                        anchor_col: visual.anchor_col,
                        kind: LogVisualKind::Char,
                    }),
                    None => {
                        Some(LogVisual { anchor_row: cursor.row, anchor_col: cursor.col, kind: LogVisualKind::Char })
                    }
                };
            }
            KeyCode::Char('V') if !ctrl => {
                cursor.visual = match cursor.visual {
                    Some(visual) if visual.kind == LogVisualKind::Line => None,
                    Some(visual) => Some(LogVisual {
                        anchor_row: visual.anchor_row,
                        anchor_col: visual.anchor_col,
                        kind: LogVisualKind::Line,
                    }),
                    None => {
                        Some(LogVisual { anchor_row: cursor.row, anchor_col: cursor.col, kind: LogVisualKind::Line })
                    }
                };
            }
            KeyCode::Char('o') if !ctrl => {
                if let Some(visual) = &mut cursor.visual {
                    std::mem::swap(&mut visual.anchor_row, &mut cursor.row);
                    std::mem::swap(&mut visual.anchor_col, &mut cursor.col);
                }
            }
            KeyCode::Char('y') if !ctrl => {
                let key = self.selected_key()?;
                let (text, label) = if let Some(visual) = cursor.visual {
                    let Some(text) = log_visual_text(&cursor, &lines) else {
                        self.last_error = Some("nothing is selected to yank".to_owned());
                        return None;
                    };
                    if text.is_empty() {
                        self.last_error = Some("nothing is selected to yank".to_owned());
                        return None;
                    }
                    let label = match visual.kind {
                        LogVisualKind::Char => "selected text".to_owned(),
                        LogVisualKind::Line => {
                            let first = visual.anchor_row.min(cursor.row).saturating_add(1);
                            let last = visual.anchor_row.max(cursor.row).saturating_add(1);
                            if first == last {
                                format!("log line {first}")
                            } else {
                                format!("log lines {first}-{last}")
                            }
                        }
                    };
                    cursor.visual = None;
                    (text, label)
                } else {
                    let Some(line) = lines.get(cursor.row) else {
                        self.last_error = Some("nothing is selected to yank".to_owned());
                        return None;
                    };
                    if line.is_empty() {
                        self.last_error = Some("this transcript line is empty".to_owned());
                        return None;
                    }
                    (line.clone(), format!("log line {}", cursor.row.saturating_add(1)))
                };
                self.log_cursor = Some(clamp_log_cursor(cursor, &lines));
                let bounded = bounded_clipboard_text(&text);
                let label = if bounded.truncated {
                    format!("{label} (truncated to {CLIPBOARD_CHAR_LIMIT} characters)")
                } else {
                    label
                };
                return Some(Action::Copy { text: bounded.text, stream: key.to_string(), label });
            }
            _ => return None,
        }
        let cursor = clamp_log_cursor(cursor, &lines);
        let row = cursor.row;
        self.log_cursor = Some(cursor);
        self.reveal_log_row(row, lines.len());
        None
    }

    fn handle_normal_key(&mut self, mut key: KeyEvent) -> Option<Action> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if key.code == KeyCode::Char('c') && ctrl {
            return Some(Action::Quit);
        }
        if self.select_mode {
            return self.handle_log_vim_key(key);
        }
        if ctrl {
            match key.code {
                KeyCode::Char('d') => {
                    let count = self.take_count().unwrap_or(10);
                    self.half_page(true, count);
                    return None;
                }
                KeyCode::Char('u') => {
                    let count = self.take_count().unwrap_or(10);
                    self.half_page(false, count);
                    return None;
                }
                KeyCode::Char('n') => {
                    self.pending_count = None;
                    self.pending_g = false;
                    self.search_next(true);
                    return None;
                }
                KeyCode::Char('p') => {
                    self.pending_count = None;
                    self.pending_g = false;
                    self.search_next(false);
                    return None;
                }
                _ => {}
            }
            key.modifiers = KeyModifiers::NONE;
        }
        let answering = !self.permissions.is_empty();
        if let KeyCode::Char(ch) = key.code
            && ch.is_ascii_digit()
            && !key.modifiers.contains(KeyModifiers::ALT)
            && !answering
        {
            if ch == '0' && self.pending_count.is_none() {
                return None;
            }
            if let Some(digit) = ch.to_digit(10) {
                let count = self.pending_count.unwrap_or(0).saturating_mul(10).saturating_add(digit as usize).min(9999);
                self.pending_count = Some(count);
            }
            return None;
        }
        if self.pending_g {
            self.pending_g = false;
            if key.code == KeyCode::Char('g') {
                self.pending_count = None;
                self.motion_to_edge(true, None);
                return None;
            }
        }
        if key.code == KeyCode::Char('g') {
            self.pending_g = true;
            return None;
        }
        if key.code == KeyCode::Char('G') {
            let count = self.take_count();
            self.pending_g = false;
            self.motion_to_edge(false, count);
            return None;
        }
        let count_opt = self.take_count();
        let count = count_opt.unwrap_or(1).max(1);
        if self.supervisor_panel {
            match key.code {
                KeyCode::Esc | KeyCode::Char('p') => {
                    self.supervisor_panel = false;
                    return None;
                }
                KeyCode::Char('r') => return self.reload_supervisor_action(),
                KeyCode::Char('R') => {
                    self.confirm_restart_supervisor = true;
                    return None;
                }
                KeyCode::Char('S') => {
                    self.confirm_stop_supervisor = true;
                    return None;
                }
                _ => {}
            }
        }
        match key.code {
            KeyCode::Char('?') => {
                self.help_overlay = true;
                self.help_scroll = 0;
                None
            }
            KeyCode::Char('q') => Some(Action::Quit),
            KeyCode::Esc => {
                self.last_error = None;
                self.notice = None;
                None
            }
            KeyCode::Tab | KeyCode::Char('l') => {
                let next = self.next_focus();
                self.set_focus(next);
                None
            }
            KeyCode::Char('h') => {
                let previous = self.previous_focus();
                self.set_focus(previous);
                None
            }
            KeyCode::Char('j') | KeyCode::Down => {
                self.move_focus_by(true, count);
                None
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.move_focus_by(false, count);
                None
            }
            KeyCode::Char('J') => {
                self.move_message_cursor(true, count);
                None
            }
            KeyCode::Char('K') => {
                self.move_message_cursor(false, count);
                None
            }
            KeyCode::Char('/') => {
                self.mode = Mode::Search;
                self.search_query.clear();
                self.last_error = None;
                None
            }
            KeyCode::Char(' ') => self.toggle_chief(),
            KeyCode::Char(']') => self.jump_attention(true),
            KeyCode::Char('[') => self.jump_attention(false),
            KeyCode::PageDown => {
                if self.focus == Focus::Tasks {
                    self.scroll_tasks_by(true, 10);
                } else if !self.permissions.is_empty() {
                    self.scroll_permission_text(true, 10);
                } else {
                    self.scroll_log_by(true, 10);
                }
                None
            }
            KeyCode::PageUp => {
                if self.focus == Focus::Tasks {
                    self.scroll_tasks_by(false, 10);
                } else if !self.permissions.is_empty() {
                    self.scroll_permission_text(false, 10);
                } else {
                    self.scroll_log_by(false, 10);
                }
                None
            }
            KeyCode::Enter if self.focus == Focus::Log && self.toggle_collapse_at_cursor() => None,
            KeyCode::Enter if self.focus == Focus::Streams && self.selected_group.is_some() => {
                if let Some(group) = self.selected_group.clone() {
                    self.toggle_group_collapse(&group);
                }
                None
            }
            KeyCode::Char('i') | KeyCode::Enter => {
                if self.selected_key().is_none() {
                    self.last_error = Some("no stream is selected".to_owned());
                    return None;
                }
                self.mode = Mode::Input;
                self.input.exit_history();
                self.autocomplete_cursor = 0;
                self.autocomplete_hidden = false;
                None
            }
            KeyCode::Char('y') => self.yank_action(false),
            KeyCode::Char('Y') => self.yank_action(true),
            KeyCode::Char('x') => self.abort_action(),
            KeyCode::Char('v') => {
                self.reasoning_overlay = true;
                self.reasoning_scroll = 0;
                None
            }
            KeyCode::Char('w') => self.start_stream_action(),
            KeyCode::Char('z') => {
                self.request_stop_stream();
                None
            }
            KeyCode::Char('m') => self.model_list_action(),
            KeyCode::Char('t') => {
                self.open_thinking_picker();
                None
            }
            KeyCode::Char('T') => {
                self.cycle_tasks_panel();
                None
            }
            KeyCode::Char('a') if !self.permissions.is_empty() => self.answer_shortcut('a'),
            KeyCode::Char('f') if !self.permissions.is_empty() => self.answer_shortcut('f'),
            KeyCode::Char('d') if !self.permissions.is_empty() => self.answer_shortcut('d'),
            KeyCode::Char(ch) if ch.is_ascii_digit() && !self.permissions.is_empty() => {
                let index = ch.to_digit(10).and_then(|digit| usize::try_from(digit).ok())?.checked_sub(1)?;
                self.answer_option(index)
            }
            KeyCode::Char('n') => self.new_session_action(),
            KeyCode::Char('s') => {
                self.toggle_select_mode();
                None
            }
            KeyCode::Char('o') | KeyCode::Char('O') => {
                self.zoom = !self.zoom;
                None
            }
            KeyCode::Char('+') | KeyCode::Char('=') => {
                if self.focus == Focus::Tasks {
                    self.adjust_tasks_width(true);
                } else {
                    self.adjust_streams_width(true);
                }
                None
            }
            KeyCode::Char('-') | KeyCode::Char('_') => {
                if self.focus == Focus::Tasks {
                    self.adjust_tasks_width(false);
                } else {
                    self.adjust_streams_width(false);
                }
                None
            }
            KeyCode::Char('p') => {
                self.supervisor_panel = true;
                None
            }
            KeyCode::Char('r') => {
                self.refresh_needed = true;
                None
            }
            _ => None,
        }
    }

    fn take_count(&mut self) -> Option<usize> {
        self.pending_count.take()
    }

    fn set_focus(&mut self, focus: Focus) {
        self.focus = focus;
        self.pending_count = None;
        self.pending_g = false;
        if focus == Focus::Log {
            self.ensure_message_cursor();
        }
    }

    fn ensure_message_cursor(&mut self) {
        let len = self.selected_key().and_then(|key| self.logs.get(&key)).map(Vec::len).unwrap_or(0);
        if len == 0 {
            self.message_cursor = None;
            return;
        }
        let cursor = self.message_cursor.unwrap_or(len.saturating_sub(1));
        self.message_cursor = Some(cursor.min(len.saturating_sub(1)));
    }

    fn scroll_log_by(&mut self, down: bool, lines: usize) {
        let max_scroll = self.transcript_max_scroll.get();
        if down {
            self.scroll = self.scroll.saturating_sub(lines).min(max_scroll);
            if self.scroll == 0
                && let Some(key) = self.selected_key()
            {
                self.mark_seen(&key);
            }
        } else {
            self.scroll = self.scroll.saturating_add(lines).min(max_scroll);
        }
    }

    fn half_page(&mut self, down: bool, lines: usize) {
        match self.focus {
            Focus::Streams | Focus::Inbox => self.move_focus_by(down, lines),
            Focus::Log => self.scroll_log_by(down, lines),
            Focus::Tasks => self.scroll_tasks_by(down, lines),
        }
    }

    fn move_focus_by(&mut self, forward: bool, count: usize) {
        let count = count.max(1);
        match self.focus {
            Focus::Streams => {
                let order = self.navigation_rows();
                let Some(current) = self.selected_row() else {
                    return;
                };
                let Some(position) = order.iter().position(|row| *row == current) else {
                    return;
                };
                let next_pos = if forward {
                    position.saturating_add(count).min(order.len().saturating_sub(1))
                } else {
                    position.saturating_sub(count)
                };
                if let Some(row) = order.get(next_pos).cloned()
                    && row != current
                {
                    self.activate_row(row);
                }
            }
            Focus::Inbox => {
                if self.permissions.is_empty() {
                    return;
                }
                let last = self.permissions.len().saturating_sub(1);
                let next = if forward {
                    self.permission_cursor.saturating_add(count).min(last)
                } else {
                    self.permission_cursor.saturating_sub(count)
                };
                if next != self.permission_cursor {
                    self.permission_cursor = next;
                    self.reset_permission_scroll();
                }
            }
            Focus::Log => {
                self.scroll_log_by(forward, count);
            }
            Focus::Tasks => {
                self.scroll_tasks_by(forward, count);
            }
        }
    }

    fn motion_to_edge(&mut self, top: bool, count: Option<usize>) {
        match self.focus {
            Focus::Streams => {
                let order = self.navigation_rows();
                if order.is_empty() {
                    return;
                }
                let position = match count {
                    Some(number) => number.saturating_sub(1).min(order.len().saturating_sub(1)),
                    None => {
                        if top {
                            0
                        } else {
                            order.len().saturating_sub(1)
                        }
                    }
                };
                if let Some(row) = order.get(position).cloned() {
                    self.activate_row(row);
                }
            }
            Focus::Inbox => {
                if self.permissions.is_empty() {
                    return;
                }
                let last = self.permissions.len().saturating_sub(1);
                self.permission_cursor = match count {
                    Some(number) => number.saturating_sub(1).min(last),
                    None => {
                        if top {
                            0
                        } else {
                            last
                        }
                    }
                };
                self.reset_permission_scroll();
            }
            Focus::Log => {
                let len = self.selected_key().and_then(|key| self.logs.get(&key)).map(Vec::len).unwrap_or(0);
                if len == 0 {
                    self.message_cursor = None;
                    self.scroll = 0;
                    return;
                }
                let target = match count {
                    Some(number) => number.saturating_sub(1).min(len.saturating_sub(1)),
                    None => {
                        if top {
                            0
                        } else {
                            len.saturating_sub(1)
                        }
                    }
                };
                self.reveal_event(target);
            }
            Focus::Tasks => {
                let limit = self.tasks_scroll_limit.get();
                let target = match count {
                    Some(number) => number.saturating_sub(1).min(limit),
                    None => {
                        if top {
                            0
                        } else {
                            limit
                        }
                    }
                };
                self.tasks_scroll = target;
            }
        }
    }

    fn command_output_block_at(&self, key: &StreamKey, index: usize) -> Option<(u64, String)> {
        let events = self.logs.get(key)?;
        if !matches!(events.get(index).map(|logged| &logged.event), Some(AgentEvent::CommandOutput { .. })) {
            return None;
        }
        let mut start = index;
        while start > 0
            && matches!(
                events.get(start.saturating_sub(1)).map(|logged| &logged.event),
                Some(AgentEvent::CommandOutput { .. })
            )
        {
            start = start.saturating_sub(1);
        }
        let mut text = String::new();
        let mut cursor = start;
        while let Some(AgentEvent::CommandOutput { text: part }) = events.get(cursor).map(|logged| &logged.event) {
            text.push_str(part);
            cursor = cursor.saturating_add(1);
        }
        let seq = events.get(start)?.seq;
        Some((seq, text))
    }

    fn long_collapse_entry(&self, key: &StreamKey, index: usize, width: usize) -> Option<(u64, usize)> {
        let events = self.logs.get(key)?;
        let logged = events.get(index)?;
        match &logged.event {
            AgentEvent::ToolResult { .. } => {
                let rows: usize = self
                    .palette
                    .event_lines(&logged.event, is_chief_stream(key))
                    .iter()
                    .map(|line| wrap_styled_line(line, width).len())
                    .sum();
                if rows > COLLAPSE_LINE_THRESHOLD { Some((logged.seq, rows)) } else { None }
            }
            AgentEvent::CommandOutput { .. } => {
                let (seq, text) = self.command_output_block_at(key, index)?;
                let rows: usize = self
                    .palette
                    .command_output_lines(&text)
                    .iter()
                    .map(|line| wrap_styled_line(line, width).len())
                    .sum();
                if rows > COLLAPSE_LINE_THRESHOLD { Some((seq, rows)) } else { None }
            }
            _ => None,
        }
    }

    fn toggle_collapse_at_cursor(&mut self) -> bool {
        let Some(key) = self.selected_key() else {
            return false;
        };
        let len = self.logs.get(&key).map(Vec::len).unwrap_or(0);
        if len == 0 {
            return false;
        }
        let index = self.message_cursor.unwrap_or(len.saturating_sub(1)).min(len.saturating_sub(1));
        self.message_cursor = Some(index);
        let width = self.transcript_width.get().max(1);
        let Some((seq, _)) = self.long_collapse_entry(&key, index, width) else {
            return false;
        };
        let entry = (key, seq);
        if !self.expanded_blocks.remove(&entry) {
            self.expanded_blocks.insert(entry);
        }
        self.reveal_event(index);
        true
    }

    fn move_message_cursor(&mut self, forward: bool, count: usize) {
        self.focus = Focus::Log;
        let len = self.selected_key().and_then(|key| self.logs.get(&key)).map(Vec::len).unwrap_or(0);
        if len == 0 {
            self.message_cursor = None;
            self.notice = Some("this stream has no messages to move through".to_owned());
            return;
        }
        let count = count.max(1);
        let current = self.message_cursor.unwrap_or(if forward { 0 } else { len.saturating_sub(1) });
        let next = if forward {
            current.saturating_add(count).min(len.saturating_sub(1))
        } else {
            current.saturating_sub(count)
        };
        self.reveal_event(next);
    }

    fn reveal_event(&mut self, index: usize) {
        let Some(key) = self.selected_key() else {
            return;
        };
        let len = self.logs.get(&key).map(Vec::len).unwrap_or(0);
        if len == 0 {
            self.message_cursor = None;
            return;
        }
        let index = index.min(len.saturating_sub(1));
        self.message_cursor = Some(index);
        let width = self.transcript_width.get().max(1);
        let visible = self.transcript_height.get().max(1);
        let entries = self.transcript_entries(&key, width);
        let total = entries.len();
        let max_scroll = total.saturating_sub(visible);
        self.transcript_max_scroll.set(max_scroll);
        let find_range = |wanted: usize| -> Option<(usize, usize)> {
            let mut range: Option<(usize, usize)> = None;
            for (row, (_, _, tag)) in entries.iter().enumerate() {
                if *tag == Some(wanted) {
                    range = Some(match range {
                        Some((first, _)) => (first, row),
                        None => (row, row),
                    });
                }
            }
            range
        };
        let mut range = find_range(index);
        if range.is_none() {
            let mut nearest: Option<(usize, usize)> = None;
            for (_, _, tag) in entries.iter() {
                if let Some(tag) = *tag {
                    let distance = tag.abs_diff(index);
                    if nearest.is_none_or(|(best, _)| distance < best) {
                        nearest = Some((distance, tag));
                    }
                }
            }
            if let Some((_, tag)) = nearest {
                range = find_range(tag);
            }
        }
        let Some((first, last)) = range else {
            return;
        };
        let end = total.saturating_sub(self.scroll.min(total));
        let start = end.saturating_sub(visible);
        if first >= start && last < end {
            return;
        }
        let mut desired_end = last.saturating_add(1).min(total).max(visible.min(total));
        let mut new_scroll = total.saturating_sub(desired_end).min(max_scroll);
        let new_end = total.saturating_sub(new_scroll);
        let new_start = new_end.saturating_sub(visible);
        if first < new_start {
            desired_end = first.saturating_add(visible).min(total);
            new_scroll = total.saturating_sub(desired_end).min(max_scroll);
        }
        self.scroll = new_scroll;
        if self.scroll == 0
            && let Some(key) = self.selected_key()
        {
            self.mark_seen(&key);
        }
    }

    fn handle_search_key(&mut self, key: KeyEvent) -> Option<Action> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => {
                self.mode = Mode::Normal;
                self.search_query.clear();
                None
            }
            KeyCode::Enter => {
                let query = self.search_query.trim().to_owned();
                if query.is_empty() {
                    self.mode = Mode::Normal;
                    self.search_query.clear();
                    return None;
                }
                self.last_search = Some(query);
                self.mode = Mode::Normal;
                self.focus = Focus::Log;
                self.search_next(true);
                None
            }
            KeyCode::Backspace => {
                self.search_query.pop();
                None
            }
            KeyCode::Char(ch) if ctrl && ch.eq_ignore_ascii_case(&'u') => {
                self.search_query.clear();
                None
            }
            KeyCode::Char(ch) if !ctrl && !ch.is_control() => {
                if self.search_query.chars().count() < 128 {
                    self.search_query.push(ch);
                }
                None
            }
            _ => None,
        }
    }

    fn event_search_text(&self, key: &StreamKey, event: &AgentEvent) -> String {
        self.palette
            .event_lines_with_width(event, is_chief_stream(key), 200)
            .iter()
            .map(|line| line.spans.iter().map(|span| span.content.as_ref()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn search_next(&mut self, forward: bool) {
        let Some(query) = self.last_search.clone().filter(|query| !query.is_empty()) else {
            self.notice = Some("no active transcript search — press / to search".to_owned());
            return;
        };
        let Some(key) = self.selected_key() else {
            self.notice = Some("no stream is selected to search".to_owned());
            return;
        };
        let needle = query.to_lowercase();
        let matches: Vec<bool> = self
            .logs
            .get(&key)
            .map(|events| {
                events
                    .iter()
                    .map(|logged| self.event_search_text(&key, &logged.event).to_lowercase().contains(&needle))
                    .collect()
            })
            .unwrap_or_default();
        let len = matches.len();
        if len == 0 || !matches.iter().any(|found| *found) {
            self.notice = Some(format!("no transcript match for `{query}` in stream `{key}`"));
            return;
        }
        let start = match (self.message_cursor, forward) {
            (Some(cursor), true) => cursor.saturating_add(1) % len,
            (Some(cursor), false) => cursor.saturating_add(len).saturating_sub(1) % len,
            (None, true) => 0,
            (None, false) => len.saturating_sub(1),
        };
        for step in 0..len {
            let index = if forward {
                start.saturating_add(step) % len
            } else {
                start.saturating_add(len).saturating_sub(step % len) % len
            };
            if matches.get(index).copied().unwrap_or(false) {
                self.focus = Focus::Log;
                self.reveal_event(index);
                self.notice = Some(format!("match for `{query}`: message {} of {len}", index.saturating_add(1)));
                return;
            }
        }
    }

    fn top_rows(&self) -> Vec<StreamRow> {
        let mut rows = Vec::new();
        let mut seen_groups: HashSet<String> = HashSet::new();
        for (index, view) in self.streams.iter().enumerate() {
            if is_pinned_stream(&view.key) {
                continue;
            }
            if let Some(group) = view.group.as_deref().filter(|group| !group.trim().is_empty()) {
                if seen_groups.insert(group.to_owned()) {
                    rows.push(StreamRow::Group(group.to_owned()));
                    if !self.collapsed_groups.contains(group) {
                        for (member_index, member) in self.streams.iter().enumerate() {
                            if !is_pinned_stream(&member.key) && member.group.as_deref() == Some(group) {
                                rows.push(StreamRow::Stream(member_index));
                            }
                        }
                    }
                }
            } else {
                rows.push(StreamRow::Stream(index));
            }
        }
        rows
    }

    fn navigation_rows(&self) -> Vec<StreamRow> {
        let mut rows = self.top_rows();
        if let Some(index) = self.streams.iter().position(|view| is_assistant_stream(&view.key)) {
            rows.push(StreamRow::Stream(index));
        }
        if let Some(index) = self.streams.iter().position(|view| is_chief_stream(&view.key)) {
            rows.push(StreamRow::Stream(index));
        }
        rows
    }

    fn selected_row(&self) -> Option<StreamRow> {
        if let Some(group) = &self.selected_group {
            return Some(StreamRow::Group(group.clone()));
        }
        self.streams.get(self.selected).map(|_| StreamRow::Stream(self.selected))
    }

    fn activate_row(&mut self, row: StreamRow) {
        match row {
            StreamRow::Group(group) => {
                self.selected_group = Some(group);
                self.pending_count = None;
                self.pending_g = false;
            }
            StreamRow::Stream(index) => self.select_stream(index),
        }
    }

    fn toggle_group_collapse(&mut self, group: &str) {
        if !self.collapsed_groups.remove(group) {
            self.collapsed_groups.insert(group.to_owned());
        }
        self.selected_group = Some(group.to_owned());
        self.pending_count = None;
        self.pending_g = false;
    }

    fn display_order(&self) -> Vec<usize> {
        let mut order: Vec<usize> = self
            .streams
            .iter()
            .enumerate()
            .filter(|(_, view)| !is_pinned_stream(&view.key))
            .map(|(index, _)| index)
            .collect();
        if let Some(index) = self.streams.iter().position(|view| is_assistant_stream(&view.key)) {
            order.push(index);
        }
        if let Some(index) = self.streams.iter().position(|view| is_chief_stream(&view.key)) {
            order.push(index);
        }
        order
    }

    /// Toggles Space between the chief stream and the last other ordinary stream selected before it.
    fn toggle_chief(&mut self) -> Option<Action> {
        let selected_is_chief = self.selected_key().is_some_and(|key| is_chief_stream(&key));
        if selected_is_chief {
            let previous = self.return_stream.take();
            let index = previous
                .and_then(|key| self.streams.iter().position(|view| view.key == key && !is_pinned_stream(&view.key)));
            if let Some(index) = index {
                self.select_stream(index);
            }
            return None;
        }
        match self.streams.iter().position(|view| is_chief_stream(&view.key)) {
            Some(index) => {
                if let Some(key) = self.selected_key()
                    && !is_assistant_stream(&key)
                {
                    self.return_stream = Some(key);
                }
                if self.selected != index {
                    self.select_stream(index);
                }
                None
            }
            None => {
                self.last_error = Some("no chief stream is configured".to_owned());
                None
            }
        }
    }

    /// Selects the next or previous stream needing the owner, wrapping around the board.
    fn jump_attention(&mut self, forward: bool) -> Option<Action> {
        let order = self.display_order();
        if order.is_empty() || !self.streams.iter().any(|view| self.needs_attention(view)) {
            self.notice = Some("no stream needs attention".to_owned());
            return None;
        }
        let current = order.iter().position(|index| *index == self.selected).unwrap_or(0);
        let len = order.len();
        for step in 1..=len {
            let pos = if forward {
                current.saturating_add(step) % len
            } else {
                current.saturating_add(len).saturating_sub(step % len) % len
            };
            if let Some(index) = order.get(pos).copied()
                && self.streams.get(index).is_some_and(|view| self.needs_attention(view))
            {
                if let Some(group) = self.streams.get(index).and_then(|view| view.group.clone()) {
                    self.collapsed_groups.remove(&group);
                }
                if index == self.selected && self.selected_group.is_none() {
                    self.notice = Some("this is the only stream that needs attention".to_owned());
                    return None;
                }
                self.select_stream(index);
                return None;
            }
        }
        None
    }

    /// Remembers the selected ordinary stream as Space's return target after the chief.
    fn remember_selection(&mut self) {
        if let Some(key) = self.selected_key()
            && !is_pinned_stream(&key)
        {
            self.return_stream = Some(key);
        }
    }

    fn reset_permission_scroll(&mut self) {
        self.permission_scroll = 0;
        self.permission_scroll_limit.set(0);
    }

    fn scroll_permission_text(&mut self, down: bool, step: usize) {
        let limit = self.permission_scroll_limit.get();
        self.permission_scroll = self.permission_scroll.min(limit);
        if down {
            self.permission_scroll = self.permission_scroll.saturating_add(step).min(limit);
        } else {
            self.permission_scroll = self.permission_scroll.saturating_sub(step);
        }
    }

    fn new_session_action(&mut self) -> Option<Action> {
        match self.selected_key() {
            Some(key) => {
                self.confirm_new_session = Some(key);
                None
            }
            None => {
                self.last_error = Some("no stream is selected".to_owned());
                None
            }
        }
    }

    fn yank_action(&mut self, last_assistant: bool) -> Option<Action> {
        let key = match self.selected_key() {
            Some(key) => key,
            None => {
                self.last_error = Some("no stream is selected".to_owned());
                return None;
            }
        };
        let Some(events) = self.logs.get(&key) else {
            self.last_error = Some(if last_assistant {
                format!("stream `{key}` has no agent reply to yank")
            } else {
                format!("stream `{key}` has no messages to yank")
            });
            return None;
        };
        if events.is_empty() {
            self.last_error = Some(if last_assistant {
                format!("stream `{key}` has no agent reply to yank")
            } else {
                format!("stream `{key}` has no messages to yank")
            });
            return None;
        }
        let (index, event_label, extracted) = if last_assistant {
            let Some((index, logged)) =
                events.iter().enumerate().rev().find(|(_, logged)| matches!(logged.event, AgentEvent::Message { .. }))
            else {
                self.last_error = Some(format!("stream `{key}` has no agent reply to yank"));
                return None;
            };
            match event_clipboard_text(&logged.event) {
                Some(extracted) => (index, "last agent reply".to_owned(), extracted),
                None => {
                    self.last_error = Some(format!("stream `{key}` has no agent reply text to yank"));
                    return None;
                }
            }
        } else {
            let index = match self.message_cursor {
                Some(cursor) => cursor.min(events.len().saturating_sub(1)),
                None => {
                    let index = events.len().saturating_sub(1);
                    self.message_cursor = Some(index);
                    index
                }
            };
            let Some(logged) = events.get(index) else {
                self.last_error = Some(format!("stream `{key}` has no message at the cursor"));
                return None;
            };
            match event_clipboard_text(&logged.event) {
                Some(extracted) => {
                    let label =
                        format!("{} (message {})", event_clipboard_label(&logged.event), index.saturating_add(1));
                    self.message_cursor = Some(index);
                    (index, label, extracted)
                }
                None => {
                    self.last_error =
                        Some(format!("message {} of stream `{key}` has no text to yank", index.saturating_add(1)));
                    return None;
                }
            }
        };
        let _ = index;
        let label = if extracted.truncated {
            format!("{event_label} (truncated to {CLIPBOARD_CHAR_LIMIT} characters)")
        } else {
            event_label
        };
        Some(Action::Copy { text: extracted.text, stream: key.to_string(), label })
    }

    fn abort_action(&mut self) -> Option<Action> {
        let key = match self.selected_key() {
            Some(key) => key,
            None => {
                self.last_error = Some("no stream is selected".to_owned());
                return None;
            }
        };
        let command = Json::object(vec![("command", Json::string("abort")), ("stream", Json::string(key.as_str()))]);
        Some(Action::Request { tag: RequestTag::Abort(key), command })
    }

    fn start_stream_action(&mut self) -> Option<Action> {
        let key = match self.selected_key() {
            Some(key) => key,
            None => {
                self.last_error = Some("no stream is selected".to_owned());
                return None;
            }
        };
        let command =
            Json::object(vec![("command", Json::string("start_stream")), ("stream", Json::string(key.as_str()))]);
        Some(Action::Request { tag: RequestTag::StartStream(key), command })
    }

    fn request_stop_stream(&mut self) {
        match self.selected_key() {
            Some(key) => {
                self.confirm_stop_stream = Some(key);
                self.last_error = None;
            }
            None => {
                self.last_error = Some("no stream is selected".to_owned());
            }
        }
    }

    fn stop_stream_action_for(&mut self, key: &StreamKey) -> Option<Action> {
        let command =
            Json::object(vec![("command", Json::string("stop_stream")), ("stream", Json::string(key.as_str()))]);
        Some(Action::Request { tag: RequestTag::StopStream(key.clone()), command })
    }

    fn model_list_action(&mut self) -> Option<Action> {
        let key = match self.selected_key() {
            Some(key) => key,
            None => {
                self.last_error = Some("no stream is selected".to_owned());
                return None;
            }
        };
        let command =
            Json::object(vec![("command", Json::string("list_models")), ("stream", Json::string(key.as_str()))]);
        Some(Action::Request { tag: RequestTag::ListModels(key), command })
    }

    fn answer_shortcut(&mut self, shortcut: char) -> Option<Action> {
        let open = match self.permissions.get(self.permission_cursor) {
            Some(open) => open.clone(),
            None => {
                self.last_error = Some("there is no open permission request to answer".to_owned());
                return None;
            }
        };
        let found = open.request.options.iter().position(|option| option_matches(shortcut, option));
        match found {
            Some(index) => self.propose_answer(&open, index),
            None => {
                self.last_error = Some(format!(
                    "request `{}` offers no option for `{shortcut}`; use 1..{} to pick one of: {}",
                    open.request.id,
                    open.request.options.len(),
                    open.request.options.join(", ")
                ));
                None
            }
        }
    }

    fn answer_option(&mut self, index: usize) -> Option<Action> {
        let open = self.permissions.get(self.permission_cursor)?.clone();
        self.propose_answer(&open, index)
    }

    fn propose_answer(&mut self, open: &OpenPermission, index: usize) -> Option<Action> {
        let choice = open.request.options.get(index)?.clone();
        if permission_choice_needs_confirmation(&choice) {
            self.confirm_permission_answer = Some(PendingPermissionAnswer { open: open.clone(), choice });
            return None;
        }
        self.make_answer_action(open, &choice)
    }

    fn make_answer_action(&mut self, open: &OpenPermission, choice: &str) -> Option<Action> {
        let command = Json::object(vec![
            ("command", Json::string("answer_permission")),
            ("stream", Json::string(open.stream.as_str())),
            ("request_id", Json::string(open.request.id.clone())),
            ("choice", Json::string(choice.to_owned())),
        ]);
        Some(Action::Request {
            tag: RequestTag::Answer { stream: open.stream.clone(), request_id: open.request.id.clone() },
            command,
        })
    }

    fn inbox_height(&self, height: u16, input_height: u16) -> u16 {
        let mut content = if self.permissions.len() > INBOX_MAX_CONTENT_ROWS {
            INBOX_MAX_CONTENT_ROWS
        } else {
            self.permissions.len().max(1)
        };
        if self.last_permission_answer.is_some() {
            content = content.saturating_add(1).min(INBOX_MAX_CONTENT_ROWS);
        }
        let desired = u16::try_from(content.saturating_add(2)).unwrap_or(u16::MAX);
        let cap = height.saturating_sub(1).saturating_sub(input_height).saturating_sub(5).max(3);
        desired.min(cap)
    }

    /// Draws the whole console into `frame`.
    pub fn render(&self, frame: &mut Frame) {
        self.image_hits.borrow_mut().clear();
        let area = frame.area();
        self.terminal_width.set(area.width);
        let input_height = self.input_height(area.width, area.height);
        let narrow = area.width < NARROW_TERMINAL_WIDTH;
        let single_pane = narrow || self.zoom;
        let (banner, body, inbox, input) = if single_pane {
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(1), Constraint::Min(5), Constraint::Length(input_height)])
                .split(area);
            (
                chunks.first().copied().unwrap_or(area),
                chunks.get(1).copied().unwrap_or(area),
                None,
                chunks.get(2).copied().unwrap_or(area),
            )
        } else {
            let inbox_height = self.inbox_height(area.height, input_height);
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(1),
                    Constraint::Min(5),
                    Constraint::Length(inbox_height),
                    Constraint::Length(input_height),
                ])
                .split(area);
            (
                chunks.first().copied().unwrap_or(area),
                chunks.get(1).copied().unwrap_or(area),
                chunks.get(2).copied(),
                chunks.get(3).copied().unwrap_or(area),
            )
        };
        self.render_banner(frame, banner);
        if single_pane {
            match self.focus {
                Focus::Streams => self.render_streams(frame, body),
                Focus::Log => self.render_transcript(frame, body),
                Focus::Tasks => self.render_tasks(frame, body),
                Focus::Inbox => self.render_inbox(frame, body),
            }
        } else {
            if self.tasks_visible() {
                let max_tasks_width = area.width.saturating_sub(20).max(TASKS_MIN_WIDTH);
                let tasks_width = match self.tasks_panel {
                    TasksPanel::Hidden => 0,
                    _ => self.tasks_width().clamp(TASKS_MIN_WIDTH, TASKS_MAX_WIDTH.min(max_tasks_width)),
                };
                let main = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([Constraint::Min(20), Constraint::Length(tasks_width)])
                    .split(body);
                let left = main.first().copied().unwrap_or(body);
                let right = main.get(1).copied().unwrap_or(body);
                let streams_percent = self.streams_percent();
                let columns = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([
                        Constraint::Percentage(streams_percent),
                        Constraint::Percentage(100u16.saturating_sub(streams_percent).max(1)),
                    ])
                    .split(left);
                let streams = columns.first().copied().unwrap_or(left);
                let transcript = columns.get(1).copied().unwrap_or(left);
                self.render_streams(frame, streams);
                self.render_transcript(frame, transcript);
                self.render_tasks(frame, right);
            } else {
                let streams_percent = self.streams_percent();
                let columns = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([
                        Constraint::Percentage(streams_percent),
                        Constraint::Percentage(100u16.saturating_sub(streams_percent).max(1)),
                    ])
                    .split(body);
                let left = columns.first().copied().unwrap_or(body);
                let right = columns.get(1).copied().unwrap_or(body);
                self.render_streams(frame, left);
                self.render_transcript(frame, right);
            }
            if let Some(inbox) = inbox {
                self.render_inbox(frame, inbox);
            }
        }
        self.render_input(frame, input);
        if self.mode == Mode::ModelPicker {
            self.render_picker(frame, area);
        } else if self.mode == Mode::ThinkingPicker {
            self.render_thinking_picker(frame, area);
        } else {
            if self.mode == Mode::Normal && !self.permissions.is_empty() {
                self.render_permission_popup(frame, area);
            }
            if self.confirm_permission_answer.is_some() {
                self.render_permission_confirm_popup(frame, area);
            }
            if let Some(key) = &self.confirm_stop_stream {
                self.render_stop_stream_popup(frame, area, key);
            }
            if let Some(key) = &self.confirm_new_session {
                self.render_new_session_popup(frame, area, key);
            }
            if self.supervisor_panel {
                self.render_supervisor_panel(frame, area);
            }
        }
        if self.confirm_restart_supervisor {
            self.render_restart_supervisor_popup(frame, area);
        }
        if self.confirm_stop_supervisor {
            self.render_stop_supervisor_popup(frame, area);
        }
        if self.reasoning_overlay {
            self.render_reasoning_overlay(frame, area);
        }
        if self.access_overlay {
            self.render_access_overlay(frame, area);
            if self.access_wizard.is_some() {
                self.render_access_wizard(frame, area);
            }
            if self.access_confirm.is_some() {
                self.render_access_confirm(frame, area);
            }
        }
        if self.help_overlay {
            self.render_help_overlay(frame, area);
        }
    }

    fn render_banner(&self, frame: &mut Frame, area: Rect) {
        let (text, style) = if self.supervisor_stopped {
            (
                "supervisor stopped — press p then R to start a fresh one, or q to quit".to_owned(),
                Style::default().fg(self.palette.yellow).add_modifier(Modifier::BOLD),
            )
        } else if self.reconnect {
            (
                "supervisor unavailable — reconnecting…".to_owned(),
                Style::default().fg(self.palette.red).add_modifier(Modifier::BOLD),
            )
        } else if let Some(error) = &self.last_error {
            (format!("error: {error}"), Style::default().fg(self.palette.red).add_modifier(Modifier::BOLD))
        } else if let Some(notice) = &self.notice {
            (notice.clone(), Style::default().fg(self.palette.yellow).add_modifier(Modifier::BOLD))
        } else if !self.permissions.is_empty() {
            let base = format!(
                "! {} perm · {} permission request(s) waiting — answer in the popup (a/f/d confirm, 1..9 option)",
                self.permissions.len(),
                self.permissions.len()
            );
            let full = format!("{} · {base}", self.header_summary());
            let text = if full.chars().count() <= usize::from(area.width) { full } else { base };
            let text = if text.chars().count() <= usize::from(area.width) {
                text
            } else {
                text.chars().take(usize::from(area.width)).collect()
            };
            (text, Style::default().fg(self.palette.yellow).add_modifier(Modifier::BOLD))
        } else {
            (format!("connected · {}", self.header_summary()), Style::default().fg(self.palette.green))
        };
        frame.render_widget(Paragraph::new(Line::from(text)).style(style), area);
    }

    fn stream_lines(&self, index: usize) -> Vec<Line<'static>> {
        let Some(view) = self.streams.get(index) else {
            return Vec::new();
        };
        let selected = index == self.selected && self.selected_group.is_none();
        let marker = if selected { "> " } else { "  " };
        let label = if is_chief_stream(&view.key) {
            String::new()
        } else {
            view.label.as_deref().map(|label| format!(" ({label})")).unwrap_or_default()
        };
        let activity = self.last_activity.get(&view.key).cloned().unwrap_or_default();
        let base = if selected {
            Style::default().bg(self.palette.selected_bg).add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        let status_style = self.palette.status_color(view.status);
        let mut head_spans = vec![Span::styled(marker.to_owned(), base.fg(status_style).add_modifier(Modifier::BOLD))];
        if is_chief_stream(&view.key) {
            head_spans.push(Span::styled(format!("{CHIEF_ICON} "), base.fg(status_style).add_modifier(Modifier::BOLD)));
        } else if is_assistant_stream(&view.key) {
            head_spans
                .push(Span::styled(format!("{ASSISTANT_ICON} "), base.fg(status_style).add_modifier(Modifier::BOLD)));
        }
        head_spans.extend([
            Span::styled(view.key.to_string(), base.fg(status_style).add_modifier(Modifier::BOLD)),
            Span::styled(label, base.fg(status_style)),
            Span::styled(" · ".to_owned(), base.fg(status_style)),
            Span::styled(self.status_label(view.status), base.fg(status_style).add_modifier(Modifier::BOLD)),
        ]);
        let attention = if !view.open_permissions.is_empty() {
            Some(format!("! {} perm", view.open_permissions.len()))
        } else if view.status == Status::WaitingForPermission {
            Some("! waiting".to_owned())
        } else if view.status == Status::Crashed {
            Some("! crashed".to_owned())
        } else {
            None
        };
        if let Some(badge) = attention {
            head_spans
                .push(Span::styled(format!(" · {badge}"), base.fg(self.palette.red).add_modifier(Modifier::BOLD)));
        }
        let unread = self.unread_count(&view.key);
        if unread > 0 {
            head_spans
                .push(Span::styled(format!(" · ● {unread}"), base.fg(self.palette.cyan).add_modifier(Modifier::BOLD)));
        }
        let head = Line::from(head_spans);
        if is_chief_stream(&view.key) {
            return vec![head];
        }
        let mut detail_spans = vec![Span::styled("   ".to_owned(), base.fg(status_style))];
        let mut detail_has_content = false;
        if let Some(level) = &view.thinking_level {
            detail_spans.push(Span::styled(format!("thinking {level}"), base.fg(self.palette.model)));
            detail_has_content = true;
        }
        if !activity.is_empty() {
            if detail_has_content {
                detail_spans.push(Span::styled(" · ".to_owned(), base.fg(status_style)));
            }
            detail_spans.push(Span::styled(activity, base.fg(status_style)));
            detail_has_content = true;
        }
        if view.status == Status::Working
            && let Some(line) = view.reasoning.as_deref().and_then(last_reasoning_line)
        {
            if detail_has_content {
                detail_spans.push(Span::styled(" · ".to_owned(), base.fg(status_style)));
            }
            detail_spans.push(Span::styled(
                format!("thinking: {}", truncate(line, 80)),
                base.fg(self.palette.model).add_modifier(Modifier::ITALIC),
            ));
        }
        let detail = Line::from(detail_spans);
        vec![head, detail]
    }

    fn group_header_lines(&self, group: &str) -> Vec<Line<'static>> {
        let members: Vec<&StreamView> = self
            .streams
            .iter()
            .filter(|view| !is_pinned_stream(&view.key) && view.group.as_deref() == Some(group))
            .collect();
        let selected = self.selected_group.as_deref() == Some(group);
        let base = if selected {
            Style::default().bg(self.palette.selected_bg).add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        let marker = if selected { "> " } else { "  " };
        let collapsed = self.collapsed_groups.contains(group);
        let arrow = if collapsed { "▸" } else { "▾" };
        let mut spans = vec![
            Span::styled(marker.to_owned(), base.fg(self.palette.cyan).add_modifier(Modifier::BOLD)),
            Span::styled(
                format!("{arrow} {group} ({})", members.len()),
                base.fg(self.palette.cyan).add_modifier(Modifier::BOLD),
            ),
        ];
        let permissions: usize = members.iter().map(|view| view.open_permissions.len()).sum();
        let waiting = members.iter().filter(|view| view.status == Status::WaitingForPermission).count();
        let crashed = members.iter().filter(|view| view.status == Status::Crashed).count();
        if permissions > 0 {
            spans.push(Span::styled(
                format!(" · ! {permissions} perm"),
                base.fg(self.palette.red).add_modifier(Modifier::BOLD),
            ));
        } else if waiting > 0 {
            let badge = if waiting == 1 { "! waiting".to_owned() } else { format!("! {waiting} waiting") };
            spans.push(Span::styled(format!(" · {badge}"), base.fg(self.palette.red).add_modifier(Modifier::BOLD)));
        }
        if crashed > 0 {
            let badge = if crashed == 1 { "! crashed".to_owned() } else { format!("! {crashed} crashed") };
            spans.push(Span::styled(format!(" · {badge}"), base.fg(self.palette.red).add_modifier(Modifier::BOLD)));
        }
        let unread: usize = members.iter().map(|view| self.unread_count(&view.key)).sum();
        if unread > 0 {
            spans.push(Span::styled(format!(" · ● {unread}"), base.fg(self.palette.cyan).add_modifier(Modifier::BOLD)));
        }
        vec![Line::from(spans)]
    }

    fn render_streams(&self, frame: &mut Frame, area: Rect) {
        let inner_width = usize::from(area.width.saturating_sub(2)).max(1);
        let focused = self.focus == Focus::Streams;
        let title = if self.streams.is_empty() { "Streams (none)" } else { "Streams" };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(self.palette.pane_border_style(focused))
            .title(pane_title(focused, title));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        let assistant_index = self.streams.iter().position(|view| is_assistant_stream(&view.key));
        let chief_index = self.streams.iter().position(|view| is_chief_stream(&view.key));
        let top_rows = self.top_rows();
        let has_others = !top_rows.is_empty();
        let mut bottom_lines: Vec<Line<'static>> = Vec::new();
        if has_others && (assistant_index.is_some() || chief_index.is_some()) {
            bottom_lines.push(Line::styled("─".repeat(inner_width), Style::default().fg(self.palette.muted)));
        }
        if let Some(index) = assistant_index {
            bottom_lines.extend(self.stream_lines(index));
        }
        if let Some(index) = chief_index {
            bottom_lines.extend(self.stream_lines(index));
        }
        let bottom_height = u16::try_from(bottom_lines.len()).unwrap_or(0).min(inner.height);
        let top_height = inner.height.saturating_sub(bottom_height);
        let top_area = Rect::new(inner.x, inner.y, inner.width, top_height);
        if has_others && top_height > 0 {
            let entries: Vec<(StreamRow, Vec<Line<'static>>)> = top_rows
                .iter()
                .map(|row| match row {
                    StreamRow::Group(group) => (row.clone(), self.group_header_lines(group)),
                    StreamRow::Stream(index) => (row.clone(), self.stream_lines(*index)),
                })
                .collect();
            let heights: Vec<usize> = entries.iter().map(|(_, lines)| lines.len().max(1)).collect();
            let selected_row = self.selected_row();
            let selected_position = selected_row
                .as_ref()
                .and_then(|row| top_rows.iter().position(|candidate| candidate == row))
                .unwrap_or(0);
            let available = usize::from(top_height);
            let mut first = selected_position.min(entries.len().saturating_sub(1));
            let mut used = heights.get(first).copied().unwrap_or(0);
            while first > 0 && used.saturating_add(heights[first - 1]) <= available {
                first -= 1;
                used = used.saturating_add(heights[first]);
            }
            let mut last = first.saturating_add(1).min(entries.len());
            if selected_position >= last {
                last = selected_position.saturating_add(1).min(entries.len());
            }
            while last < entries.len() && used.saturating_add(heights[last]) <= available {
                used = used.saturating_add(heights[last]);
                last += 1;
            }
            let mut visible_lines: Vec<Line<'static>> = Vec::new();
            for (_, lines) in entries.iter().skip(first).take(last.saturating_sub(first)) {
                visible_lines.extend(lines.iter().cloned());
            }
            visible_lines.truncate(available.max(1));
            frame.render_widget(Paragraph::new(Text::from(visible_lines)), top_area);
        }
        if bottom_height > 0 {
            let available = usize::from(bottom_height);
            let start = bottom_lines.len().saturating_sub(available);
            let shown: Vec<Line<'static>> = bottom_lines.into_iter().skip(start).collect();
            let bottom_area = Rect::new(inner.x, inner.y.saturating_add(top_height), inner.width, bottom_height);
            frame.render_widget(Paragraph::new(Text::from(shown)), bottom_area);
        }
    }

    fn task_line(&self, task: &Task, detailed: bool, inner_width: usize) -> Line<'static> {
        let color = self.palette.task_status_color(task.status);
        let glyph = task_status_glyph(task.status);
        let badge = Span::styled(format!("{glyph} "), Style::default().fg(color).add_modifier(Modifier::BOLD));
        if !detailed {
            let room = inner_width.saturating_sub(2);
            let id = fit_chars(&task.id, room);
            return Line::from(vec![badge, Span::styled(id, Style::default().fg(color))]);
        }
        let id_room = inner_width.saturating_sub(2);
        let id = fit_chars(&task.id, id_room);
        let used = 2usize.saturating_add(id.chars().count()).saturating_add(2);
        let title_room = inner_width.saturating_sub(used);
        let title = fit_chars(&task.title, title_room);
        Line::from(vec![
            badge,
            Span::styled(format!("{id}  "), Style::default().fg(color).add_modifier(Modifier::BOLD)),
            Span::styled(title, Style::default().fg(color)),
        ])
    }

    fn task_lines(&self, inner_width: usize, detailed: bool) -> Vec<Line<'static>> {
        let inner_width = inner_width.max(1);
        if self.tasks.is_empty() {
            return vec![Line::styled("no tasks", Style::default().fg(self.palette.dim))];
        }
        if !detailed {
            return self.tasks.iter().map(|task| self.task_line(task, false, inner_width)).collect();
        }
        let has_groups = self.tasks.iter().any(|task| task.stream.is_some());
        if !has_groups {
            return self.tasks.iter().map(|task| self.task_line(task, true, inner_width)).collect();
        }
        let mut groups: Vec<(Option<String>, Vec<&Task>)> = Vec::new();
        for task in &self.tasks {
            let group = task.stream.clone();
            if let Some((_, items)) = groups.iter_mut().find(|(existing, _)| *existing == group) {
                items.push(task);
            } else {
                groups.push((group, vec![task]));
            }
        }
        let mut lines = Vec::new();
        for (group, items) in groups {
            let name = group.unwrap_or_else(|| "—".to_owned());
            let header = format!("{} ({})", fit_chars(&name, inner_width.saturating_sub(4)), items.len());
            lines.push(Line::styled(header, Style::default().fg(self.palette.cyan).add_modifier(Modifier::BOLD)));
            for task in items {
                lines.push(self.task_line(task, true, inner_width));
            }
        }
        lines
    }

    fn render_tasks(&self, frame: &mut Frame, area: Rect) {
        let focused = self.focus == Focus::Tasks;
        let detailed = self.tasks_panel == TasksPanel::Expanded;
        let title = if detailed { format!("Tasks ({})", self.tasks.len()) } else { "Tasks".to_owned() };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(self.palette.pane_border_style(focused))
            .title(pane_title(focused, &title));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        let lines = self.task_lines(usize::from(inner.width).max(1), detailed);
        let visible = usize::from(inner.height).max(1);
        let max_scroll = lines.len().saturating_sub(visible);
        self.tasks_scroll_limit.set(max_scroll);
        let scroll = self.tasks_scroll.min(max_scroll);
        let shown: Vec<Line<'static>> = lines.into_iter().skip(scroll).take(visible).collect();
        frame.render_widget(Paragraph::new(Text::from(shown)), inner);
    }

    fn render_transcript(&self, frame: &mut Frame, area: Rect) {
        let focused = self.focus == Focus::Log;
        let Some(view) = self.streams.get(self.selected) else {
            let block = Block::default()
                .borders(Borders::ALL)
                .border_style(self.palette.pane_border_style(focused))
                .title(pane_title(focused, "Transcript"));
            let empty = Paragraph::new(Text::from(vec![Line::from("no streams")])).block(block);
            frame.render_widget(empty, area);
            return;
        };
        let inner_width = area.width.saturating_sub(2);
        let width = usize::from(inner_width).max(1);
        let lines = self.transcript_entries(&view.key, width);
        let visible = usize::from(area.height).saturating_sub(3).max(1);
        let total = lines.len();
        let max_scroll = total.saturating_sub(visible);
        let scroll = self.scroll.min(max_scroll);
        let seen = self.last_seen.get(&view.key).copied().unwrap_or(0);
        let new_below = if scroll > 0 {
            let events = self.logs.get(&view.key);
            lines
                .iter()
                .filter(|(_, _, tag)| {
                    let Some(index) = *tag else {
                        return false;
                    };
                    events.and_then(|events| events.get(index)).is_some_and(|logged| logged.seq > seen)
                })
                .count()
        } else {
            0
        };
        self.transcript_width.set(width);
        self.transcript_height.set(visible);
        self.transcript_max_scroll.set(max_scroll);
        self.transcript_total_lines.set(total);
        let end = total.saturating_sub(scroll);
        let start = end.saturating_sub(visible);
        let entries = lines.get(start..end).map(<[(Line, Option<String>, Option<usize>)]>::to_vec).unwrap_or_default();
        let log_text_lines: Vec<String> =
            if self.select_mode { lines.iter().map(|(line, _, _)| log_line_text(line)).collect() } else { Vec::new() };
        let log_cursor = if self.select_mode {
            self.log_cursor.as_ref().map(|cursor| clamp_log_cursor(cursor.clone(), &log_text_lines))
        } else {
            None
        };
        let inner_x = area.x.saturating_add(1);
        let inner_y = area.y.saturating_add(1);
        let bottom = area.y.saturating_add(area.height).saturating_sub(1);
        for (row, (_, image, _)) in entries.iter().enumerate() {
            if let (Some(path), Ok(offset)) = (image, u16::try_from(row))
                && let Some(y) = inner_y.checked_add(offset)
                && y < bottom
            {
                self.image_hits.borrow_mut().push((Rect::new(inner_x, y, inner_width, 1), path.clone()));
            }
        }
        let cursor = self.message_cursor;
        let cursor_tag = cursor.and_then(|cursor| {
            if lines.iter().any(|(_, _, tag)| *tag == Some(cursor)) {
                return Some(cursor);
            }
            let mut nearest: Option<(usize, usize)> = None;
            for (_, _, tag) in lines.iter() {
                if let Some(tag) = *tag {
                    let distance = tag.abs_diff(cursor);
                    if nearest.is_none_or(|(best, _)| distance < best) {
                        nearest = Some((distance, tag));
                    }
                }
            }
            nearest.map(|(_, tag)| tag)
        });
        let selection_style = Style::default().bg(self.palette.selected_bg).add_modifier(Modifier::BOLD);
        let cursor_style = Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD);
        let shown: Vec<Line> = entries
            .into_iter()
            .enumerate()
            .map(|(offset, (mut line, _, tag))| {
                if let Some(cursor) = &log_cursor {
                    let absolute_row = start.saturating_add(offset);
                    let selection = log_visual_range(cursor, &log_text_lines, absolute_row);
                    let cursor_col = (cursor.row == absolute_row).then_some(cursor.col);
                    return style_log_line(&line, selection, cursor_col, selection_style, cursor_style);
                }
                if cursor_tag.is_some() && tag == cursor_tag {
                    for span in &mut line.spans {
                        span.style = span.style.bg(self.palette.selected_bg).add_modifier(Modifier::BOLD);
                    }
                }
                line
            })
            .collect();
        let icon = if is_chief_stream(&view.key) {
            format!("{CHIEF_ICON} ")
        } else if is_assistant_stream(&view.key) {
            format!("{ASSISTANT_ICON} ")
        } else {
            String::new()
        };
        let search_suffix = match &self.last_search {
            Some(query) if !query.is_empty() => format!(" · /{query}"),
            _ => String::new(),
        };
        let follow_suffix = if new_below > 0 {
            format!(" · ↓ {new_below} new line{} below", if new_below == 1 { "" } else { "s" })
        } else if scroll > 0 {
            " · scrolled (G tail)".to_owned()
        } else {
            String::new()
        };
        let mode_suffix = if self.select_mode {
            if log_cursor.as_ref().is_some_and(|cursor| cursor.visual.is_some()) { " · VISUAL" } else { " · CURSOR" }
        } else {
            ""
        };
        let title = match &view.label {
            Some(label) if !is_chief_stream(&view.key) => {
                format!("{icon}Stream `{}` ({label}) — transcript{mode_suffix}{search_suffix}{follow_suffix}", view.key)
            }
            _ => format!("{icon}Stream `{}` — transcript{mode_suffix}{search_suffix}{follow_suffix}", view.key),
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(self.palette.pane_border_style(focused))
            .title(pane_title(focused, &title));
        let paragraph = Paragraph::new(Text::from(shown)).block(block);
        frame.render_widget(paragraph, area);
    }

    fn render_inbox(&self, frame: &mut Frame, area: Rect) {
        let inner_rows = usize::from(area.height.saturating_sub(2)).clamp(1, INBOX_MAX_CONTENT_ROWS);
        let answer_line = self.last_permission_answer.as_ref().map(|answer| {
            ListItem::new(Line::styled(
                format!(
                    "  last answered: {} {} — {} (by {})",
                    answer.stream, answer.request_id, answer.choice, answer.actor
                ),
                Style::default().fg(self.palette.dim),
            ))
        });
        let items: Vec<ListItem> = if self.permissions.is_empty() {
            let mut items =
                vec![ListItem::new(Line::styled("no open permission requests", Style::default().fg(self.palette.dim)))];
            if let Some(line) = answer_line {
                items.push(line);
            }
            items
        } else {
            let visible =
                if self.permissions.len() > inner_rows { inner_rows.saturating_sub(1) } else { self.permissions.len() };
            let mut items: Vec<ListItem> = self
                .permissions
                .iter()
                .take(visible)
                .enumerate()
                .map(|(index, open)| {
                    let selected = index == self.permission_cursor;
                    let marker = if selected { "> " } else { "  " };
                    let base = if selected && self.focus == Focus::Inbox {
                        Style::default().bg(self.palette.selected_bg).fg(self.palette.text).add_modifier(Modifier::BOLD)
                    } else if selected {
                        Style::default().add_modifier(Modifier::BOLD)
                    } else {
                        Style::default()
                    };
                    let line = Line::from(vec![
                        Span::styled(marker.to_owned(), base.fg(self.palette.red)),
                        Span::styled(
                            open.stream.to_string(),
                            base.fg(self.palette.yellow).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(" ".to_owned(), base),
                        Span::styled(open.request.id.clone(), base.fg(self.palette.cyan)),
                        Span::styled(format!(": {}", open.request.title), base),
                        Span::styled(format!(" [{}]", open.request.options.join(", ")), base.fg(self.palette.dim)),
                    ]);
                    ListItem::new(line)
                })
                .collect();
            let hidden = self.permissions.len().saturating_sub(visible);
            if hidden > 0 {
                items.push(ListItem::new(Line::styled(
                    format!("  +{hidden} more"),
                    Style::default().fg(self.palette.dim),
                )));
            }
            if let Some(line) = answer_line {
                items.push(line);
            }
            items
        };
        let focused = self.focus == Focus::Inbox;
        let title = format!("Permissions ({})", self.permissions.len());
        let border_style = if focused {
            self.palette.pane_border_style(true)
        } else if !self.permissions.is_empty() {
            Style::default().fg(self.palette.red)
        } else {
            self.palette.pane_border_style(false)
        };
        let block =
            Block::default().borders(Borders::ALL).border_style(border_style).title(pane_title(focused, &title));
        let list = List::new(items).block(block);
        frame.render_widget(list, area);
    }

    fn render_input(&self, frame: &mut Frame, area: Rect) {
        let lines = match self.mode {
            Mode::Input => {
                let wrap_width = usize::from(area.width.saturating_sub(2)).max(1);
                let (rows, cursor_row) = wrapped_input_display(&self.input.text(), self.input.cursor, wrap_width);
                let menu_matches = self.visible_slash_matches();
                let menu_rows =
                    menu_matches.len().min(SLASH_MENU_MAX_ROWS).min(usize::from(area.height).saturating_sub(3));
                let visible = usize::from(area.height).saturating_sub(2).saturating_sub(menu_rows).max(1);
                let visible = visible.min(rows.len()).max(1);
                let start =
                    if cursor_row >= visible { cursor_row.saturating_add(1).saturating_sub(visible) } else { 0 };
                let start = start.min(rows.len().saturating_sub(visible));
                let target = self.input_target_label();
                let mut lines = Vec::with_capacity(visible.saturating_add(menu_rows).saturating_add(2));
                lines.push(Line::styled(
                    format!("to {target}"),
                    Style::default().fg(self.palette.cyan).add_modifier(Modifier::BOLD),
                ));
                for (offset, row) in rows.iter().skip(start).take(visible).enumerate() {
                    let index = start.saturating_add(offset);
                    let prefix = if index == 0 { "> " } else { "  " };
                    lines.push(Line::from(vec![
                        Span::styled(
                            prefix.to_owned(),
                            Style::default().fg(self.palette.yellow).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(row.clone(), Style::default().fg(self.palette.text)),
                    ]));
                }
                if menu_rows > 0 {
                    let total = menu_matches.len();
                    let menu_cursor = self.autocomplete_cursor.min(total.saturating_sub(1));
                    let (menu_start, menu_end) = picker_window(menu_cursor, total, menu_rows);
                    for (index, command) in
                        menu_matches.iter().enumerate().skip(menu_start).take(menu_end.saturating_sub(menu_start))
                    {
                        let selected = index == menu_cursor;
                        let marker = if selected { "> " } else { "  " };
                        let args = if command.args.is_empty() { String::new() } else { format!(" {}", command.args) };
                        let text = format!("{marker}/{}{}  {}", command.name, args, command.description);
                        let style = if selected {
                            Style::default()
                                .bg(self.palette.selected_bg)
                                .fg(self.palette.text)
                                .add_modifier(Modifier::BOLD)
                        } else {
                            Style::default().fg(self.palette.cyan)
                        };
                        lines.push(Line::styled(text, style));
                    }
                }
                let bash_mode = self.input.text().trim_start().starts_with('!');
                let busy = self
                    .streams
                    .get(self.selected)
                    .is_some_and(|view| matches!(view.status, Status::Working | Status::WaitingForPermission));
                let segments: Vec<&str> = if menu_rows > 0 {
                    vec!["Tab complete", "Enter run", "↑/↓ choose", "Esc close"]
                } else if bash_mode {
                    vec![
                        "terminal command",
                        "Enter runs it in the stream workdir",
                        "output stays local, never sent to the agent",
                        "Esc leaves draft",
                    ]
                } else if busy {
                    vec![
                        "stream busy",
                        "Enter queues prompt",
                        "Shift+Enter/Ctrl+J newline",
                        "↑/↓ history",
                        "Ctrl+S steers now",
                        "Esc leaves draft",
                    ]
                } else {
                    vec!["Enter send", "Shift+Enter/Ctrl+J newline", "↑/↓ history", "Ctrl+S steer", "Esc leaves draft"]
                };
                let hint = fit_hints(&segments, usize::from(area.width));
                let hint_style = if bash_mode || menu_rows > 0 {
                    Style::default().fg(self.palette.cyan).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(self.palette.muted)
                };
                lines.push(Line::styled(hint, hint_style));
                lines
            }
            Mode::Search => {
                vec![
                    Line::from(vec![
                        Span::styled(
                            "/".to_owned(),
                            Style::default().fg(self.palette.cyan).add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(self.search_query.clone(), Style::default().fg(self.palette.text)),
                        Span::styled("_".to_owned(), Style::default().fg(self.palette.text)),
                    ]),
                    Line::styled(
                        fit_hints(
                            &["Enter search transcript", "Backspace edit", "Ctrl+U clear", "Esc cancel"],
                            usize::from(area.width),
                        ),
                        Style::default().fg(self.palette.cyan),
                    ),
                    Line::styled("", Style::default()),
                ]
            }
            Mode::ModelPicker => {
                vec![
                    Line::styled(
                        fit_hints(
                            &[
                                "model picker: type to search",
                                "↑/↓ choose",
                                "PgUp/PgDn scroll",
                                "Backspace edit",
                                "Enter switch",
                                "Esc cancel",
                            ],
                            usize::from(area.width),
                        ),
                        Style::default().fg(self.palette.cyan),
                    ),
                    Line::styled("", Style::default()),
                ]
            }
            Mode::ThinkingPicker => {
                vec![
                    Line::styled(
                        fit_hints(
                            &[
                                "thinking level picker: type to search",
                                "↑/↓ choose",
                                "PgUp/PgDn scroll",
                                "Backspace edit",
                                "Enter set",
                                "Esc cancel",
                            ],
                            usize::from(area.width),
                        ),
                        Style::default().fg(self.palette.cyan),
                    ),
                    Line::styled("", Style::default()),
                ]
            }
            Mode::Normal => {
                let segments: Vec<&str> = if self.select_mode {
                    let visual = self.log_cursor.as_ref().is_some_and(|cursor| cursor.visual.is_some());
                    if visual {
                        vec![
                            "VISUAL: hjkl/w/b extend",
                            "V line",
                            "o swap ends",
                            "y copy selection",
                            "Esc cancel visual",
                            "s leave mode",
                        ]
                    } else {
                        vec![
                            "SELECT MODE: hjkl/w/b/gg/G move cursor",
                            "v select text",
                            "V lines",
                            "y copy line",
                            "Esc/s exit",
                        ]
                    }
                } else {
                    match self.focus {
                        Focus::Streams => vec![
                            "Tab/h/l focus",
                            "j/k select",
                            "? help",
                            "Enter/i prompt",
                            "Space chief",
                            "[ ] attention",
                            "m models",
                            "t thinking",
                            "n new",
                            "w/z wake/sleep",
                            "x abort",
                            "s select",
                            "o zoom",
                            "Shift +/- resize",
                            "p supervisor",
                            "T tasks",
                            "q quit",
                        ],
                        Focus::Log => vec![
                            "Tab/h/l focus",
                            "j/k scroll",
                            "? help",
                            "gg/G top/tail",
                            "Enter collapse/expand",
                            "J/K message",
                            "y/Y copy",
                            "s cursor/select",
                            "/ search",
                            "Ctrl+N/P next/prev",
                            "o zoom",
                            "p supervisor",
                            "q quit",
                        ],
                        Focus::Inbox => vec![
                            "Tab/h/l focus",
                            "j/k select request",
                            "? help",
                            "PgUp/PgDn scroll",
                            "a allow once",
                            "f session",
                            "d deny",
                            "1..9 option",
                            "p supervisor",
                            "q quit",
                        ],
                        Focus::Tasks => vec![
                            "Tab/h/l focus",
                            "j/k scroll tasks",
                            "PgUp/PgDn page",
                            "gg/G top/bottom",
                            "T narrow/expanded/hidden",
                            "? help",
                            "q quit",
                        ],
                    }
                };
                let hint = fit_hints(&segments, usize::from(area.width));
                let info = match self.streams.get(self.selected) {
                    Some(view) => {
                        let color = self.palette.status_color(view.status);
                        let label = if is_chief_stream(&view.key) {
                            String::new()
                        } else {
                            view.label.as_deref().map(|label| format!(" ({label})")).unwrap_or_default()
                        };
                        let mut spans = vec![
                            Span::styled("stream ", Style::default().fg(self.palette.muted)),
                            Span::styled(view.key.to_string(), Style::default().fg(color).add_modifier(Modifier::BOLD)),
                            Span::styled(label, Style::default().fg(self.palette.dim)),
                            Span::styled(" · ".to_owned(), Style::default().fg(self.palette.muted)),
                            Span::styled(
                                self.status_label(view.status),
                                Style::default().fg(color).add_modifier(Modifier::BOLD),
                            ),
                            Span::styled(" · ".to_owned(), Style::default().fg(self.palette.muted)),
                            Span::styled("model ", Style::default().fg(self.palette.muted)),
                            Span::styled(
                                format_model(&view.model),
                                Style::default().fg(self.palette.model).add_modifier(Modifier::BOLD),
                            ),
                        ];
                        if let Some(level) = &view.thinking_level {
                            spans.push(Span::styled(" · ".to_owned(), Style::default().fg(self.palette.muted)));
                            spans.push(Span::styled(
                                format!("thinking {level}"),
                                Style::default().fg(self.palette.model).add_modifier(Modifier::BOLD),
                            ));
                        }
                        spans.push(Span::styled(" · ".to_owned(), Style::default().fg(self.palette.muted)));
                        spans.push(Span::styled(
                            view.workdir.display().to_string(),
                            Style::default().fg(self.palette.dim),
                        ));
                        spans
                    }
                    None => vec![Span::styled("no stream selected", Style::default().fg(self.palette.muted))],
                };
                let metrics = match self.streams.get(self.selected) {
                    Some(view) => {
                        let mut text = format_usage_summary(&view.usage);
                        if let Some(resources) = view.resources {
                            text.push_str(" · ");
                            text.push_str(&format_resource_usage(&resources));
                        }
                        text
                    }
                    None => String::new(),
                };
                vec![
                    Line::styled(hint, Style::default().fg(self.palette.muted)),
                    Line::from(info),
                    Line::styled(metrics, Style::default().fg(self.palette.model)),
                ]
            }
        };
        frame.render_widget(Paragraph::new(Text::from(lines)), area);
    }

    fn render_permission_popup(&self, frame: &mut Frame, area: Rect) {
        let Some(open) = self.permissions.get(self.permission_cursor).or_else(|| self.permissions.first()) else {
            return;
        };
        let width = area.width.saturating_sub(6).clamp(40, 110).min(area.width);
        let inner_width = usize::from(width.saturating_sub(2)).max(1);
        let text_style = Style::default().fg(self.palette.text);
        let label_style = Style::default().fg(self.palette.dim);
        let mut text_raw = vec![
            Line::styled("Question", label_style),
            Line::styled(open.request.title.clone(), text_style.add_modifier(Modifier::BOLD)),
        ];
        if !open.request.detail.trim().is_empty() {
            text_raw.push(Line::styled("Detail", label_style));
            for part in open.request.detail.lines() {
                text_raw.push(Line::styled(format!("  {part}"), text_style));
            }
        }
        let text_lines: Vec<Line<'static>> =
            text_raw.iter().flat_map(|line| wrap_styled_line(line, inner_width)).collect();

        let mut options_raw = vec![
            Line::styled(
                "Options (press the number, or a/f/d):",
                Style::default().fg(self.palette.cyan).add_modifier(Modifier::BOLD),
            ),
            Line::raw(""),
        ];
        for (index, option) in open.request.options.iter().enumerate() {
            options_raw.push(Line::from(vec![
                Span::styled(
                    format!("  [{}] ", index.saturating_add(1)),
                    Style::default().fg(self.palette.yellow).add_modifier(Modifier::BOLD),
                ),
                Span::styled(option.clone(), text_style),
            ]));
        }
        options_raw.push(Line::raw(""));
        options_raw.push(Line::styled(
            format!(
                "Press 1..{} to answer · a allow once · f session · d deny (confirm) · PgUp/PgDn scroll text",
                open.request.options.len()
            ),
            label_style,
        ));
        let option_lines: Vec<Line<'static>> =
            options_raw.iter().flat_map(|line| wrap_styled_line(line, inner_width)).collect();

        let desired_height = text_lines.len().saturating_add(option_lines.len()).saturating_add(2);
        let max_height = area.height.saturating_sub(2).max(6).min(area.height);
        let height = u16::try_from(desired_height).unwrap_or(u16::MAX).min(max_height);
        let x = area.x.saturating_add(area.width.saturating_sub(width) / 2);
        let y = area.y.saturating_add(area.height.saturating_sub(height) / 2);
        let popup = Rect::new(x, y, width, height);
        frame.render_widget(Clear, popup);
        let title = format!(" Permission Required — stream `{}` · request {} ", open.stream, open.request.id);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(self.palette.red).add_modifier(Modifier::BOLD))
            .title(Line::styled(title, Style::default().fg(self.palette.yellow).add_modifier(Modifier::BOLD)));
        let inner = block.inner(popup);
        frame.render_widget(block, popup);

        let options_cap = if inner.height > 1 { inner.height.saturating_sub(1) } else { inner.height };
        let options_h = u16::try_from(option_lines.len()).unwrap_or(u16::MAX).min(options_cap);
        let text_height = inner.height.saturating_sub(options_h);
        let text_area = Rect::new(inner.x, inner.y, inner.width, text_height);
        let options_area = Rect::new(inner.x, inner.y.saturating_add(text_height), inner.width, options_h);

        let max_scroll = text_lines.len().saturating_sub(usize::from(text_height));
        self.permission_scroll_limit.set(max_scroll);
        let scroll = self.permission_scroll.min(max_scroll);
        let visible_text: Vec<Line> = text_lines.into_iter().skip(scroll).take(usize::from(text_height)).collect();
        frame.render_widget(Paragraph::new(Text::from(visible_text)), text_area);
        let visible_options: Vec<Line> = option_lines.into_iter().take(usize::from(options_h)).collect();
        frame.render_widget(Paragraph::new(Text::from(visible_options)), options_area);
    }

    fn render_reasoning_overlay(&self, frame: &mut Frame, area: Rect) {
        frame.render_widget(Clear, area);
        let selected = self.streams.get(self.selected);
        let key = selected.map(|view| view.key.to_string()).unwrap_or_else(|| "none".to_owned());
        let state = match selected {
            Some(view) if view.reasoning.is_some() => {
                if view.reasoning_finished {
                    "finished"
                } else if view.status == Status::Working {
                    "live"
                } else {
                    "last turn"
                }
            }
            _ => "none",
        };
        let title = format!(" Live reasoning — stream `{key}` · {state} · j/k/PgUp/PgDn scroll · Esc/v closes ");
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(self.palette.model).add_modifier(Modifier::BOLD))
            .title(Line::styled(title, Style::default().fg(self.palette.model).add_modifier(Modifier::BOLD)));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        let width = usize::from(inner.width).max(1);
        let mut raw: Vec<Line<'static>> = Vec::new();
        match selected.and_then(|view| view.reasoning.as_deref()) {
            Some(text) if !text.trim().is_empty() => {
                for part in text.lines() {
                    let line = Line::styled(part.to_owned(), Style::default().fg(self.palette.text));
                    raw.extend(wrap_styled_line(&line, width));
                }
            }
            _ => {
                raw.push(Line::styled(
                    format!("no model reasoning captured for stream `{key}` yet"),
                    Style::default().fg(self.palette.dim),
                ));
                raw.push(Line::styled(
                    "Reasoning appears here while a working stream thinks; a is allow once etc. stay in Permissions.",
                    Style::default().fg(self.palette.muted),
                ));
            }
        }
        let visible = usize::from(inner.height).max(1);
        let max_scroll = raw.len().saturating_sub(visible);
        self.reasoning_scroll_limit.set(max_scroll);
        let scroll = self.reasoning_scroll.min(max_scroll);
        let shown: Vec<Line<'static>> = raw.into_iter().skip(scroll).take(visible).collect();
        frame.render_widget(Paragraph::new(Text::from(shown)), inner);
    }

    fn access_lines(&self, width: usize) -> Vec<Line<'static>> {
        let label = Style::default().fg(self.palette.dim);
        let heading = Style::default().fg(self.palette.cyan).add_modifier(Modifier::BOLD);
        let text = Style::default().fg(self.palette.text);
        let mut raw: Vec<Line<'static>> = Vec::new();
        let Some(access) = &self.access else {
            raw.push(Line::styled(
                "no chief access summary loaded yet — run /access to query the supervisor",
                Style::default().fg(self.palette.dim),
            ));
            if let Some(error) = self.access_error.as_ref().or(self.last_error.as_ref()) {
                raw.push(Line::styled(format!("error: {error}"), Style::default().fg(self.palette.red)));
            }
            if self.access_dirty {
                raw.push(Line::styled(
                    "dirty: changes pending or unsaved",
                    Style::default().fg(self.palette.yellow).add_modifier(Modifier::BOLD),
                ));
            }
            return raw.iter().flat_map(|line| wrap_styled_line(line, width)).collect();
        };
        let (mode_line, consequence) = match access.policy.as_str() {
            "auto" => (
                "auto",
                "the chief may answer permission requests itself following its guidance rules and generic safety rules",
            ),
            _ => ("ask", "the chief may not answer permission requests itself; it notifies the owner instead"),
        };
        raw.push(Line::from(vec![
            Span::styled("Policy: ", label),
            Span::styled(mode_line.to_owned(), Style::default().fg(self.palette.yellow).add_modifier(Modifier::BOLD)),
            Span::styled(format!(" — {consequence}"), text),
        ]));
        raw.push(Line::from(vec![
            Span::styled("Chief stream: ", label),
            Span::styled(
                access.chief.clone().unwrap_or_else(|| "(none configured)".to_owned()),
                Style::default().fg(self.palette.green),
            ),
        ]));
        raw.push(Line::from(vec![
            Span::styled("Config file: ", label),
            Span::styled(
                access.config_path.clone().unwrap_or_else(|| "(no config file configured)".to_owned()),
                Style::default().fg(self.palette.model),
            ),
        ]));
        if self.access_dirty {
            raw.push(Line::styled(
                "dirty: changes pending or unsaved — Esc in a wizard or confirmation cancels the edit",
                Style::default().fg(self.palette.yellow).add_modifier(Modifier::BOLD),
            ));
        }
        if let Some(error) = &self.access_error {
            raw.push(Line::styled(
                format!("error: {error}"),
                Style::default().fg(self.palette.red).add_modifier(Modifier::BOLD),
            ));
        }
        raw.push(Line::raw(""));
        if access.rules.is_empty() {
            raw.push(Line::styled("Guidance rules (chief.permission_rules): none", label));
        } else {
            raw.push(Line::styled("Guidance rules (chief.permission_rules)", heading));
            for rule in &access.rules {
                raw.push(Line::styled(format!("  - {rule}"), text));
            }
        }
        raw.push(Line::raw(""));
        raw.push(Line::styled("Effective permission rules", heading));
        for (kind, title) in [("path", "Paths"), ("command", "Commands")] {
            raw.push(Line::styled(
                format!("{title}:"),
                Style::default().fg(self.palette.cyan).add_modifier(Modifier::BOLD),
            ));
            let mut any = false;
            for action in ["allow", "deny"] {
                let rules: Vec<_> =
                    access.effective.iter().filter(|rule| rule.kind == kind && rule.action == action).collect();
                if rules.is_empty() {
                    continue;
                }
                any = true;
                let action_style = if action == "allow" {
                    Style::default().fg(self.palette.green).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(self.palette.red).add_modifier(Modifier::BOLD)
                };
                raw.push(Line::styled(format!("  {action}:"), action_style));
                for rule in rules {
                    let source_style = if rule.source == "orch.json" {
                        Style::default().fg(self.palette.yellow).add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(self.palette.dim)
                    };
                    let pattern_style = if action == "allow" && !rule.shadowed {
                        Style::default().fg(self.palette.text)
                    } else if rule.shadowed {
                        Style::default().fg(self.palette.muted).add_modifier(Modifier::CROSSED_OUT)
                    } else {
                        Style::default().fg(self.palette.text)
                    };
                    let mut spans = vec![
                        Span::styled(format!("    [{}] ", rule.source), source_style),
                        Span::styled(rule.pattern.clone(), pattern_style),
                    ];
                    if rule.shadowed {
                        spans.push(Span::styled(
                            "  (shadowed by deny)".to_owned(),
                            Style::default().fg(self.palette.red).add_modifier(Modifier::BOLD),
                        ));
                    }
                    raw.push(Line::from(spans));
                }
            }
            if !any {
                raw.push(Line::styled("  (no rules)", label));
            }
        }
        raw.push(Line::raw(""));
        raw.push(Line::styled(
            "Overrides from orch.json and built-in backend defaults are merged; deny wins on the same pattern.",
            Style::default().fg(self.palette.muted),
        ));
        raw.iter().flat_map(|line| wrap_styled_line(line, width)).collect()
    }

    fn render_access_overlay(&self, frame: &mut Frame, area: Rect) {
        frame.render_widget(Clear, area);
        let policy = self.access.as_ref().map(|access| access.policy.as_str()).unwrap_or("?");
        let title = format!(
            " Chief access — policy {policy} · p policy · a add · x remove · r reset · j/k scroll · Esc/q closes "
        );
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(self.palette.cyan).add_modifier(Modifier::BOLD))
            .title(Line::styled(title, Style::default().fg(self.palette.yellow).add_modifier(Modifier::BOLD)));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        let lines = self.access_lines(usize::from(inner.width).max(1));
        let visible = usize::from(inner.height).max(1);
        let max_scroll = lines.len().saturating_sub(visible);
        self.access_scroll_limit.set(max_scroll);
        let scroll = self.access_scroll.min(max_scroll);
        let shown: Vec<Line<'static>> = lines.into_iter().skip(scroll).take(visible).collect();
        frame.render_widget(Paragraph::new(Text::from(shown)), inner);
    }

    fn render_access_confirm(&self, frame: &mut Frame, area: Rect) {
        let Some(confirm) = &self.access_confirm else {
            return;
        };
        let width = area.width.saturating_sub(4).clamp(1, 80);
        let height = area.height.saturating_sub(2).clamp(1, 10);
        let popup = Rect {
            x: area.x.saturating_add(area.width.saturating_sub(width) / 2),
            y: area.y.saturating_add(area.height.saturating_sub(height) / 2),
            width,
            height,
        };
        let (title, lines) = match confirm {
            AccessConfirm::Policy(policy) => {
                let consequence = if policy == "auto" {
                    "the chief may answer permission requests itself following its guidance rules"
                } else {
                    "the chief may not answer permission requests itself; it notifies the owner instead"
                };
                (
                    " Confirm chief permission policy ",
                    vec![
                        Line::styled(
                            format!("Change chief.permission_policy to `{policy}`?"),
                            Style::default().fg(self.palette.yellow).add_modifier(Modifier::BOLD),
                        ),
                        Line::raw(""),
                        Line::styled(format!("Consequence: {consequence}."), Style::default().fg(self.palette.text)),
                        Line::styled(
                            "The change is written to orch.json, reloaded live and journaled under person.",
                            Style::default().fg(self.palette.dim),
                        ),
                        Line::raw(""),
                        Line::styled(
                            "Press y or Enter to confirm · Esc cancels",
                            Style::default().fg(self.palette.cyan),
                        ),
                    ],
                )
            }
            AccessConfirm::ResetOverrides => (
                " Reset chief permission overrides ",
                vec![
                    Line::styled(
                        "Reset all chief.permission allow/deny path and command overrides?",
                        Style::default().fg(self.palette.yellow).add_modifier(Modifier::BOLD),
                    ),
                    Line::raw(""),
                    Line::styled(
                        "Only orch.json overrides are removed; backend built-in defaults stay in effect.",
                        Style::default().fg(self.palette.text),
                    ),
                    Line::styled(
                        "The change is written to orch.json, reloaded live and journaled under person.",
                        Style::default().fg(self.palette.dim),
                    ),
                    Line::raw(""),
                    Line::styled("Press y or Enter to confirm · Esc cancels", Style::default().fg(self.palette.cyan)),
                ],
            ),
        };
        frame.render_widget(Clear, popup);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(self.palette.red).add_modifier(Modifier::BOLD))
            .title(Line::styled(title, Style::default().fg(self.palette.yellow).add_modifier(Modifier::BOLD)));
        frame.render_widget(Paragraph::new(Text::from(lines)).block(block), popup);
    }

    fn render_access_wizard(&self, frame: &mut Frame, area: Rect) {
        let Some(wizard) = &self.access_wizard else {
            return;
        };
        let width = area.width.saturating_sub(4).clamp(1, 84);
        let height = area.height.saturating_sub(2).clamp(1, 18);
        let popup = Rect {
            x: area.x.saturating_add(area.width.saturating_sub(width) / 2),
            y: area.y.saturating_add(area.height.saturating_sub(height) / 2),
            width,
            height,
        };
        let mode = match wizard.mode {
            AccessWizardMode::Add => "Add",
            AccessWizardMode::Remove => "Remove",
        };
        let step_number = match wizard.step {
            AccessWizardStep::Kind => 1,
            AccessWizardStep::Action => 2,
            AccessWizardStep::Pattern => 3,
        };
        let mut lines = vec![
            Line::styled(
                format!("{mode} chief override rule — step {step_number}/3"),
                Style::default().fg(self.palette.yellow).add_modifier(Modifier::BOLD),
            ),
            Line::raw(""),
        ];
        match wizard.step {
            AccessWizardStep::Kind => {
                lines.push(Line::styled("Choose the rule type:", Style::default().fg(self.palette.text)));
                lines.push(Line::styled(
                    "  [p] path     — filesystem glob, e.g. **/.ssh/**, /var/tmp/*",
                    Style::default().fg(self.palette.cyan),
                ));
                lines.push(Line::styled(
                    "  [c] command  — shell command glob, e.g. cargo *, sudo *, git push --force*",
                    Style::default().fg(self.palette.cyan),
                ));
            }
            AccessWizardStep::Action => {
                lines.push(Line::styled(
                    format!("Type: {}", wizard.kind.as_deref().unwrap_or("?")),
                    Style::default().fg(self.palette.dim),
                ));
                lines.push(Line::styled("Choose allow or deny:", Style::default().fg(self.palette.text)));
                lines.push(Line::styled(
                    "  [a] allow  — permit matching targets",
                    Style::default().fg(self.palette.green),
                ));
                lines.push(Line::styled(
                    "  [d] deny   — forbid matching targets; deny wins on the same pattern",
                    Style::default().fg(self.palette.red),
                ));
            }
            AccessWizardStep::Pattern => {
                let kind = wizard.kind.as_deref().unwrap_or("?");
                let action = wizard.action.as_deref().unwrap_or("?");
                lines.push(Line::styled(
                    format!("Type: {kind} · Action: {action}"),
                    Style::default().fg(self.palette.dim),
                ));
                match wizard.mode {
                    AccessWizardMode::Add => {
                        lines.push(Line::styled(
                            format!("Pattern: {}_", wizard.pattern.text()),
                            Style::default().fg(self.palette.text).add_modifier(Modifier::BOLD),
                        ));
                        let syntax = if kind == "path" {
                            "syntax hint: path glob with * and **, e.g. **/secrets/**, /var/tmp/*, ~/.config/**"
                        } else {
                            "syntax hint: command glob with * wildcards, e.g. cargo *, npm test, git push --force*"
                        };
                        lines.push(Line::styled(syntax, Style::default().fg(self.palette.cyan)));
                        if !wizard.pattern.is_empty() {
                            lines.push(Line::styled(
                                format!("dirty: add {action} {kind} rule `{}`", wizard.pattern.text().trim()),
                                Style::default().fg(self.palette.yellow),
                            ));
                        }
                        lines.push(Line::styled(
                            "Type the pattern · Backspace edit · Ctrl+U clear · Enter save · Esc cancel",
                            Style::default().fg(self.palette.dim),
                        ));
                    }
                    AccessWizardMode::Remove => {
                        let kind = wizard.kind.clone().unwrap_or_default();
                        let action = wizard.action.clone().unwrap_or_default();
                        let patterns = self.override_patterns(&kind, &action);
                        if patterns.is_empty() {
                            lines.push(Line::styled(
                                format!("no {action} {kind} override rules to remove"),
                                Style::default().fg(self.palette.dim),
                            ));
                        } else {
                            let filter = wizard.pattern.text().to_lowercase();
                            let filtered: Vec<(usize, &String)> = patterns
                                .iter()
                                .enumerate()
                                .filter(|(_, pattern)| filter.is_empty() || pattern.to_lowercase().contains(&filter))
                                .collect();
                            let cursor = wizard.remove_cursor.min(filtered.len().saturating_sub(1));
                            for (row, (_, pattern)) in filtered.iter().enumerate() {
                                let marker = if row == cursor { "> " } else { "  " };
                                let style = if row == cursor {
                                    Style::default()
                                        .bg(self.palette.selected_bg)
                                        .fg(self.palette.text)
                                        .add_modifier(Modifier::BOLD)
                                } else {
                                    Style::default().fg(self.palette.text)
                                };
                                lines.push(Line::styled(format!("{marker}{pattern}"), style));
                            }
                            lines.push(Line::styled(
                                "Type to filter · j/k or Up/Down select · Enter remove · Esc cancel",
                                Style::default().fg(self.palette.dim),
                            ));
                        }
                    }
                }
            }
        }
        if wizard.pending {
            lines.push(Line::raw(""));
            lines.push(Line::styled("saving to orch.json and reloading…", Style::default().fg(self.palette.dim)));
        }
        if let Some(error) = &self.access_error {
            lines.push(Line::raw(""));
            lines.push(Line::styled(
                format!("error: {error}"),
                Style::default().fg(self.palette.red).add_modifier(Modifier::BOLD),
            ));
        }
        let inner_width = usize::from(popup.width.saturating_sub(2)).max(1);
        let wrapped: Vec<Line<'static>> = lines.iter().flat_map(|line| wrap_styled_line(line, inner_width)).collect();
        frame.render_widget(Clear, popup);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(self.palette.focus_border).add_modifier(Modifier::BOLD))
            .title(Line::styled(
                format!(" {mode} chief override rule "),
                Style::default().fg(self.palette.yellow).add_modifier(Modifier::BOLD),
            ));
        frame.render_widget(Paragraph::new(Text::from(wrapped)).block(block), popup);
    }

    fn help_lines(&self) -> Vec<Line<'static>> {
        let heading = |text: &str| {
            Line::styled(text.to_owned(), Style::default().fg(self.palette.cyan).add_modifier(Modifier::BOLD))
        };
        let entry = |keys: &str, description: &str| {
            Line::from(vec![
                Span::styled(
                    format!("  {keys:<28}"),
                    Style::default().fg(self.palette.yellow).add_modifier(Modifier::BOLD),
                ),
                Span::styled(description.to_owned(), Style::default().fg(self.palette.text)),
            ])
        };
        vec![
            heading("Global and panes"),
            entry("Tab / h / l", "cycle focus: streams / transcript / tasks (when shown) / permissions"),
            entry("o / Shift + / -", "toggle zoom; resize the focused streams or tasks pane"),
            entry("? ", "open this help overlay (Esc, ? or q closes)"),
            entry("r / p", "refresh the board / open the Supervisor panel"),
            entry("q", "quit the console (Ctrl+C in normal mode too)"),
            Line::raw(""),
            heading("Streams pane"),
            entry("j / k, gg / G, count", "select stream rows and group headers; Space toggles chief"),
            entry("Enter (group header)", "collapse or expand a named group's member streams"),
            entry("/group [name], /tasks [mode]", "assign/clear stream group; cycle or set task sidebar"),
            entry("[ / ]", "jump to the previous / next stream needing attention"),
            entry("i / Enter", "open the prompt input for the selected stream"),
            entry("m / t", "model picker / thinking-level picker"),
            entry("v", "open the scrollable live reasoning overlay for the selected stream"),
            entry("n / x", "new session (confirm) / abort the running turn"),
            entry("w / z", "wake (start) / sleep (stop) a stream process (z confirms)"),
            entry("s", "enter/leave modal log cursor mode (mouse released for drag-copy)"),
            Line::raw(""),
            heading("Transcript pane"),
            entry("j / k, Ctrl+U / D, PgUp / PgDn", "scroll; gg / G jump to the top / tail"),
            entry("J / K", "move the highlighted message cursor"),
            entry("Enter", "expand or collapse the long block at the cursor"),
            entry("y / Y", "yank message/reply; in log cursor mode y copies selection/line"),
            entry("s / v / V / Esc (cursor)", "hjkl/w/b/e/0/^/$/gg/G, v/V select, o swap, y copy"),
            entry("/ ; Ctrl+N / Ctrl+P", "search the transcript; next / previous match"),
            entry("Space", "toggle between the chief and the last other stream"),
            Line::raw(""),
            heading("Permissions popup"),
            entry("a / f / d", "allow once / allow for session / deny"),
            entry("1 .. 9", "choose a numbered offered option"),
            entry("y / Enter or Esc", "confirm or cancel a deny / session answer"),
            entry("PgUp / PgDn", "scroll the permission question and detail"),
            entry("j / k (permissions pane)", "select among several open permission requests"),
            Line::raw(""),
            heading("Prompt input mode (i)"),
            entry("Enter", "send the prompt (or run the selected / command)"),
            entry("Shift+Enter / Alt+Enter / Ctrl+J", "insert a new line"),
            entry("Ctrl+S / Esc", "steer the running turn / leave the draft"),
            entry("arrows, Home / End", "move the cursor (Ctrl+A/E/B/F work too)"),
            entry("Backspace / Delete", "delete characters; Ctrl+W / Alt+D delete words"),
            entry("Ctrl+U / Ctrl+K / Ctrl+Y", "delete to line start / end; yank"),
            entry("Up / Down", "move lines and browse per-stream prompt history"),
            entry("Ctrl+C / Ctrl+D", "clear then quit / exit an empty editor"),
            entry("!command / !!command", "run a terminal command in the stream workdir"),
            entry("/", "open the slash-command menu (Tab complete, Enter run)"),
            Line::raw(""),
            heading("Pickers (model and thinking level)"),
            entry("type / Backspace / Ctrl+U", "filter the list / edit the query / clear it"),
            entry("arrows, Ctrl+N / P, PgUp / PgDn", "move the selection; Home / End jump; Ctrl+D pages"),
            entry("Enter / Esc", "choose the selected entry / cancel"),
            heading("Slash commands in the prompt input"),
            entry("/model [provider/model]", "open the model picker or switch the stream model"),
            entry("/thinking [level]", "open the thinking-level picker or set the level"),
            entry("/reasoning", "open the live model reasoning overlay like v"),
            entry("/group [name], /tasks [mode]", "assign/clear stream group; cycle or set task sidebar"),
            entry("/access", "show/edit chief access: p policy, a add rule, x remove rule, r reset overrides"),
            entry("/zoom", "toggle zoom like o"),
            entry("/new, /abort, /wake, /sleep", "new session, abort turn, start/confirm stop stream"),
            entry("/select, /refresh, /supervisor", "select/copy mode, refresh, Supervisor panel"),
            entry("/stop-supervisor", "stop the supervisor after confirmation, leaving no background process"),
            entry("/help, /quit", "open this help overlay or quit"),
            entry("unknown /text", "sent to the agent as an ordinary prompt"),
            Line::raw(""),
            heading("Overlays and confirmations"),
            entry("new session (n / /new)", "y or Enter confirms; any other key cancels"),
            entry("Supervisor panel (p)", "r reloads config, R restarts, S stops after y/Enter; p/Esc closes"),
            entry("restart confirmation", "y or Enter restarts; Esc cancels"),
            Line::raw(""),
            heading("Task sidebar (chief-owned, read-only)"),
            entry("T / /tasks [mode]", "cycle narrow -> expanded -> hidden; narrow shows id + status"),
            entry(
                "Tab / h / l then j / k",
                "focus and scroll; gg/G top/bottom; cyan queued, yellow active, green done, red cancelled",
            ),
        ]
    }

    fn render_help_overlay(&self, frame: &mut Frame, area: Rect) {
        frame.render_widget(Clear, area);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(self.palette.focus_border).add_modifier(Modifier::BOLD))
            .title(Line::styled(
                " Keyboard Help — Esc / ? / q closes · j/k scroll ",
                Style::default().fg(self.palette.yellow).add_modifier(Modifier::BOLD),
            ));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        let lines = self.help_lines();
        let visible = usize::from(inner.height).max(1);
        let max_scroll = lines.len().saturating_sub(visible);
        self.help_scroll_limit.set(max_scroll);
        let scroll = self.help_scroll.min(max_scroll);
        let shown: Vec<Line<'static>> = lines.into_iter().skip(scroll).take(visible).collect();
        frame.render_widget(Paragraph::new(Text::from(shown)), inner);
    }

    fn render_permission_confirm_popup(&self, frame: &mut Frame, area: Rect) {
        let Some(pending) = &self.confirm_permission_answer else {
            return;
        };
        let width = area.width.saturating_sub(4).clamp(1, 78);
        let height = area.height.saturating_sub(2).clamp(1, 10);
        let popup = Rect {
            x: area.x.saturating_add(area.width.saturating_sub(width) / 2),
            y: area.y.saturating_add(area.height.saturating_sub(height) / 2),
            width,
            height,
        };
        let lines = vec![
            Line::styled(
                "Confirm permission answer",
                Style::default().fg(self.palette.yellow).add_modifier(Modifier::BOLD),
            ),
            Line::raw(""),
            Line::from(vec![
                Span::styled("Stream: ", Style::default().fg(self.palette.dim)),
                Span::styled(pending.open.stream.to_string(), Style::default().fg(self.palette.yellow)),
                Span::styled(" · request ", Style::default().fg(self.palette.dim)),
                Span::styled(pending.open.request.id.clone(), Style::default().fg(self.palette.cyan)),
            ]),
            Line::from(vec![
                Span::styled("Choice: ", Style::default().fg(self.palette.dim)),
                Span::styled(
                    pending.choice.clone(),
                    Style::default().fg(self.palette.red).add_modifier(Modifier::BOLD),
                ),
            ]),
            Line::styled(
                "Deny and remember-for-session choices take effect immediately and are journaled.",
                Style::default().fg(self.palette.text),
            ),
            Line::raw(""),
            Line::styled(
                "Press y or Enter to confirm · Esc or any other key cancels",
                Style::default().fg(self.palette.cyan),
            ),
        ];
        frame.render_widget(Clear, popup);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(self.palette.red).add_modifier(Modifier::BOLD))
            .title(Line::styled(
                " Permission Confirmation ",
                Style::default().fg(self.palette.yellow).add_modifier(Modifier::BOLD),
            ));
        let paragraph = Paragraph::new(Text::from(lines)).block(block);
        frame.render_widget(paragraph, popup);
    }

    fn render_stop_stream_popup(&self, frame: &mut Frame, area: Rect, key: &StreamKey) {
        let width = area.width.saturating_sub(4).clamp(1, 78);
        let height = area.height.saturating_sub(2).clamp(1, 10);
        let popup = Rect {
            x: area.x.saturating_add(area.width.saturating_sub(width) / 2),
            y: area.y.saturating_add(area.height.saturating_sub(height) / 2),
            width,
            height,
        };
        let view = self.streams.iter().find(|view| view.key == *key);
        let warning = match view.map(|view| view.status) {
            Some(_status) if is_chief_stream(key) => {
                "The chief stream always stays running; stopping it will be refused.".to_owned()
            }
            Some(status) if matches!(status, Status::Working | Status::WaitingForPermission) => format!(
                "Stream `{key}` is {} — the supervisor refuses to stop a busy stream; abort the turn first so a working process is not interrupted.",
                status.word()
            ),
            Some(Status::Sleeping) => format!("Stream `{key}` is already sleeping."),
            _ => format!(
                "This stops the agent process for `{key}`; its session is kept and resumes when woken again with w."
            ),
        };
        let lines = vec![
            Line::styled(
                format!("Stop stream `{key}`?"),
                Style::default().fg(self.palette.yellow).add_modifier(Modifier::BOLD),
            ),
            Line::raw(""),
            Line::styled(warning, Style::default().fg(self.palette.text)),
            Line::raw(""),
            Line::styled(
                "Press y or Enter to confirm · Esc or any other key cancels",
                Style::default().fg(self.palette.cyan),
            ),
        ];
        frame.render_widget(Clear, popup);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(self.palette.yellow).add_modifier(Modifier::BOLD))
            .title(Line::styled(
                " Stop stream ",
                Style::default().fg(self.palette.yellow).add_modifier(Modifier::BOLD),
            ));
        let paragraph = Paragraph::new(Text::from(lines)).wrap(Wrap { trim: false }).block(block);
        frame.render_widget(paragraph, popup);
    }

    fn render_new_session_popup(&self, frame: &mut Frame, area: Rect, key: &StreamKey) {
        let width = area.width.saturating_sub(4).clamp(1, 72);
        let height = area.height.saturating_sub(2).clamp(1, 8);
        let popup = Rect {
            x: area.x.saturating_add(area.width.saturating_sub(width) / 2),
            y: area.y.saturating_add(area.height.saturating_sub(height) / 2),
            width,
            height,
        };
        let lines = vec![
            Line::from(Span::styled(
                format!("Start a fresh session for `{key}`?"),
                Style::default().fg(self.palette.text).add_modifier(Modifier::BOLD),
            )),
            Line::styled(
                "Context, usage, log and open requests reset; the old log is archived.",
                Style::default().fg(self.palette.dim),
            ),
            Line::styled("", Style::default()),
            Line::styled("y / Enter confirm · Esc cancel", Style::default().fg(self.palette.cyan)),
        ];
        let block = Block::default()
            .borders(Borders::ALL)
            .title("New session?")
            .border_style(Style::default().fg(self.palette.yellow).add_modifier(Modifier::BOLD));
        frame.render_widget(Clear, popup);
        let paragraph = Paragraph::new(Text::from(lines)).wrap(Wrap { trim: false }).block(block);
        frame.render_widget(paragraph, popup);
    }

    fn render_supervisor_panel(&self, frame: &mut Frame, area: Rect) {
        let width = area.width.saturating_sub(4).clamp(36, 96).min(area.width);
        let height = area.height.saturating_sub(2).clamp(10, 24).min(area.height);
        let popup = Rect {
            x: area.x.saturating_add(area.width.saturating_sub(width) / 2),
            y: area.y.saturating_add(area.height.saturating_sub(height) / 2),
            width,
            height,
        };
        frame.render_widget(Clear, popup);
        let connection = if self.reconnect {
            "unavailable / reconnecting".to_owned()
        } else if let Some(error) = &self.last_error {
            format!("error: {error}")
        } else {
            "connected".to_owned()
        };
        let ownership = match self.supervisor_owned_pid {
            Some(pid) => format!("owned by this console (pid {pid})"),
            None => "attached to an already running supervisor (pid unknown)".to_owned(),
        };
        let socket = if self.supervisor_socket.as_os_str().is_empty() {
            "(unknown)".to_owned()
        } else {
            self.supervisor_socket.display().to_string()
        };
        let log_path = if self.supervisor_log.as_os_str().is_empty() {
            "(unknown)".to_owned()
        } else {
            self.supervisor_log.display().to_string()
        };
        let tail = read_log_tail(&self.supervisor_log, 7, 32 * 1024);
        let mut lines = vec![
            Line::styled(
                format!("Connection: {connection}"),
                Style::default()
                    .fg(if self.reconnect { self.palette.red } else { self.palette.green })
                    .add_modifier(Modifier::BOLD),
            ),
            Line::styled(format!("Socket: {socket}"), Style::default().fg(self.palette.text)),
            Line::styled(format!("Supervisor: {ownership}"), Style::default().fg(self.palette.dim)),
            Line::styled(format!("Log: {log_path}"), Style::default().fg(self.palette.dim)),
            Line::raw(""),
            Line::styled("Log tail:", Style::default().fg(self.palette.cyan).add_modifier(Modifier::BOLD)),
        ];
        if tail.is_empty() {
            lines.push(Line::styled("(no log lines yet)", Style::default().fg(self.palette.muted)));
        } else {
            for line in tail {
                lines.push(Line::styled(truncate(&line, 110), Style::default().fg(self.palette.text)));
            }
        }
        lines.push(Line::raw(""));
        lines.push(Line::styled(
            "r reload config · R restart supervisor · S stop supervisor · p/Esc close",
            Style::default().fg(self.palette.muted),
        ));
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(self.palette.cyan).add_modifier(Modifier::BOLD))
            .title(" Supervisor ");
        let paragraph = Paragraph::new(Text::from(lines)).wrap(Wrap { trim: false }).block(block);
        frame.render_widget(paragraph, popup);
    }

    fn render_restart_supervisor_popup(&self, frame: &mut Frame, area: Rect) {
        let width = area.width.saturating_sub(4).clamp(20, 76).min(area.width);
        let height = area.height.saturating_sub(2).clamp(6, 9).min(area.height);
        let popup = Rect {
            x: area.x.saturating_add(area.width.saturating_sub(width) / 2),
            y: area.y.saturating_add(area.height.saturating_sub(height) / 2),
            width,
            height,
        };
        let running = self
            .streams
            .iter()
            .filter(|view| matches!(view.status, Status::Working | Status::WaitingForPermission))
            .count();
        let lines = vec![
            Line::styled(
                "Restart the supervisor?",
                Style::default().fg(self.palette.text).add_modifier(Modifier::BOLD),
            ),
            Line::styled(
                if running > 0 {
                    format!(
                        "{running} active stream(s) will be interrupted; streams and logs restore after the restart."
                    )
                } else {
                    "Streams and logs restore after the restart.".to_owned()
                },
                Style::default().fg(self.palette.yellow),
            ),
            Line::styled(
                "A detached orch serve is started again and this console reconnects.",
                Style::default().fg(self.palette.dim),
            ),
            Line::styled("y / Enter confirm · Esc cancel", Style::default().fg(self.palette.cyan)),
        ];
        let block = Block::default()
            .borders(Borders::ALL)
            .title("Restart supervisor")
            .border_style(Style::default().fg(self.palette.yellow).add_modifier(Modifier::BOLD));
        frame.render_widget(Clear, popup);
        let paragraph = Paragraph::new(Text::from(lines)).wrap(Wrap { trim: false }).block(block);
        frame.render_widget(paragraph, popup);
    }

    fn render_stop_supervisor_popup(&self, frame: &mut Frame, area: Rect) {
        let width = area.width.saturating_sub(4).clamp(20, 78).min(area.width);
        let height = area.height.saturating_sub(2).clamp(7, 10).min(area.height);
        let popup = Rect {
            x: area.x.saturating_add(area.width.saturating_sub(width) / 2),
            y: area.y.saturating_add(area.height.saturating_sub(height) / 2),
            width,
            height,
        };
        let running = self
            .streams
            .iter()
            .filter(|view| matches!(view.status, Status::Working | Status::WaitingForPermission))
            .count();
        let lines = vec![
            Line::styled("Stop the supervisor?", Style::default().fg(self.palette.text).add_modifier(Modifier::BOLD)),
            Line::styled(
                if running > 0 {
                    format!(
                        "{running} active stream(s) will be interrupted; every agent session stops and no supervisor stays in the background."
                    )
                } else {
                    "Every agent session stops and no supervisor stays in the background.".to_owned()
                },
                Style::default().fg(self.palette.yellow),
            ),
            Line::styled(
                "Streams restore the next time a supervisor starts; press R in the panel to start a fresh one.",
                Style::default().fg(self.palette.dim),
            ),
            Line::styled("y / Enter confirm · Esc cancel", Style::default().fg(self.palette.cyan)),
        ];
        let block = Block::default()
            .borders(Borders::ALL)
            .title("Stop supervisor")
            .border_style(Style::default().fg(self.palette.yellow).add_modifier(Modifier::BOLD));
        frame.render_widget(Clear, popup);
        let paragraph = Paragraph::new(Text::from(lines)).wrap(Wrap { trim: false }).block(block);
        frame.render_widget(paragraph, popup);
    }

    fn render_picker(&self, frame: &mut Frame, area: Rect) {
        let Some(picker) = &self.picker else {
            return;
        };
        let width = area.width.saturating_sub(4).clamp(20, 64);
        let height = area.height.saturating_sub(4).clamp(6, 14);
        let x = area.x.saturating_add(area.width.saturating_sub(width) / 2);
        let y = area.y.saturating_add(area.height.saturating_sub(height) / 2);
        let popup = Rect::new(x, y, width, height);
        frame.render_widget(Clear, popup);
        let filtered = picker_filtered(picker);
        let total = filtered.len();
        let providers = if picker.providers.is_empty() { "none".to_owned() } else { picker.providers.join(", ") };
        let position = if total == 0 {
            if picker.models.is_empty() { "no models".to_owned() } else { "0/0".to_owned() }
        } else {
            format!("{}/{total}", picker.cursor.saturating_add(1).min(total))
        };
        let search = if picker.query.is_empty() { String::new() } else { format!(" · search \"{}\"", picker.query) };
        let title = format!("Models for `{}`{search} · {position} · providers: {providers}", picker.key);
        let block =
            Block::default().borders(Borders::ALL).border_style(Style::default().fg(self.palette.cyan)).title(title);
        let inner = block.inner(popup);
        frame.render_widget(block, popup);
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Min(0)])
            .split(inner);
        let search_area = chunks.first().copied().unwrap_or(inner);
        let list_area = chunks.get(1).copied().unwrap_or(inner);
        let search_line = Line::from(vec![
            Span::styled("search: ".to_owned(), Style::default().fg(self.palette.dim)),
            Span::styled(format!("{}_", picker.query), Style::default().fg(self.palette.text)),
        ]);
        frame.render_widget(Paragraph::new(search_line), search_area);
        if total == 0 {
            let empty = if picker.models.is_empty() {
                "no models reported by the backend".to_owned()
            } else {
                format!("no models match `{}`", picker.query)
            };
            let paragraph = Paragraph::new(Line::styled(empty, Style::default().fg(self.palette.dim)));
            frame.render_widget(paragraph, list_area);
            return;
        }
        let visible_rows = usize::from(list_area.height).max(1);
        let (start, end) = picker_window(picker.cursor, total, visible_rows);
        let items: Vec<ListItem> = filtered
            .iter()
            .enumerate()
            .skip(start)
            .take(end.saturating_sub(start))
            .map(|(index, model)| {
                let selected = index == picker.cursor;
                let marker = if selected { "> " } else { "  " };
                let style = if selected {
                    Style::default().bg(self.palette.selected_bg).fg(self.palette.text).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(self.palette.text)
                };
                ListItem::new(Line::styled(format!("{marker}{}", format_model(model)), style))
            })
            .collect();
        let list = List::new(items);
        frame.render_widget(list, list_area);
    }

    fn render_thinking_picker(&self, frame: &mut Frame, area: Rect) {
        let Some(picker) = &self.thinking_picker else {
            return;
        };
        let width = area.width.saturating_sub(4).clamp(20, 64);
        let height = area.height.saturating_sub(4).clamp(6, 14);
        let x = area.x.saturating_add(area.width.saturating_sub(width) / 2);
        let y = area.y.saturating_add(area.height.saturating_sub(height) / 2);
        let popup = Rect::new(x, y, width, height);
        frame.render_widget(Clear, popup);
        let filtered = thinking_picker_filtered(picker);
        let total = filtered.len();
        let position = if total == 0 {
            "0/0".to_owned()
        } else {
            format!("{}/{total}", picker.cursor.saturating_add(1).min(total))
        };
        let current = picker.current.as_deref().unwrap_or("unknown");
        let search = if picker.query.is_empty() { String::new() } else { format!(" · search \"{}\"", picker.query) };
        let title = format!("Thinking level for `{}`{search} · {position} · current: {current}", picker.key);
        let block =
            Block::default().borders(Borders::ALL).border_style(Style::default().fg(self.palette.cyan)).title(title);
        let inner = block.inner(popup);
        frame.render_widget(block, popup);
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(1), Constraint::Min(0)])
            .split(inner);
        let search_area = chunks.first().copied().unwrap_or(inner);
        let list_area = chunks.get(1).copied().unwrap_or(inner);
        let search_line = Line::from(vec![
            Span::styled("search: ".to_owned(), Style::default().fg(self.palette.dim)),
            Span::styled(format!("{}_", picker.query), Style::default().fg(self.palette.text)),
        ]);
        frame.render_widget(Paragraph::new(search_line), search_area);
        if total == 0 {
            let paragraph = Paragraph::new(Line::styled(
                format!("no thinking levels match `{}`", picker.query),
                Style::default().fg(self.palette.dim),
            ));
            frame.render_widget(paragraph, list_area);
            return;
        }
        let visible_rows = usize::from(list_area.height).max(1);
        let (start, end) = picker_window(picker.cursor, total, visible_rows);
        let items: Vec<ListItem> = filtered
            .iter()
            .enumerate()
            .skip(start)
            .take(end.saturating_sub(start))
            .map(|(index, level)| {
                let selected = index == picker.cursor;
                let marker = if selected { "> " } else { "  " };
                let style = if selected {
                    Style::default().bg(self.palette.selected_bg).fg(self.palette.text).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(self.palette.text)
                };
                let current = if picker.current.as_deref() == Some(level.as_str()) { " (current)" } else { "" };
                ListItem::new(Line::styled(format!("{marker}{level}{current}"), style))
            })
            .collect();
        frame.render_widget(List::new(items), list_area);
    }

    fn transcript_entries(&self, key: &StreamKey, width: usize) -> Vec<(Line<'static>, Option<String>, Option<usize>)> {
        let mut lines = Vec::new();
        let Some(events) = self.logs.get(key) else {
            return lines;
        };
        let mut index = 0usize;
        while let Some(logged) = events.get(index) {
            if matches!(logged.event, AgentEvent::CommandOutput { .. }) {
                let block_index = index;
                let mut text = String::new();
                while let Some(output) = events.get(index) {
                    match &output.event {
                        AgentEvent::CommandOutput { text: part } => {
                            text.push_str(part);
                            index = index.saturating_add(1);
                        }
                        _ => break,
                    }
                }
                if !text.is_empty() {
                    let rendered: Vec<Line<'static>> = self
                        .palette
                        .command_output_lines(&text)
                        .into_iter()
                        .flat_map(|line| wrap_styled_line(&line, width))
                        .collect();
                    let seq = events.get(block_index).map(|logged| logged.seq).unwrap_or(0);
                    let long = rendered.len() > COLLAPSE_LINE_THRESHOLD;
                    let expanded = self.expanded_blocks.contains(&(key.clone(), seq));
                    if long {
                        let label = if expanded { "collapse" } else { "expand" };
                        let summary = Line::styled(
                            format!("[command output: {} lines — Enter {label}]", rendered.len()),
                            Style::default().fg(self.palette.green).add_modifier(Modifier::BOLD),
                        );
                        for wrapped in wrap_styled_line(&summary, width) {
                            lines.push((wrapped, None, Some(block_index)));
                        }
                    }
                    if !long || expanded {
                        let rule =
                            Line::from(Span::styled("─".repeat(width.max(1)), Style::default().fg(self.palette.green)));
                        lines.push((rule.clone(), None, Some(block_index)));
                        for wrapped in rendered {
                            lines.push((wrapped, None, Some(block_index)));
                        }
                        lines.push((rule, None, Some(block_index)));
                    }
                }
                continue;
            }
            let image_path = match &logged.event {
                AgentEvent::Image { path } => Some(path.clone()),
                _ => None,
            };
            if let AgentEvent::ToolResult { name, ok, .. } = &logged.event {
                let rendered: Vec<Line<'static>> = self
                    .palette
                    .event_lines(&logged.event, is_chief_stream(key))
                    .into_iter()
                    .flat_map(|line| wrap_styled_line(&line, width))
                    .collect();
                if rendered.len() > COLLAPSE_LINE_THRESHOLD {
                    let expanded = self.expanded_blocks.contains(&(key.clone(), logged.seq));
                    let label = if expanded { "collapse" } else { "expand" };
                    let status = if *ok { "ok" } else { "error" };
                    let summary = Line::styled(
                        format!("[{TOOL_ICON} {name} {status}: {} lines — Enter {label}]", rendered.len()),
                        Style::default().fg(self.palette.tool_call).add_modifier(Modifier::BOLD),
                    );
                    for wrapped in wrap_styled_line(&summary, width) {
                        lines.push((wrapped, None, Some(index)));
                    }
                    if expanded {
                        for wrapped in rendered {
                            lines.push((wrapped, None, Some(index)));
                        }
                    }
                    index = index.saturating_add(1);
                    continue;
                }
            }
            let chief = is_chief_stream(key);
            let person_prompt = matches!(&logged.event, AgentEvent::Prompt { sent_by, .. } if sent_by == "person");
            let chief_message = chief && matches!(&logged.event, AgentEvent::Message { .. });
            let highlight = if person_prompt {
                Some((self.palette.cyan, self.palette.user_bg))
            } else if chief_message {
                Some((self.palette.agent, self.palette.chief_bg))
            } else {
                None
            };
            if let Some((rule_color, _)) = highlight {
                lines.push((rule_line(width, rule_color), None, Some(index)));
            }
            for line in self.palette.event_lines_with_width(&logged.event, chief, width) {
                for wrapped in wrap_styled_line(&line, width) {
                    let wrapped = match highlight {
                        Some((_, bg)) => pad_line_to_width(wrapped, width, bg),
                        None => wrapped,
                    };
                    lines.push((wrapped, image_path.clone(), Some(index)));
                }
            }
            if let Some((rule_color, _)) = highlight {
                lines.push((rule_line(width, rule_color), None, Some(index)));
            }
            index = index.saturating_add(1);
        }
        lines
    }

    #[cfg(test)]
    fn transcript_lines(&self, key: &StreamKey, width: usize) -> Vec<(Line<'static>, Option<String>)> {
        self.transcript_entries(key, width).into_iter().map(|(line, image, _)| (line, image)).collect()
    }

    /// Returns the image path under a terminal cell when that cell is an image line.
    pub fn click_at(&self, column: u16, row: u16) -> Option<String> {
        self.image_hits
            .borrow()
            .iter()
            .find(|(rect, _)| {
                column >= rect.x
                    && column < rect.x.saturating_add(rect.width)
                    && row >= rect.y
                    && row < rect.y.saturating_add(rect.height)
            })
            .map(|(_, path)| path.clone())
    }
}

fn format_tokens(count: u64) -> String {
    if count < 1_000 {
        count.to_string()
    } else if count < 10_000 {
        let tenths = count.saturating_add(50) / 100;
        format!("{}.{}k", tenths / 10, tenths % 10)
    } else if count < 1_000_000 {
        format!("{}k", count.saturating_add(500) / 1_000)
    } else if count < 10_000_000 {
        let tenths = count.saturating_add(50_000) / 100_000;
        format!("{}.{}M", tenths / 10, tenths % 10)
    } else {
        format!("{}M", count.saturating_add(500_000) / 1_000_000)
    }
}

fn format_resource_usage(usage: &ResourceUsage) -> String {
    let memory = format_memory(usage.memory_bytes);
    match usage.cpu_tenths {
        Some(tenths) => format!("CPU {}.{}% · RAM {memory}", tenths / 10, tenths % 10),
        None => format!("CPU … · RAM {memory}"),
    }
}

fn format_memory(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    if bytes >= GB {
        let tenths = bytes.saturating_mul(10) / GB;
        format!("{}.{}G", tenths / 10, tenths % 10)
    } else if bytes >= MB {
        let tenths = bytes.saturating_mul(10) / MB;
        if tenths.is_multiple_of(10) {
            format!("{}M", tenths / 10)
        } else {
            format!("{}.{}M", tenths / 10, tenths % 10)
        }
    } else if bytes >= KB {
        format!("{}K", bytes / KB)
    } else {
        format!("{bytes}B")
    }
}

fn format_usage_summary(usage: &UsageSummary) -> String {
    let mut parts = Vec::new();
    if usage.input > 0 {
        parts.push(format!("↑{}", format_tokens(usage.input)));
    }
    if usage.output > 0 {
        parts.push(format!("↓{}", format_tokens(usage.output)));
    }
    if usage.cache_read > 0 {
        parts.push(format!("R{}", format_tokens(usage.cache_read)));
    }
    if usage.cache_write > 0 {
        parts.push(format!("W{}", format_tokens(usage.cache_write)));
    }
    if (usage.cache_read > 0 || usage.cache_write > 0)
        && let Some(tenths) = usage.cache_hit_tenths
    {
        parts.push(format!("CH{}.{}%", tenths / 10, tenths % 10));
    }
    if usage.cost_micros > 0 {
        parts.push(format!("${}.{:03}", usage.cost_micros / 1_000_000, (usage.cost_micros % 1_000_000) / 1000));
    }
    if let Some(window) = usage.context_window.filter(|window| *window > 0) {
        let tenths = usage.context_tokens.saturating_mul(1000).checked_div(window).unwrap_or(0);
        let suffix = if usage.auto_compact { " (auto)" } else { "" };
        parts.push(format!("{}.{}%/{}{}", tenths / 10, tenths % 10, format_tokens(window), suffix));
    }
    if parts.is_empty() { "tokens: no usage yet".to_owned() } else { parts.join(" ") }
}

const CHIEF_ICON: &str = "🤖";
const ASSISTANT_ICON: &str = "🧠";
const TOOL_ICON: &str = "🔧";
const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
const SPINNER_INTERVAL: Duration = Duration::from_millis(80);

fn is_chief_stream(key: &StreamKey) -> bool {
    key.as_str() == "chief"
}

fn is_assistant_stream(key: &StreamKey) -> bool {
    key.as_str() == "assistant"
}

fn is_pinned_stream(key: &StreamKey) -> bool {
    is_chief_stream(key) || is_assistant_stream(key)
}

fn pane_title(focused: bool, title: &str) -> String {
    if focused { format!("* {title}") } else { title.to_owned() }
}

fn prefixed(prefix: String, prefix_color: Color, rest: String, rest_color: Color) -> Line<'static> {
    Line::from(vec![
        Span::styled(prefix, Style::default().fg(prefix_color).add_modifier(Modifier::BOLD)),
        Span::styled(rest, Style::default().fg(rest_color)),
    ])
}

fn rule_line(width: usize, color: Color) -> Line<'static> {
    Line::from(Span::styled("─".repeat(width.max(1)), Style::default().fg(color).add_modifier(Modifier::BOLD)))
}

fn pad_line_to_width(mut line: Line<'static>, width: usize, bg: Color) -> Line<'static> {
    let used: usize = line.spans.iter().map(|span| span.content.chars().count()).sum();
    if used < width {
        line.spans.push(Span::styled(" ".repeat(width - used), Style::default().bg(bg)));
    }
    line
}

impl Default for TuiApp {
    fn default() -> Self {
        Self::new()
    }
}

/// Maps Russian ЙЦУКЕН letter keys to the Latin key on the same physical key.
fn latin_shortcut(ch: char) -> char {
    match ch.to_lowercase().next().unwrap_or(ch) {
        'й' => 'q',
        'ц' => 'w',
        'у' => 'e',
        'к' => 'r',
        'е' => 't',
        'н' => 'y',
        'г' => 'u',
        'ш' => 'i',
        'щ' => 'o',
        'з' => 'p',
        'х' => '[',
        'ъ' => ']',
        'ф' => 'a',
        'ы' => 's',
        'в' => 'd',
        'а' => 'f',
        'п' => 'g',
        'р' => 'h',
        'о' => 'j',
        'л' => 'k',
        'д' => 'l',
        'ж' => ';',
        'э' => '\'',
        'я' => 'z',
        'ч' => 'x',
        'с' => 'c',
        'м' => 'v',
        'и' => 'b',
        'т' => 'n',
        'ь' => 'm',
        'б' => ',',
        'ю' => '.',
        other => other,
    }
}

fn normalize_shortcut_key(mut key: KeyEvent) -> KeyEvent {
    if key.modifiers.contains(KeyModifiers::CONTROL) || key.modifiers.contains(KeyModifiers::ALT) {
        return key;
    }
    if let KeyCode::Char(ch) = key.code {
        let mapped = latin_shortcut(ch);
        let mapped = if ch.is_uppercase() { mapped.to_uppercase().next().unwrap_or(mapped) } else { mapped };
        key.code = KeyCode::Char(mapped);
    }
    key
}

fn parse_slash_command(text: &str) -> Option<(&'static SlashCommand, &str)> {
    let trimmed = text.trim_start();
    let without_slash = trimmed.strip_prefix('/')?;
    let (name, args) = match without_slash.find(char::is_whitespace) {
        Some(index) => (without_slash.get(..index)?, without_slash.get(index..).unwrap_or_default().trim()),
        None => (without_slash, ""),
    };
    SLASH_COMMANDS.iter().find(|command| command.name == name).map(|command| (command, args))
}

/// Joins hint segments that fit the footer width without clipping; a too-long first segment is elided.
fn fit_hints(segments: &[&str], width: usize) -> String {
    let width = width.max(1);
    let mut result = String::new();
    for segment in segments {
        let separator = if result.is_empty() { "" } else { " · " };
        let extra = separator.chars().count().saturating_add(segment.chars().count());
        if result.chars().count().saturating_add(extra) <= width {
            result.push_str(separator);
            result.push_str(segment);
        } else if result.is_empty() {
            let limit = width.saturating_sub(1).max(1);
            result.extend(segment.chars().take(limit));
            if segment.chars().count() > limit && width > 1 {
                result.push('…');
            }
            break;
        } else {
            break;
        }
    }
    result
}

fn picker_window(cursor: usize, total: usize, visible: usize) -> (usize, usize) {
    if total == 0 || visible == 0 {
        return (0, 0);
    }
    let visible = visible.min(total);
    let start = cursor.saturating_add(1).saturating_sub(visible).min(total.saturating_sub(visible));
    (start, start.saturating_add(visible).min(total))
}

fn render_markdown(text: &str, palette: &Palette, width: usize) -> Vec<Line<'static>> {
    render_markdown_depth(text, palette, width, 0)
}

fn render_markdown_depth(text: &str, palette: &Palette, width: usize, depth: u8) -> Vec<Line<'static>> {
    let width = width.max(4);
    let source: Vec<&str> = text.lines().collect();
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut index = 0usize;
    while let Some(raw) = source.get(index).copied() {
        let trimmed = raw.trim_start();
        if let Some((fence_char, fence_count, info)) = fence_open(trimmed) {
            let lang = info.split_whitespace().next().unwrap_or("");
            let mut code: Vec<&str> = Vec::new();
            index = index.saturating_add(1);
            while let Some(body) = source.get(index).copied() {
                if fence_closes(body, fence_char, fence_count) {
                    index = index.saturating_add(1);
                    break;
                }
                code.push(body);
                index = index.saturating_add(1);
            }
            let markdown_lang = lang.eq_ignore_ascii_case("markdown") || lang.eq_ignore_ascii_case("md");
            if markdown_lang && depth < 4 {
                let inner = code.join("\n");
                out.extend(render_markdown_depth(&inner, palette, width, depth.saturating_add(1)));
            } else {
                push_code_block(&mut out, lang, &code, palette, width);
            }
            continue;
        }
        if is_table_start(&source, index) {
            index = push_table(&mut out, &source, index, palette, width);
            continue;
        }
        if let Some((heading, content)) = heading_parts(trimmed) {
            let level_trim = heading.saturating_sub(1).min(2);
            let heading_color = if level_trim == 0 { palette.cyan } else { palette.model };
            let style = Style::default().fg(heading_color).add_modifier(Modifier::BOLD);
            let mut spans = inline_spans(content, palette, style);
            if spans.is_empty() {
                spans.push(Span::styled(String::new(), style));
            }
            out.push(Line::from(spans));
            index = index.saturating_add(1);
            continue;
        }
        if is_horizontal_rule(trimmed) {
            out.push(Line::from(Span::styled("─".repeat(width), Style::default().fg(palette.muted))));
            index = index.saturating_add(1);
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix('>') {
            let content = rest.strip_prefix(' ').unwrap_or(rest);
            let mut spans = vec![Span::styled("│ ".to_owned(), Style::default().fg(palette.dim))];
            spans.extend(inline_spans(content, palette, Style::default().fg(palette.dim)));
            out.push(Line::from(spans));
            index = index.saturating_add(1);
            continue;
        }
        if let Some((prefix, rest)) = list_prefix(raw) {
            let mut spans = vec![Span::styled(prefix, Style::default().fg(palette.cyan).add_modifier(Modifier::BOLD))];
            spans.extend(inline_spans(rest, palette, Style::default().fg(palette.text)));
            out.push(Line::from(spans));
            index = index.saturating_add(1);
            continue;
        }
        if trimmed.is_empty() {
            out.push(Line::default());
        } else {
            let spans = inline_spans(raw.trim_end(), palette, Style::default().fg(palette.text));
            out.push(Line::from(spans));
        }
        index = index.saturating_add(1);
    }
    out
}

fn fence_open(line: &str) -> Option<(char, usize, &str)> {
    let ch = line.chars().next()?;
    if ch != '`' && ch != '~' {
        return None;
    }
    let count = line.chars().take_while(|candidate| *candidate == ch).count();
    if count < 3 {
        return None;
    }
    let rest = line.get(count..)?;
    if ch == '`' && rest.contains('`') {
        return None;
    }
    Some((ch, count, rest.trim()))
}

fn fence_closes(line: &str, ch: char, count: usize) -> bool {
    let trimmed = line.trim();
    let run = trimmed.chars().take_while(|candidate| *candidate == ch).count();
    if run < count || run == 0 {
        return false;
    }
    trimmed.get(run..).is_some_and(|rest| rest.trim().is_empty())
}

fn heading_parts(line: &str) -> Option<(usize, &str)> {
    let hashes = line.chars().take_while(|ch| *ch == '#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let rest = line.get(hashes..)?;
    let content = rest.strip_prefix(' ')?;
    Some((hashes, content.trim_end().trim_end_matches('#').trim_end()))
}

fn is_horizontal_rule(line: &str) -> bool {
    let trimmed = line.trim();
    let mut chars = trimmed.chars().filter(|ch| !ch.is_whitespace());
    let Some(first) = chars.next() else {
        return false;
    };
    if !matches!(first, '-' | '*' | '_') {
        return false;
    }
    let mut count = 1usize;
    for ch in chars {
        if ch != first {
            return false;
        }
        count = count.saturating_add(1);
    }
    count >= 3
}

fn list_prefix(line: &str) -> Option<(String, &str)> {
    let trimmed = line.trim_start();
    let indent = line.strip_suffix(trimmed).unwrap_or("");
    let rest = if let Some(rest) =
        trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("* ")).or_else(|| trimmed.strip_prefix("+ "))
    {
        if let Some(done) = rest.strip_prefix("[x] ").or_else(|| rest.strip_prefix("[X] ")) {
            return Some((format!("{indent}☑ {done}"), done));
        }
        if let Some(open) = rest.strip_prefix("[ ] ") {
            return Some((format!("{indent}☐ {open}"), open));
        }
        (format!("{indent}• "), rest)
    } else {
        let digits = trimmed.chars().take_while(|ch| ch.is_ascii_digit()).count();
        if digits == 0 {
            return None;
        }
        let after = trimmed.get(digits..)?;
        let rest = after.strip_prefix(". ").or_else(|| after.strip_prefix(") "))?;
        let number: String = trimmed.chars().take(digits).collect();
        (format!("{indent}{number}. "), rest)
    };
    Some(rest)
}

fn split_table_row(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    let trimmed = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let trimmed = trimmed.strip_suffix('|').unwrap_or(trimmed);
    trimmed.split('|').map(|cell| cell.trim().to_owned()).collect()
}

fn is_table_separator(line: &str) -> bool {
    let cells = split_table_row(line);
    !cells.is_empty()
        && cells.iter().all(|cell| {
            let compact: String = cell.chars().filter(|ch| !ch.is_whitespace()).collect();
            compact.len() >= 3 && compact.contains('-') && compact.chars().all(|ch| ch == '-' || ch == ':')
        })
}

fn is_table_start(source: &[&str], index: usize) -> bool {
    let Some(header) = source.get(index).copied() else {
        return false;
    };
    let Some(separator) = source.get(index.saturating_add(1)).copied() else {
        return false;
    };
    header.contains('|') && is_table_separator(separator)
}

fn table_alignment(cell: &str) -> u8 {
    let compact: String = cell.chars().filter(|ch| !ch.is_whitespace()).collect();
    let left = compact.starts_with(':');
    let right = compact.ends_with(':');
    match (left, right) {
        (true, true) => 1,
        (false, true) => 2,
        _ => 0,
    }
}

fn push_table(out: &mut Vec<Line<'static>>, source: &[&str], start: usize, palette: &Palette, width: usize) -> usize {
    let header = split_table_row(source.get(start).copied().unwrap_or(""));
    let separator = split_table_row(source.get(start.saturating_add(1)).copied().unwrap_or(""));
    let mut body: Vec<Vec<String>> = Vec::new();
    let mut index = start.saturating_add(2);
    while let Some(line) = source.get(index).copied() {
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.contains('|') {
            break;
        }
        body.push(split_table_row(trimmed));
        index = index.saturating_add(1);
    }
    let columns = header.len().max(separator.len()).max(body.iter().map(Vec::len).max().unwrap_or(0));
    let overhead = columns.saturating_mul(3).saturating_add(1);
    let available = width.saturating_sub(overhead);
    if columns == 0 || available < columns {
        for line in source.get(start..index).unwrap_or(&[]) {
            out.push(Line::from(inline_spans(line.trim(), palette, Style::default().fg(palette.text))));
        }
        return index;
    }
    let cell_text = |cell: &str| -> String {
        inline_spans(cell, palette, Style::default().fg(palette.text))
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    };
    let header: Vec<String> =
        (0..columns).map(|col| cell_text(header.get(col).map(String::as_str).unwrap_or(""))).collect();
    let body: Vec<Vec<String>> = body
        .into_iter()
        .map(|row| (0..columns).map(|col| cell_text(row.get(col).map(String::as_str).unwrap_or(""))).collect())
        .collect();
    let mut widths = vec![1usize; columns];
    for (col, width_slot) in widths.iter_mut().enumerate() {
        let header_len = header.get(col).map(|text| text.chars().count()).unwrap_or(0);
        let body_len = body.iter().filter_map(|row| row.get(col)).map(|text| text.chars().count()).max().unwrap_or(0);
        *width_slot = header_len.max(body_len).max(1).min(width.max(1));
    }
    while widths.iter().sum::<usize>() > available {
        let Some((col, _)) = widths.iter().enumerate().filter(|(_, slot)| **slot > 1).max_by_key(|(_, slot)| **slot)
        else {
            break;
        };
        if let Some(slot) = widths.get_mut(col) {
            *slot = slot.saturating_sub(1);
        }
    }
    let alignments: Vec<u8> =
        (0..columns).map(|col| separator.get(col).map(|cell| table_alignment(cell)).unwrap_or(0)).collect();
    let border_style = Style::default().fg(palette.dim);
    push_table_rule(out, '┌', '┬', '┐', &widths, border_style);
    push_table_row(out, &header, &widths, &alignments, palette, true, border_style);
    push_table_rule(out, '├', '┼', '┤', &widths, border_style);
    for row in &body {
        push_table_row(out, row, &widths, &alignments, palette, false, border_style);
    }
    push_table_rule(out, '└', '┴', '┘', &widths, border_style);
    index
}

fn push_table_rule(out: &mut Vec<Line<'static>>, left: char, mid: char, right: char, widths: &[usize], style: Style) {
    let mut text = String::new();
    text.push(left);
    for (col, width) in widths.iter().enumerate() {
        if col > 0 {
            text.push(mid);
        }
        text.push_str(&"─".repeat(width.saturating_add(2)));
    }
    text.push(right);
    out.push(Line::from(Span::styled(text, style)));
}

fn push_table_row(
    out: &mut Vec<Line<'static>>,
    cells: &[String],
    widths: &[usize],
    alignments: &[u8],
    palette: &Palette,
    header: bool,
    border_style: Style,
) {
    let wrapped: Vec<Vec<String>> = widths
        .iter()
        .enumerate()
        .map(|(col, width)| {
            let text = cells.get(col).map(String::as_str).unwrap_or("");
            wrap_cell(text, *width)
        })
        .collect();
    let rows = wrapped.iter().map(Vec::len).max().unwrap_or(1).max(1);
    let cell_style = if header {
        Style::default().fg(palette.yellow).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(palette.text)
    };
    for row in 0..rows {
        let mut spans = vec![Span::styled("│", border_style)];
        for (col, width) in widths.iter().enumerate() {
            let content = wrapped.get(col).and_then(|lines| lines.get(row)).map(String::as_str).unwrap_or("");
            let align = alignments.get(col).copied().unwrap_or(0);
            let padded = align_cell(content, *width, align);
            spans.push(Span::styled(format!(" {padded} "), cell_style));
            spans.push(Span::styled("│", border_style));
        }
        out.push(Line::from(spans));
    }
}

fn wrap_cell(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return vec![String::new()];
    }
    let mut rows = Vec::new();
    let mut pos = 0usize;
    while pos < chars.len() {
        let end = pos.saturating_add(width).min(chars.len());
        rows.push(chars.get(pos..end).map(|slice| slice.iter().collect()).unwrap_or_default());
        pos = end;
    }
    rows
}

fn align_cell(text: &str, width: usize, align: u8) -> String {
    let len = text.chars().count();
    let padding = width.saturating_sub(len);
    let right = match align {
        2 => padding,
        1 => padding / 2,
        _ => 0,
    };
    let left = padding.saturating_sub(right);
    format!("{}{}{}", " ".repeat(left), text, " ".repeat(right))
}

fn push_code_block(out: &mut Vec<Line<'static>>, lang: &str, lines: &[&str], palette: &Palette, width: usize) {
    let border = Style::default().fg(palette.cyan);
    let label: String = if lang.is_empty() { "code".to_owned() } else { lang.to_owned() };
    let label: String = label.chars().take(width.saturating_sub(5)).collect();
    let mut title = format!("┌─ {label} ");
    let used = title.chars().count();
    if used < width {
        title.push_str(&"─".repeat(width.saturating_sub(used)));
    }
    out.push(Line::from(Span::styled(title, border)));
    let content_width = width.saturating_sub(2).max(1);
    for raw in lines {
        let expanded = raw.replace('\t', "    ");
        let chars: Vec<char> = expanded.chars().collect();
        if chars.is_empty() {
            push_code_row(out, "", palette, content_width);
            continue;
        }
        let mut pos = 0usize;
        while pos < chars.len() {
            let end = pos.saturating_add(content_width).min(chars.len());
            let chunk: String = chars.get(pos..end).map(|slice| slice.iter().collect()).unwrap_or_default();
            push_code_row(out, &chunk, palette, content_width);
            pos = end;
        }
    }
    out.push(Line::from(Span::styled("└".to_owned() + &"─".repeat(width.saturating_sub(1)), border)));
}

fn push_code_row(out: &mut Vec<Line<'static>>, chunk: &str, palette: &Palette, content_width: usize) {
    let code_style = Style::default().fg(palette.code_fg).bg(palette.code_bg);
    let used = chunk.chars().count();
    let padding = content_width.saturating_sub(used);
    out.push(Line::from(vec![
        Span::styled(
            "│ ".to_owned(),
            Style::default().fg(palette.cyan).bg(palette.code_bg).add_modifier(Modifier::BOLD),
        ),
        Span::styled(chunk.to_owned(), code_style),
        Span::styled(" ".repeat(padding), code_style),
    ]));
}

fn inline_spans(text: &str, palette: &Palette, base: Style) -> Vec<Span<'static>> {
    inline_spans_depth(text, palette, base, 0)
}

fn inline_spans_depth(text: &str, palette: &Palette, base: Style, depth: u8) -> Vec<Span<'static>> {
    let chars: Vec<char> = text.chars().collect();
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut buffer = String::new();
    let mut index = 0usize;
    while let Some(&ch) = chars.get(index) {
        if ch == '\\'
            && let Some(&next) = chars.get(index.saturating_add(1))
        {
            buffer.push(next);
            index = index.saturating_add(2);
            continue;
        }
        if ch == '`'
            && let Some(end) = find_char(&chars, index.saturating_add(1), '`')
        {
            push_inline_buffer(&mut spans, &mut buffer, base);
            let inner: String =
                chars.get(index.saturating_add(1)..end).map(|slice| slice.iter().collect()).unwrap_or_default();
            spans.push(Span::styled(
                inner,
                Style::default().fg(palette.code_fg).bg(palette.code_bg).add_modifier(Modifier::BOLD),
            ));
            index = end.saturating_add(1);
            continue;
        }
        if ch == '['
            && let Some((label, url, end)) = parse_link(&chars, index)
        {
            push_inline_buffer(&mut spans, &mut buffer, base);
            let link_style = base.fg(palette.cyan).add_modifier(Modifier::UNDERLINED);
            spans.extend(inline_spans_depth(&label, palette, link_style, depth.saturating_add(1)));
            if !url.is_empty() && url != label {
                spans.push(Span::styled(format!(" ({url})"), base.fg(palette.dim)));
            }
            index = end;
            continue;
        }
        if depth < 4 && ch == '*' {
            if chars.get(index.saturating_add(1)) == Some(&'*')
                && let Some(end) = find_sequence(&chars, index.saturating_add(2), '*', '*')
            {
                push_inline_buffer(&mut spans, &mut buffer, base);
                let inner: String =
                    chars.get(index.saturating_add(2)..end).map(|slice| slice.iter().collect()).unwrap_or_default();
                spans.extend(inline_spans_depth(
                    &inner,
                    palette,
                    base.add_modifier(Modifier::BOLD),
                    depth.saturating_add(1),
                ));
                index = end.saturating_add(2);
                continue;
            }
            if chars.get(index.saturating_add(1)) != Some(&'*')
                && let Some(end) = find_char(&chars, index.saturating_add(1), '*')
                && end > index.saturating_add(1)
            {
                push_inline_buffer(&mut spans, &mut buffer, base);
                let inner: String =
                    chars.get(index.saturating_add(1)..end).map(|slice| slice.iter().collect()).unwrap_or_default();
                spans.extend(inline_spans_depth(
                    &inner,
                    palette,
                    base.add_modifier(Modifier::ITALIC),
                    depth.saturating_add(1),
                ));
                index = end.saturating_add(1);
                continue;
            }
        }
        buffer.push(ch);
        index = index.saturating_add(1);
    }
    push_inline_buffer(&mut spans, &mut buffer, base);
    spans
}

fn push_inline_buffer(spans: &mut Vec<Span<'static>>, buffer: &mut String, style: Style) {
    if !buffer.is_empty() {
        spans.push(Span::styled(std::mem::take(buffer), style));
    }
}

fn find_char(chars: &[char], start: usize, needle: char) -> Option<usize> {
    let mut index = start;
    while let Some(&ch) = chars.get(index) {
        if ch == needle {
            return Some(index);
        }
        index = index.saturating_add(1);
    }
    None
}

fn find_sequence(chars: &[char], start: usize, first: char, second: char) -> Option<usize> {
    let mut index = start;
    while let (Some(&a), Some(&b)) = (chars.get(index), chars.get(index.saturating_add(1))) {
        if a == first && b == second {
            return Some(index);
        }
        index = index.saturating_add(1);
    }
    None
}

fn parse_link(chars: &[char], start: usize) -> Option<(String, String, usize)> {
    let close = find_char(chars, start.saturating_add(1), ']')?;
    if chars.get(close.saturating_add(1)) != Some(&'(') {
        return None;
    }
    let paren = find_char(chars, close.saturating_add(2), ')')?;
    let label: String =
        chars.get(start.saturating_add(1)..close).map(|slice| slice.iter().collect()).unwrap_or_default();
    let url: String = chars.get(close.saturating_add(2)..paren).map(|slice| slice.iter().collect()).unwrap_or_default();
    Some((label, url.trim().to_owned(), paren.saturating_add(1)))
}

fn wrap_styled_line(line: &Line<'static>, width: usize) -> Vec<Line<'static>> {
    let width = width.max(1);
    let mut cells: Vec<(char, Style)> = Vec::new();
    for span in &line.spans {
        for ch in span.content.chars() {
            cells.push((ch, span.style));
        }
    }
    if cells.is_empty() {
        return vec![Line::default()];
    }
    let mut rows: Vec<Line<'static>> = Vec::new();
    let mut start = 0usize;
    while start < cells.len() {
        let mut segment_end = start;
        while segment_end < cells.len() && cells.get(segment_end).is_some_and(|(ch, _)| *ch != '\n') {
            segment_end = segment_end.saturating_add(1);
        }
        if segment_end == start {
            rows.push(Line::default());
            start = segment_end.saturating_add(1);
            continue;
        }
        let mut pos = start;
        while pos < segment_end {
            let remaining = segment_end.saturating_sub(pos);
            if remaining <= width {
                if let Some(row) = cells.get(pos..segment_end) {
                    rows.push(styled_line_from_cells(row));
                }
                break;
            }
            let limit = pos.saturating_add(width).min(segment_end);
            let mut break_at = limit;
            if let Some(index) =
                (pos..limit).rev().find(|index| cells.get(*index).is_some_and(|(ch, _)| *ch == ' ' || *ch == '\t'))
                && index > pos
            {
                break_at = index.saturating_add(1);
            }
            if let Some(row) = cells.get(pos..break_at) {
                rows.push(styled_line_from_cells(row));
            }
            pos = break_at.max(pos.saturating_add(1));
        }
        start = segment_end.saturating_add(1);
    }
    if rows.is_empty() {
        rows.push(Line::default());
    }
    rows
}

fn log_line_text(line: &Line<'static>) -> String {
    let text: String = line.spans.iter().map(|span| span.content.as_ref()).collect();
    text.trim_end_matches([' ', '\t']).to_owned()
}

fn clamp_line_col(line: Option<&String>, col: usize) -> usize {
    let len = line.map(|text| text.chars().count()).unwrap_or(0);
    if len == 0 { 0 } else { col.min(len.saturating_sub(1)) }
}

fn clamp_log_cursor(mut cursor: LogCursor, lines: &[String]) -> LogCursor {
    if lines.is_empty() {
        cursor.row = 0;
        cursor.col = 0;
        if let Some(visual) = &mut cursor.visual {
            visual.anchor_row = 0;
            visual.anchor_col = 0;
        }
        return cursor;
    }
    let last = lines.len().saturating_sub(1);
    cursor.row = cursor.row.min(last);
    cursor.col = clamp_line_col(lines.get(cursor.row), cursor.col);
    if let Some(visual) = &mut cursor.visual {
        visual.anchor_row = visual.anchor_row.min(last);
        visual.anchor_col = clamp_line_col(lines.get(visual.anchor_row), visual.anchor_col);
    }
    cursor
}

fn log_visual_range(cursor: &LogCursor, lines: &[String], row: usize) -> Option<(usize, usize)> {
    let visual = cursor.visual.as_ref()?;
    let len = lines.get(row)?.chars().count();
    if len == 0 {
        return None;
    }
    match visual.kind {
        LogVisualKind::Line => {
            let first = visual.anchor_row.min(cursor.row);
            let last = visual.anchor_row.max(cursor.row);
            if row >= first && row <= last { Some((0, len.saturating_sub(1))) } else { None }
        }
        LogVisualKind::Char => {
            let anchor = (visual.anchor_row, visual.anchor_col);
            let head = (cursor.row, cursor.col);
            let (start, end) = if anchor <= head { (anchor, head) } else { (head, anchor) };
            if row < start.0 || row > end.0 {
                return None;
            }
            let from = if row == start.0 { start.1.min(len.saturating_sub(1)) } else { 0 };
            let to = if row == end.0 { end.1.min(len.saturating_sub(1)) } else { len.saturating_sub(1) };
            if from <= to { Some((from, to)) } else { None }
        }
    }
}

fn log_visual_text(cursor: &LogCursor, lines: &[String]) -> Option<String> {
    let visual = cursor.visual.as_ref()?;
    if lines.is_empty() {
        return None;
    }
    match visual.kind {
        LogVisualKind::Line => {
            let first = visual.anchor_row.min(cursor.row);
            let last = visual.anchor_row.max(cursor.row);
            let selected = lines.get(first..=last)?;
            Some(selected.join("\n"))
        }
        LogVisualKind::Char => {
            let anchor = (visual.anchor_row, visual.anchor_col);
            let head = (cursor.row, cursor.col);
            let (start, end) = if anchor <= head { (anchor, head) } else { (head, anchor) };
            let mut rows = Vec::new();
            for row in start.0..=end.0 {
                let text = lines.get(row)?;
                let chars: Vec<char> = text.chars().collect();
                if chars.is_empty() {
                    rows.push(String::new());
                    continue;
                }
                let from = if row == start.0 { start.1.min(chars.len().saturating_sub(1)) } else { 0 };
                let to =
                    if row == end.0 { end.1.min(chars.len().saturating_sub(1)) } else { chars.len().saturating_sub(1) };
                if from > to {
                    rows.push(String::new());
                } else {
                    let segment = chars.get(from..=to).map(|chars| chars.iter().collect()).unwrap_or_default();
                    rows.push(segment);
                }
            }
            Some(rows.join("\n"))
        }
    }
}

fn style_log_line(
    line: &Line<'static>,
    selection: Option<(usize, usize)>,
    cursor_col: Option<usize>,
    selection_style: Style,
    cursor_style: Style,
) -> Line<'static> {
    let mut cells: Vec<(char, Style)> = Vec::new();
    for span in &line.spans {
        for ch in span.content.chars() {
            cells.push((ch, span.style));
        }
    }
    if cells.is_empty() {
        if cursor_col.is_some() {
            return Line::from(Span::styled(" ".to_owned(), cursor_style));
        }
        return Line::default();
    }
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut buffer = String::new();
    let mut current: Option<Style> = None;
    for (index, (ch, base)) in cells.into_iter().enumerate() {
        let mut style = base;
        if selection.is_some_and(|(from, to)| index >= from && index <= to) {
            style = style.patch(selection_style);
        }
        if cursor_col == Some(index) {
            style = style.patch(cursor_style);
        }
        match current {
            Some(active) if active == style => buffer.push(ch),
            Some(active) => {
                spans.push(Span::styled(std::mem::take(&mut buffer), active));
                buffer.push(ch);
                current = Some(style);
            }
            None => {
                buffer.push(ch);
                current = Some(style);
            }
        }
    }
    if let Some(active) = current {
        spans.push(Span::styled(buffer, active));
    }
    Line::from(spans)
}

fn flatten_log_lines(lines: &[String]) -> (Vec<char>, Vec<usize>) {
    let mut chars = Vec::new();
    let mut starts = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        starts.push(chars.len());
        chars.extend(line.chars());
        if index.saturating_add(1) < lines.len() {
            chars.push('\n');
        }
    }
    (chars, starts)
}

fn log_pos_to_flat(lines: &[String], starts: &[usize], row: usize, col: usize) -> usize {
    let base = starts.get(row).copied().unwrap_or(0);
    let len = lines.get(row).map(|line| line.chars().count()).unwrap_or(0);
    if len == 0 { base } else { base.saturating_add(col.min(len.saturating_sub(1))) }
}

fn log_flat_to_pos(chars: &[char], lines: &[String], starts: &[usize], index: usize) -> (usize, usize) {
    if lines.is_empty() || chars.is_empty() {
        return (0, 0);
    }
    let index = index.min(chars.len().saturating_sub(1));
    let row = starts.partition_point(|start| *start <= index).saturating_sub(1).min(lines.len().saturating_sub(1));
    let line_len = lines.get(row).map(|line| line.chars().count()).unwrap_or(0);
    if line_len == 0 {
        return (row, 0);
    }
    let col = index.saturating_sub(starts.get(row).copied().unwrap_or(0));
    (row, col.min(line_len.saturating_sub(1)))
}

fn log_word_forward(lines: &[String], row: usize, col: usize, count: usize) -> (usize, usize) {
    let (chars, starts) = flatten_log_lines(lines);
    if chars.is_empty() {
        return (row, col);
    }
    let is_space = |ch: char| ch.is_whitespace();
    let mut index = log_pos_to_flat(lines, &starts, row, col);
    for _ in 0..count.max(1) {
        if index < chars.len() && !is_space(chars[index]) {
            while index < chars.len() && !is_space(chars[index]) {
                index = index.saturating_add(1);
            }
        }
        while index < chars.len() && is_space(chars[index]) {
            index = index.saturating_add(1);
        }
        if index >= chars.len() {
            index = chars.len().saturating_sub(1);
            break;
        }
    }
    log_flat_to_pos(&chars, lines, &starts, index)
}

fn log_word_backward(lines: &[String], row: usize, col: usize, count: usize) -> (usize, usize) {
    let (chars, starts) = flatten_log_lines(lines);
    if chars.is_empty() {
        return (row, col);
    }
    let is_space = |ch: char| ch.is_whitespace();
    let mut index = log_pos_to_flat(lines, &starts, row, col);
    for _ in 0..count.max(1) {
        if index > 0 {
            index = index.saturating_sub(1);
        }
        while index > 0 && is_space(chars[index]) {
            index = index.saturating_sub(1);
        }
        while index > 0 && !is_space(chars[index.saturating_sub(1)]) {
            index = index.saturating_sub(1);
        }
    }
    log_flat_to_pos(&chars, lines, &starts, index)
}

fn log_word_end(lines: &[String], row: usize, col: usize, count: usize) -> (usize, usize) {
    let (chars, starts) = flatten_log_lines(lines);
    if chars.is_empty() {
        return (row, col);
    }
    let is_space = |ch: char| ch.is_whitespace();
    let mut index = log_pos_to_flat(lines, &starts, row, col);
    for _ in 0..count.max(1) {
        if index.saturating_add(1) < chars.len() {
            index = index.saturating_add(1);
        }
        while index < chars.len() && is_space(chars[index]) {
            index = index.saturating_add(1);
        }
        if index >= chars.len() {
            index = chars.len().saturating_sub(1);
            break;
        }
        while index.saturating_add(1) < chars.len() && !is_space(chars[index.saturating_add(1)]) {
            index = index.saturating_add(1);
        }
    }
    log_flat_to_pos(&chars, lines, &starts, index)
}

fn skip_ansi_escape(chars: &mut std::iter::Peekable<std::str::Chars<'_>>, style: &mut Style, default_style: Style) {
    match chars.next() {
        None => {}
        Some('[') => {
            let mut body = String::new();
            for ch in chars.by_ref() {
                if ('@'..='~').contains(&ch) {
                    if ch == 'm' {
                        apply_sgr(&body, style, default_style);
                    }
                    break;
                }
                if body.len() < 128 {
                    body.push(ch);
                }
            }
        }
        Some(']') => {
            while let Some(ch) = chars.next() {
                if ch == '\u{7}' {
                    break;
                }
                if ch == '\u{1b}' {
                    if chars.peek() == Some(&'\\') {
                        let _ = chars.next();
                    }
                    break;
                }
            }
        }
        Some('(') | Some(')') | Some('*') | Some('+') | Some('-') | Some('.') | Some('/') => {
            let _ = chars.next();
        }
        Some(_) => {}
    }
}

fn apply_sgr(body: &str, style: &mut Style, default_style: Style) {
    let codes: Vec<u16> =
        if body.is_empty() { vec![0] } else { body.split(';').map(|part| part.parse::<u16>().unwrap_or(0)).collect() };
    let mut index = 0usize;
    while let Some(code) = codes.get(index).copied() {
        index = index.saturating_add(1);
        match code {
            0 => *style = default_style,
            1 => *style = (*style).add_modifier(Modifier::BOLD),
            2 => *style = (*style).add_modifier(Modifier::DIM),
            3 => *style = (*style).add_modifier(Modifier::ITALIC),
            4 => *style = (*style).add_modifier(Modifier::UNDERLINED),
            7 => *style = (*style).add_modifier(Modifier::REVERSED),
            8 => *style = (*style).add_modifier(Modifier::HIDDEN),
            9 => *style = (*style).add_modifier(Modifier::CROSSED_OUT),
            22 => *style = (*style).remove_modifier(Modifier::BOLD | Modifier::DIM),
            23 => *style = (*style).remove_modifier(Modifier::ITALIC),
            24 => *style = (*style).remove_modifier(Modifier::UNDERLINED),
            27 => *style = (*style).remove_modifier(Modifier::REVERSED),
            28 => *style = (*style).remove_modifier(Modifier::HIDDEN),
            29 => *style = (*style).remove_modifier(Modifier::CROSSED_OUT),
            30..=37 => style.fg = Some(ansi_color(u8::try_from(code - 30).unwrap_or(0))),
            39 => style.fg = default_style.fg,
            40..=47 => style.bg = Some(ansi_color(u8::try_from(code - 40).unwrap_or(0))),
            49 => style.bg = default_style.bg,
            90..=97 => style.fg = Some(ansi_bright_color(u8::try_from(code - 90).unwrap_or(0))),
            100..=107 => style.bg = Some(ansi_bright_color(u8::try_from(code - 100).unwrap_or(0))),
            38 | 48 => {
                let background = code == 48;
                let mode = codes.get(index).copied().unwrap_or(0);
                index = index.saturating_add(1);
                match mode {
                    5 => {
                        let value = codes.get(index).copied().unwrap_or(0);
                        index = index.saturating_add(1);
                        if let Ok(value) = u8::try_from(value) {
                            set_ansi_channel(style, background, Color::Indexed(value));
                        }
                    }
                    2 => {
                        let r = codes.get(index).copied().unwrap_or(0);
                        let g = codes.get(index.saturating_add(1)).copied().unwrap_or(0);
                        let b = codes.get(index.saturating_add(2)).copied().unwrap_or(0);
                        index = index.saturating_add(3);
                        if let (Ok(r), Ok(g), Ok(b)) = (u8::try_from(r), u8::try_from(g), u8::try_from(b)) {
                            set_ansi_channel(style, background, Color::Rgb(r, g, b));
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

fn set_ansi_channel(style: &mut Style, background: bool, color: Color) {
    if background {
        style.bg = Some(color);
    } else {
        style.fg = Some(color);
    }
}

fn ansi_color(index: u8) -> Color {
    match index {
        0 => Color::Black,
        1 => Color::Red,
        2 => Color::Green,
        3 => Color::Yellow,
        4 => Color::Blue,
        5 => Color::Magenta,
        6 => Color::Cyan,
        _ => Color::Gray,
    }
}

fn ansi_bright_color(index: u8) -> Color {
    match index {
        0 => Color::DarkGray,
        1 => Color::LightRed,
        2 => Color::LightGreen,
        3 => Color::LightYellow,
        4 => Color::LightBlue,
        5 => Color::LightMagenta,
        6 => Color::LightCyan,
        _ => Color::White,
    }
}

fn styled_line_from_cells(cells: &[(char, Style)]) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut current = String::new();
    let mut current_style: Option<Style> = None;
    for (ch, style) in cells {
        match current_style {
            Some(active) if active == *style => current.push(*ch),
            Some(active) => {
                spans.push(Span::styled(std::mem::take(&mut current), active));
                current_style = Some(*style);
                current.push(*ch);
            }
            None => {
                current_style = Some(*style);
                current.push(*ch);
            }
        }
    }
    if let Some(style) = current_style {
        spans.push(Span::styled(current, style));
    }
    Line::from(spans)
}

/// Wraps the editor text for display and returns the rows plus the row holding the cursor marker.
fn wrapped_input_display(text: &str, cursor: usize, width: usize) -> (Vec<String>, usize) {
    let width = width.max(1);
    let mut chars: Vec<char> = text.chars().collect();
    let cursor = cursor.min(chars.len());
    chars.insert(cursor, '_');
    let mut rows: Vec<String> = Vec::new();
    let mut cursor_row = 0usize;
    let mut row = String::new();
    let mut cells = 0usize;
    let mut index = 0usize;
    while let Some(ch) = chars.get(index).copied() {
        if ch == '\n' {
            rows.push(std::mem::take(&mut row));
            cells = 0;
            index = index.saturating_add(1);
            if index >= chars.len() {
                rows.push(String::new());
                break;
            }
            continue;
        }
        if cells >= width {
            rows.push(std::mem::take(&mut row));
            cells = 0;
        }
        if index == cursor {
            cursor_row = rows.len();
        }
        row.push(ch);
        cells = cells.saturating_add(1);
        index = index.saturating_add(1);
    }
    if rows.is_empty() || !row.is_empty() {
        rows.push(row);
    }
    let last_row = rows.len().saturating_sub(1);
    (rows, cursor_row.min(last_row))
}

fn format_model(model: &ModelChoice) -> String {
    match &model.provider {
        Some(provider) => format!("{provider}/{}", model.model),
        None => model.model.clone(),
    }
}

fn status_from_word(word: &str) -> Option<Status> {
    match word {
        "idle" => Some(Status::Idle),
        "working" => Some(Status::Working),
        "waiting" => Some(Status::WaitingForPermission),
        "crashed" => Some(Status::Crashed),
        "resuming" => Some(Status::Resuming),
        "sleeping" => Some(Status::Sleeping),
        _ => None,
    }
}

fn event_summary(event: &AgentEvent) -> String {
    let raw = match event {
        AgentEvent::Started { detail } => format!("started: {detail}"),
        AgentEvent::Message { text } => format!("message: {text}"),
        AgentEvent::Prompt { sent_by, text } => format!("{sent_by}: {text}"),
        AgentEvent::ToolCall { name, summary } => format!("tool call {name}: {summary}"),
        AgentEvent::ToolResult { name, ok, summary } => {
            let status = if *ok { "ok" } else { "error" };
            format!("tool result {name} {status}: {summary}")
        }
        AgentEvent::Permission(request) => format!("permission {}: {}", request.id, request.title),
        AgentEvent::TurnEnded => "turn ended".to_owned(),
        AgentEvent::Usage(_) => "usage updated".to_owned(),
        AgentEvent::ThinkingLevelChanged { level } => format!("thinking level: {level}"),
        AgentEvent::Reasoning { text } => format!("reasoning: {text}"),
        AgentEvent::Image { path } => format!("image: {path}"),
        AgentEvent::Command { command, .. } => format!("$ {command}"),
        AgentEvent::CommandOutput { text } => format!("command output: {text}"),
        AgentEvent::CommandFinished { exit_code, cancelled } => {
            if *cancelled {
                "command cancelled".to_owned()
            } else {
                match exit_code {
                    Some(code) => format!("command exited ({code})"),
                    None => "command finished".to_owned(),
                }
            }
        }
        AgentEvent::Failed { message } => format!("failed: {message}"),
        AgentEvent::Exited { code } => match code {
            Some(code) => format!("exited ({code})"),
            None => "exited".to_owned(),
        },
    };
    truncate(&raw, 80)
}

fn last_reasoning_line(text: &str) -> Option<&str> {
    text.lines().rev().map(str::trim).find(|line| !line.is_empty())
}

fn truncate(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() { format!("{head}…") } else { head }
}

fn fit_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    if max_chars == 1 {
        return "…".to_owned();
    }
    let head: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{head}…")
}

fn task_status_glyph(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Queued => "○",
        TaskStatus::Active => "▶",
        TaskStatus::Done => "✓",
        TaskStatus::Cancelled => "×",
    }
}

fn permission_actor_label(answered_by: &str) -> String {
    match answered_by {
        "person" | "owner" => "owner".to_owned(),
        "chief" => "chief (auto)".to_owned(),
        other if other.trim().is_empty() => "unknown".to_owned(),
        other => format!("{other} (auto)"),
    }
}

fn permission_choice_needs_confirmation(choice: &str) -> bool {
    let lower = choice.to_lowercase();
    option_matches('d', choice)
        || option_matches('f', choice)
        || lower.contains("deny")
        || lower.contains("session")
        || lower.contains("remember")
        || lower.contains("always")
        || lower.contains("never")
        || lower.contains("block")
}

fn option_matches(shortcut: char, option: &str) -> bool {
    let lower = option.to_lowercase();
    match shortcut {
        'a' => {
            lower.contains("allow once")
                || lower == "allow"
                || lower == "yes"
                || (lower.contains("allow") && !lower.contains("stream") && !lower.contains("always"))
        }
        'f' => {
            lower.contains("stream")
                || lower.contains("session")
                || lower.contains("always")
                || lower.contains("project")
        }
        'd' => lower.contains("deny") || lower == "no" || lower == "reject" || lower == "cancel",
        _ => false,
    }
}

struct ClipboardText {
    text: String,
    truncated: bool,
}

#[derive(Clone, Copy)]
struct ClipboardHelper {
    program: &'static str,
    args: &'static [&'static str],
}

const CLIPBOARD_HELPERS: &[ClipboardHelper] = &[
    ClipboardHelper { program: "wl-copy", args: &[] },
    ClipboardHelper { program: "xclip", args: &["-selection", "clipboard"] },
    ClipboardHelper { program: "xsel", args: &["--clipboard", "--input"] },
    ClipboardHelper { program: "pbcopy", args: &[] },
];

fn bounded_clipboard_text(raw: &str) -> ClipboardText {
    let mut text = String::new();
    let mut truncated = false;
    for (index, ch) in raw.chars().enumerate() {
        if index >= CLIPBOARD_CHAR_LIMIT {
            truncated = true;
            break;
        }
        text.push(ch);
    }
    if truncated {
        text.push('…');
    }
    ClipboardText { text, truncated }
}

fn event_clipboard_label(event: &AgentEvent) -> &'static str {
    match event {
        AgentEvent::Started { .. } => "started message",
        AgentEvent::Message { .. } => "agent reply",
        AgentEvent::Prompt { sent_by, .. } if sent_by == "person" => "your prompt",
        AgentEvent::Prompt { .. } => "prompt",
        AgentEvent::ToolCall { .. } => "tool call",
        AgentEvent::ToolResult { .. } => "tool result",
        AgentEvent::Permission(_) => "permission request",
        AgentEvent::TurnEnded => "turn marker",
        AgentEvent::Usage(_) => "usage report",
        AgentEvent::ThinkingLevelChanged { .. } => "thinking level change",
        AgentEvent::Reasoning { .. } => "reasoning text",
        AgentEvent::Image { .. } => "image path",
        AgentEvent::Command { .. } => "terminal command",
        AgentEvent::CommandOutput { .. } => "command output",
        AgentEvent::CommandFinished { .. } => "command result",
        AgentEvent::Failed { .. } => "failure message",
        AgentEvent::Exited { .. } => "exit message",
    }
}

fn event_clipboard_text(event: &AgentEvent) -> Option<ClipboardText> {
    let raw = match event {
        AgentEvent::Started { detail } => detail.as_str(),
        AgentEvent::Message { text } => text.as_str(),
        AgentEvent::Prompt { text, .. } => text.as_str(),
        AgentEvent::ToolCall { summary, .. } => summary.as_str(),
        AgentEvent::ToolResult { summary, .. } => summary.as_str(),
        AgentEvent::Permission(request) => request.title.as_str(),
        AgentEvent::ThinkingLevelChanged { level } => level.as_str(),
        AgentEvent::Reasoning { text } => text.as_str(),
        AgentEvent::Image { path } => path.as_str(),
        AgentEvent::Command { command, .. } => command.as_str(),
        AgentEvent::CommandOutput { text } => text.as_str(),
        AgentEvent::Failed { message } => message.as_str(),
        AgentEvent::TurnEnded
        | AgentEvent::Usage(_)
        | AgentEvent::CommandFinished { .. }
        | AgentEvent::Exited { .. } => return None,
    };
    Some(bounded_clipboard_text(raw))
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let encoded_char =
        |value: u8| -> char { TABLE.get(usize::from(value & 0x3f)).copied().map(char::from).unwrap_or('=') };
    let mut out = String::with_capacity(input.len().saturating_add(2) / 3 * 4);
    let mut index = 0usize;
    while index.saturating_add(3) <= input.len() {
        let Some(chunk) = input.get(index..index.saturating_add(3)) else {
            break;
        };
        if let [a, b, c] = chunk {
            out.push(encoded_char(a >> 2));
            out.push(encoded_char(((a & 0x03) << 4) | (b >> 4)));
            out.push(encoded_char(((b & 0x0f) << 2) | (c >> 6)));
            out.push(encoded_char(c & 0x3f));
        }
        index = index.saturating_add(3);
    }
    match input.get(index..) {
        Some([a]) => {
            out.push(encoded_char(a >> 2));
            out.push(encoded_char((a & 0x03) << 4));
            out.push('=');
            out.push('=');
        }
        Some([a, b]) => {
            out.push(encoded_char(a >> 2));
            out.push(encoded_char(((a & 0x03) << 4) | (b >> 4)));
            out.push(encoded_char((b & 0x0f) << 2));
            out.push('=');
        }
        _ => {}
    }
    out
}

fn osc52_sequence(text: &str) -> Vec<u8> {
    let encoded = base64_encode(text.as_bytes());
    let mut sequence = Vec::with_capacity(encoded.len().saturating_add(8));
    sequence.extend_from_slice(b"\x1b]52;c;");
    sequence.extend_from_slice(encoded.as_bytes());
    sequence.push(0x07);
    sequence
}

fn find_clipboard_helper() -> Option<ClipboardHelper> {
    let path = std::env::var_os("PATH")?;
    let directories: Vec<PathBuf> = std::env::split_paths(&path).collect();
    for helper in CLIPBOARD_HELPERS {
        if directories.iter().any(|directory| directory.join(helper.program).is_file()) {
            return Some(*helper);
        }
    }
    None
}

fn helper_write(program: &str, args: &[&str], text: &str) -> Result<(), String> {
    let mut child = std::process::Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("cannot start clipboard helper `{program}`: {error}"))?;
    let write_result = match child.stdin.take() {
        Some(mut stdin) => stdin.write_all(text.as_bytes()),
        None => Ok(()),
    };
    let status_result = child.wait();
    write_result.map_err(|error| format!("cannot send text to clipboard helper `{program}`: {error}"))?;
    let status = status_result.map_err(|error| format!("clipboard helper `{program}` did not finish: {error}"))?;
    if status.success() { Ok(()) } else { Err(format!("clipboard helper `{program}` exited with {status}")) }
}

fn deliver_clipboard(
    text: &str,
    write_osc52: &mut dyn FnMut(&[u8]) -> std::io::Result<()>,
    helper: Option<(&str, &[String])>,
) -> Result<String, String> {
    let sequence = osc52_sequence(text);
    if write_osc52(&sequence).is_ok() {
        return Ok("OSC 52".to_owned());
    }
    if let Some((program, args)) = helper {
        let borrowed: Vec<&str> = args.iter().map(String::as_str).collect();
        helper_write(program, &borrowed, text)?;
        return Ok(program.to_owned());
    }
    Err(
        "cannot copy to the clipboard: OSC 52 write failed and no clipboard helper (wl-copy, xclip, xsel, pbcopy) is on PATH"
            .to_owned(),
    )
}

fn clipboard_notice(stream: &str, label: &str, chars: usize, method: &str) -> String {
    format!("copied {label} of `{stream}` ({chars} chars) to the clipboard via {method}")
}

fn copy_to_clipboard(text: &str) -> Result<String, String> {
    let helper = find_clipboard_helper();
    let mut stdout = std::io::stdout();
    deliver_clipboard(
        text,
        &mut |sequence| {
            stdout.write_all(sequence)?;
            stdout.flush()
        },
        helper
            .map(|helper| {
                let args: Vec<String> = helper.args.iter().map(|arg| (*arg).to_owned()).collect();
                (helper.program, args)
            })
            .as_ref()
            .map(|(program, args)| (*program, args.as_slice())),
    )
}

struct SupervisorLaunch {
    pid: Option<u32>,
    log: PathBuf,
}

fn supervisor_log_path(socket: &Path) -> PathBuf {
    socket.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or_else(|| Path::new(".")).join("serve.log")
}

fn read_log_tail(path: &Path, max_lines: usize, max_bytes: u64) -> Vec<String> {
    if max_lines == 0 || path.as_os_str().is_empty() {
        return Vec::new();
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let Ok(metadata) = file.metadata() else {
        return Vec::new();
    };
    let length = metadata.len();
    let start = length.saturating_sub(max_bytes);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut text = String::new();
    let limit = usize::try_from(max_bytes).unwrap_or(usize::MAX);
    let mut bytes = Vec::new();
    if (&mut file).take(max_bytes).read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    if bytes.len() > limit {
        bytes.truncate(limit);
    }
    text.push_str(&String::from_utf8_lossy(&bytes));
    let mut lines: Vec<String> =
        text.lines().map(str::trim_end).filter(|line| !line.is_empty()).map(str::to_owned).collect();
    if lines.len() > max_lines {
        lines.drain(..lines.len().saturating_sub(max_lines));
    }
    lines
}

fn spawn_detached_process(program: &Path, args: &[String], log_path: &Path) -> Result<std::process::Child, String> {
    if let Some(parent) = log_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create log directory `{}`: {error}", parent.display()))?;
    }
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
        .map_err(|error| format!("cannot open supervisor log `{}`: {error}", log_path.display()))?;
    let stderr =
        log.try_clone().map_err(|error| format!("cannot open supervisor log `{}`: {error}", log_path.display()))?;
    let mut command = std::process::Command::new(program);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::from(log)).stderr(Stdio::from(stderr));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    command.spawn().map_err(|error| format!("cannot start `{}`: {error}", program.display()))
}

fn start_detached_supervisor(socket: &Path) -> Result<SupervisorLaunch, String> {
    let exe = std::env::current_exe().map_err(|error| format!("cannot locate the orch executable: {error}"))?;
    let log = supervisor_log_path(socket);
    let args = vec!["serve".to_owned(), "--socket".to_owned(), socket.to_string_lossy().into_owned()];
    let mut child = spawn_detached_process(&exe, &args, &log)?;
    let pid = child.id();
    for _ in 0..120 {
        if SocketClient::connect(socket).is_ok() {
            let _ = std::thread::Builder::new().name("orch-supervisor-reaper".to_owned()).spawn(move || {
                let _ = child.wait();
            });
            return Ok(SupervisorLaunch { pid: Some(pid), log });
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!("supervisor exited before listening ({status}); see log `{}`", log.display()));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = std::thread::Builder::new().name("orch-supervisor-reaper".to_owned()).spawn(move || {
        let _ = child.wait();
    });
    Err(format!("supervisor did not listen on `{}` within 6 seconds; see log `{}`", socket.display(), log.display()))
}

fn ensure_supervisor_running(socket: &Path) -> Result<Option<SupervisorLaunch>, String> {
    if SocketClient::connect(socket).is_ok() {
        return Ok(None);
    }
    start_detached_supervisor(socket).map(Some)
}

fn stop_supervisor(socket: &Path) -> Result<(), String> {
    let mut client = SocketClient::connect(socket).map_err(|error| error.0)?;
    let _ = client.request(Json::object(vec![("command", Json::string("shutdown"))])).map_err(|error| error.0)?;
    let stopped = (0..120).any(|_| {
        if SocketClient::connect(socket).is_err() {
            true
        } else {
            std::thread::sleep(Duration::from_millis(50));
            false
        }
    });
    if !stopped {
        return Err(format!("the supervisor did not release `{}` within 6 seconds", socket.display()));
    }
    Ok(())
}

fn restart_supervisor(socket: &Path) -> Result<SupervisorLaunch, String> {
    if SocketClient::connect(socket).is_ok() {
        stop_supervisor(socket)?;
    }
    start_detached_supervisor(socket)
}

enum NetMsg {
    Connected,
    Event(Json),
    Disconnected(String),
}

/// Runs the terminal console against the supervisor socket until the person quits.
pub fn run(socket: PathBuf, system_colors: bool, notify: bool) -> Result<(), String> {
    let mut enhanced_keyboard = false;
    let result = run_inner(socket, system_colors, notify, &mut enhanced_keyboard);
    let _ = disable_raw_mode();
    let mut stdout = std::io::stdout();
    if enhanced_keyboard {
        let _ = execute!(stdout, PopKeyboardEnhancementFlags);
    }
    let _ = execute!(stdout, DisableMouseCapture, DisableBracketedPaste, LeaveAlternateScreen, crossterm::cursor::Show);
    let _ = stdout.flush();
    result
}

fn run_inner(socket: PathBuf, system_colors: bool, notify: bool, enhanced_keyboard: &mut bool) -> Result<(), String> {
    let launch = ensure_supervisor_running(&socket)?;
    let supervisor_log =
        launch.as_ref().map(|launch| launch.log.clone()).unwrap_or_else(|| supervisor_log_path(&socket));
    let supervisor_pid = launch.and_then(|launch| launch.pid);
    enable_raw_mode().map_err(|error| format!("cannot put the terminal in raw mode: {error}"))?;
    let keyboard_enhanced = supports_keyboard_enhancement().unwrap_or(false);
    let mut stdout = std::io::stdout();
    let setup = if keyboard_enhanced {
        execute!(
            stdout,
            EnterAlternateScreen,
            EnableMouseCapture,
            EnableBracketedPaste,
            crossterm::cursor::Hide,
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )
    } else {
        execute!(stdout, EnterAlternateScreen, EnableMouseCapture, EnableBracketedPaste, crossterm::cursor::Hide)
    };
    if let Err(error) = setup {
        let _ = disable_raw_mode();
        return Err(format!("cannot open the alternate screen: {error}"));
    }
    *enhanced_keyboard = keyboard_enhanced;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend).map_err(|error| format!("cannot start the terminal: {error}"))?;
    let (net_tx, net_rx) = mpsc::channel::<NetMsg>();
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let thread_tx = net_tx.clone();
    let thread_socket = socket.clone();
    let _ = std::thread::Builder::new()
        .name("orch-tui-events".to_owned())
        .spawn(move || event_thread(thread_socket, thread_tx, thread_stop));
    let mut app = TuiApp::with_system_colors(system_colors).with_notify(notify);
    if let Some(pid) = supervisor_pid {
        app.notice = Some(format!("started detached orch serve (pid {pid}) — press p to open the Supervisor panel"));
    }
    app.set_supervisor_info(socket.clone(), supervisor_log, supervisor_pid);
    let mut client: Option<SocketClient> = None;
    let mut mouse_captured = true;
    refresh_from_supervisor(&mut app, &mut client, &socket);
    let mut last_spinner = Instant::now();
    loop {
        while let Ok(message) = net_rx.try_recv() {
            match message {
                NetMsg::Connected => {
                    app.mark_connected();
                    refresh_from_supervisor(&mut app, &mut client, &socket);
                }
                NetMsg::Event(record) => {
                    let is_notice = record.get("kind").and_then(Json::as_str) == Some("notice");
                    app.apply_event(&record);
                    let notified = app.take_notification();
                    if is_notice || notified {
                        let mut stdout = std::io::stdout();
                        let _ = stdout.write_all(b"\x07");
                        let _ = stdout.flush();
                    }
                }
                NetMsg::Disconnected(reason) => app.mark_disconnected(reason),
            }
        }
        if app.take_refresh() {
            refresh_from_supervisor(&mut app, &mut client, &socket);
        }
        let working = app.streams.iter().any(|view| view.status == Status::Working);
        if working && last_spinner.elapsed() >= SPINNER_INTERVAL {
            app.advance_spinner();
            last_spinner = Instant::now();
        }
        terminal.draw(|frame| app.render(frame)).map_err(|error| format!("cannot draw the console: {error}"))?;
        if event::poll(Duration::from_millis(50)).map_err(|error| format!("cannot poll the terminal: {error}"))? {
            match event::read().map_err(|error| format!("cannot read a terminal event: {error}"))? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    let mut quit = false;
                    if let Some(action) = app.handle_key(key)
                        && let Some(true) = dispatch_action(action, &mut app, &mut client, &socket)
                    {
                        quit = true;
                    }
                    let want_capture = app.mouse_capture_enabled();
                    if want_capture != mouse_captured {
                        let mut stdout = std::io::stdout();
                        let toggled = if want_capture {
                            execute!(stdout, EnableMouseCapture)
                        } else {
                            execute!(stdout, DisableMouseCapture)
                        };
                        if toggled.is_ok() {
                            mouse_captured = want_capture;
                        }
                        let _ = stdout.flush();
                    }
                    if quit {
                        stop.store(true, Ordering::Relaxed);
                        break;
                    }
                }
                Event::Mouse(mouse)
                    if app.mouse_capture_enabled() && mouse.kind == MouseEventKind::Down(MouseButton::Left) =>
                {
                    if let Some(path) = app.click_at(mouse.column, mouse.row)
                        && let Err(error) = open_image(&path)
                    {
                        app.last_error = Some(error);
                    }
                }
                Event::Paste(text) => app.apply_paste(&text),
                _ => {}
            }
        }
    }
    Ok(())
}

fn open_image(path: &str) -> Result<(), String> {
    let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    let mut child = std::process::Command::new(opener)
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("cannot open image `{path}` with `{opener}`: {error}"))?;
    let _ = std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn dispatch_action(action: Action, app: &mut TuiApp, client: &mut Option<SocketClient>, socket: &Path) -> Option<bool> {
    match action {
        Action::Quit => Some(true),
        Action::Request { tag, command } => {
            perform_request(tag, command, app, client, socket);
            None
        }
        Action::Copy { text, stream, label } => {
            match copy_to_clipboard(&text) {
                Ok(method) => {
                    let chars = text.chars().count();
                    app.notice = Some(clipboard_notice(&stream, &label, chars, &method));
                    app.last_error = None;
                }
                Err(error) => app.last_error = Some(error),
            }
            None
        }
        Action::RestartSupervisor => {
            *client = None;
            match restart_supervisor(socket) {
                Ok(launch) => {
                    app.supervisor_owned_pid = launch.pid;
                    app.supervisor_log = launch.log;
                    app.mark_connected();
                    refresh_from_supervisor(app, client, socket);
                    app.notice = Some(match launch.pid {
                        Some(pid) => format!("supervisor restarted (pid {pid})"),
                        None => "supervisor restarted".to_owned(),
                    });
                    app.last_error = None;
                }
                Err(error) => app.last_error = Some(error),
            }
            None
        }
        Action::StopSupervisor => {
            *client = None;
            match stop_supervisor(socket) {
                Ok(()) => {
                    app.supervisor_owned_pid = None;
                    app.supervisor_panel = false;
                    app.supervisor_stopped = true;
                    app.mark_disconnected("supervisor stopped");
                    app.notice = None;
                }
                Err(error) => app.last_error = Some(error),
            }
            None
        }
    }
}

fn refresh_from_supervisor(app: &mut TuiApp, client: &mut Option<SocketClient>, socket: &Path) {
    perform_request(
        RequestTag::ListStreams,
        Json::object(vec![("command", Json::string("list_streams"))]),
        app,
        client,
        socket,
    );
    perform_request(
        RequestTag::ListPermissions,
        Json::object(vec![("command", Json::string("list_permissions"))]),
        app,
        client,
        socket,
    );
    perform_request(
        RequestTag::ListTasks,
        Json::object(vec![("command", Json::string("list_tasks"))]),
        app,
        client,
        socket,
    );
    if let Some(key) = app.selected_key() {
        let command =
            Json::object(vec![("command", Json::string("get_stream_log")), ("stream", Json::string(key.as_str()))]);
        perform_request(RequestTag::GetLog(key), command, app, client, socket);
    }
}

fn perform_request(tag: RequestTag, command: Json, app: &mut TuiApp, client: &mut Option<SocketClient>, socket: &Path) {
    match request_json(client, socket, command) {
        Ok(result) => {
            app.mark_connected();
            app.apply_response(tag, Ok(result));
        }
        Err(error) => {
            if is_disconnect(&error) {
                *client = None;
                app.mark_disconnected(error);
            } else {
                app.apply_response(tag, Err(error));
            }
        }
    }
}

fn request_json(client: &mut Option<SocketClient>, socket: &Path, command: Json) -> Result<Json, String> {
    if client.is_none() {
        *client = Some(SocketClient::connect(socket).map_err(|error| error.0)?);
    }
    let first = match client.as_mut() {
        Some(connection) => connection.request(command.clone()),
        None => return Err(format!("no connection to `{}`", socket.display())),
    };
    match first {
        Ok(result) => Ok(result),
        Err(first) => {
            *client = None;
            match SocketClient::connect(socket) {
                Ok(mut fresh) => match fresh.request(command) {
                    Ok(result) => {
                        *client = Some(fresh);
                        Ok(result)
                    }
                    Err(error) => Err(error.0),
                },
                Err(error) => Err(format!("{} ({})", error.0, first.0)),
            }
        }
    }
}

fn is_disconnect(error: &str) -> bool {
    error.contains("no supervisor is listening")
        || error.contains("cannot read from")
        || error.contains("closed the connection")
        || error.contains("cannot write to the supervisor")
}

fn event_thread(socket: PathBuf, tx: Sender<NetMsg>, stop: Arc<AtomicBool>) {
    while !stop.load(Ordering::Relaxed) {
        match SocketClient::connect(&socket) {
            Ok(mut client) => {
                if let Err(error) = client.subscribe() {
                    let _ = tx.send(NetMsg::Disconnected(error.0));
                    std::thread::sleep(Duration::from_millis(250));
                    continue;
                }
                let _ = tx.send(NetMsg::Connected);
                loop {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    match client.next_event() {
                        Ok(event) => {
                            if tx.send(NetMsg::Event(event)).is_err() {
                                return;
                            }
                        }
                        Err(error) => {
                            let _ = tx.send(NetMsg::Disconnected(error.0));
                            break;
                        }
                    }
                }
            }
            Err(error) => {
                let _ = tx.send(NetMsg::Disconnected(error.0));
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    use orch_core::{AgentUsage, PermissionRequest};
    use orch_supervisor::fake::{FakeBackend, FakeCall};
    use orch_supervisor::{ModelCatalog, SocketServer, Supervisor, WorkspaceConfig};
    use ratatui::backend::TestBackend;

    static NEXT: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(name: &str) -> Result<Self, Box<dyn std::error::Error>> {
            let unique = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("orch-tui-{name}-{}-{unique}", std::process::id()));
            std::fs::create_dir_all(&path)?;
            Ok(Self { path })
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn key(text: &str) -> Result<StreamKey, Box<dyn std::error::Error>> {
        Ok(StreamKey::new(text)?)
    }

    fn press(app: &mut TuiApp, code: KeyCode) -> Option<Action> {
        app.handle_key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn type_text(app: &mut TuiApp, text: &str) -> Option<Action> {
        for ch in text.chars() {
            let _ = press(app, KeyCode::Char(ch));
        }
        press(app, KeyCode::Enter)
    }

    fn snapshot(app: &TuiApp, width: u16, height: u16) -> Result<String, Box<dyn std::error::Error>> {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("test terminal starts");
        terminal.draw(|frame| app.render(frame)).expect("test frame draws");
        let buffer = terminal.backend().buffer();
        let mut text = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                if let Some(cell) = buffer.cell((x, y)) {
                    text.push_str(cell.symbol());
                }
            }
            text.push('\n');
        }
        Ok(text)
    }

    fn left_panel(snapshot: &str) -> String {
        snapshot
            .lines()
            .skip(1)
            .take_while(|line| line.starts_with('│') || line.starts_with('┌'))
            .map(|line| line.chars().take(32).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn wait_started(supervisor: &Supervisor, key: &StreamKey) -> Result<(), Box<dyn std::error::Error>> {
        for _ in 0..400 {
            if supervisor
                .recent_events(key, None)?
                .iter()
                .any(|logged| matches!(logged.event, AgentEvent::Started { .. }))
            {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Err(std::io::Error::other("timed out waiting for a stream to start").into())
    }

    fn drain_until(
        client: &mut SocketClient,
        app: &mut TuiApp,
        condition: impl Fn(&TuiApp) -> bool,
    ) -> Result<(), Box<dyn std::error::Error>> {
        if condition(app) {
            return Ok(());
        }
        for _ in 0..50 {
            let record = client.next_event()?;
            app.apply_event(&record);
            if condition(app) {
                return Ok(());
            }
        }
        Err(std::io::Error::other("timed out waiting for a pushed event").into())
    }

    #[test]
    fn a_driven_terminal_snapshot_follows_streams_prompts_permissions_and_models()
    -> Result<(), Box<dyn std::error::Error>> {
        for workdir in ["/tmp/dev", "/tmp/qa"] {
            std::fs::create_dir_all(workdir)?;
        }
        let temp = TempDir::new("drive")?;
        let supervisor = Arc::new(Supervisor::new()?);
        let (backend, control) = FakeBackend::new();
        control.set_catalog(ModelCatalog {
            providers: vec!["p".to_owned(), "q".to_owned()],
            models: vec![
                ModelChoice { provider: Some("p".to_owned()), model: "m1".to_owned() },
                ModelChoice { provider: Some("q".to_owned()), model: "m2".to_owned() },
            ],
        });
        supervisor.register_backend("fake", Box::new(backend))?;
        let workspace = WorkspaceConfig::parse(
            r#"{ "streams": [
                { "key": "dev", "workdir": "/tmp/dev", "label": "development", "backend": "fake", "model": { "provider": "p", "model": "m1" } },
                { "key": "qa", "workdir": "/tmp/qa", "backend": "fake", "model": { "provider": "q", "model": "m2" } }
            ] }"#,
        )?;
        supervisor.add_streams(&workspace)?;
        let dev = key("dev")?;
        let qa = key("qa")?;
        wait_started(&supervisor, &dev)?;
        wait_started(&supervisor, &qa)?;
        let server = SocketServer::start(temp.path().join("orch.sock"), Arc::clone(&supervisor))?;
        let mut request_client = Some(SocketClient::connect(server.path())?);
        let mut event_client = SocketClient::connect(server.path())?;
        event_client.subscribe()?;
        let mut app = TuiApp::new();
        refresh_from_supervisor(&mut app, &mut request_client, server.path());

        let first = snapshot(&app, 100, 30)?;
        assert!(first.contains("* Streams"), "the focused streams pane has a title marker: {first}");
        assert!(first.contains("dev (development)"), "stream card shows key and label: {first}");
        let left = left_panel(&first);
        assert!(
            left.contains("dev (development)") && left.contains("qa"),
            "both streams are listed on the left: {left}"
        );
        assert!(!left.contains("p/m1") && !left.contains("q/m2"), "left cards no longer repeat provider/model: {left}");
        assert!(
            first.contains("model p/m1") && first.contains("/tmp/dev"),
            "the bottom info line shows the selected stream's model and workdir: {first}"
        );
        assert!(first.contains("started: fake session for `dev`"), "selected stream transcript is loaded: {first}");

        // j/k select another stream and reload its log.
        let _ = press(&mut app, KeyCode::Char('j'));
        assert!(app.take_refresh());
        refresh_from_supervisor(&mut app, &mut request_client, server.path());
        assert_eq!(app.selected_key(), Some(qa.clone()));
        let second = snapshot(&app, 100, 30)?;
        assert!(second.contains("fake session for `qa`"), "selecting shows that stream's events: {second}");
        assert!(second.contains("model q/m2"), "the info line follows the selected stream's model: {second}");
        assert!(!left_panel(&second).contains("q/m2"), "the left card still hides the model: {second}");
        let _ = press(&mut app, KeyCode::Char('k'));
        let _ = app.take_refresh();
        refresh_from_supervisor(&mut app, &mut request_client, server.path());
        assert_eq!(app.selected_key(), Some(dev.clone()));

        // Prompt through the input line and watch the pushed events arrive.
        let _ = press(&mut app, KeyCode::Char('i'));
        let action = type_text(&mut app, "hello").ok_or("Enter sends a prompt action")?;
        assert!(matches!(action, Action::Request { tag: RequestTag::Prompt(_), .. }));
        let _ = dispatch_action(action, &mut app, &mut request_client, server.path());
        assert_eq!(control.calls(&dev).last(), Some(&FakeCall::Prompt("hello".to_owned())));
        assert!(control.emit(&dev, AgentEvent::Message { text: "hello from agent".to_owned() }));
        assert!(control.emit(&dev, AgentEvent::TurnEnded));
        drain_until(&mut event_client, &mut app, |app| {
            app.logs.get(&dev).is_some_and(|events| {
                events
                    .iter()
                    .any(|logged| matches!(&logged.event, AgentEvent::Message { text } if text == "hello from agent"))
            }) && app
                .logs
                .get(&dev)
                .is_some_and(|events| events.iter().any(|logged| logged.event == AgentEvent::TurnEnded))
        })?;
        let third = snapshot(&app, 100, 30)?;
        assert!(third.contains("hello"), "transcript shows the person's prompt: {third}");
        assert!(!third.contains("you:"), "the highlighted person block has no redundant you: prefix: {third}");
        assert!(third.contains("agent: hello from agent"), "transcript shows the message: {third}");

        // ! runs a terminal command through the supervisor/backend and shows its output.
        let _ = press(&mut app, KeyCode::Char('i'));
        let action = type_text(&mut app, "!echo hi").ok_or("! submits a terminal command")?;
        assert!(matches!(action, Action::Request { tag: RequestTag::RunCommand(_), .. }));
        let _ = dispatch_action(action, &mut app, &mut request_client, server.path());
        assert_eq!(
            control.calls(&dev).last(),
            Some(&FakeCall::RunCommand { command: "echo hi".to_owned(), exclude_from_context: true })
        );
        drain_until(&mut event_client, &mut app, |app| {
            app.logs.get(&dev).is_some_and(|events| {
                events
                    .iter()
                    .any(|logged| matches!(&logged.event, AgentEvent::Command { command, .. } if command == "echo hi"))
            })
        })?;
        assert!(control.emit(&dev, AgentEvent::CommandOutput { text: "hi".to_owned() }));
        assert!(control.emit(&dev, AgentEvent::CommandFinished { exit_code: Some(0), cancelled: false }));
        drain_until(&mut event_client, &mut app, |app| {
            app.logs.get(&dev).is_some_and(|events| {
                events
                    .iter()
                    .any(|logged| logged.event == AgentEvent::CommandFinished { exit_code: Some(0), cancelled: false })
            })
        })?;
        let command_snap = snapshot(&app, 100, 30)?;
        assert!(
            command_snap.contains("$ echo hi")
                && command_snap.contains("hi")
                && command_snap.contains("─")
                && command_snap.contains("— command finished —"),
            "transcript shows the terminal command, framed output and finish: {command_snap}"
        );

        // Usage updates the metrics line live (pi-style footer numbers).
        assert!(control.emit(
            &dev,
            AgentEvent::Usage(AgentUsage {
                input: 1_000,
                output: 2_000,
                cache_read: 9_000,
                cache_write: 0,
                total_tokens: 500_000,
                cost_micros: 389_000,
                context_window: Some(1_000_000),
                auto_compact: Some(true),
            })
        ));
        drain_until(&mut event_client, &mut app, |app| {
            app.streams.iter().any(|view| view.key == dev && view.usage.context_tokens == 500_000)
        })?;
        let metrics = snapshot(&app, 100, 30)?;
        assert!(
            metrics.contains("↑1.0k ↓2.0k R9.0k CH90.0% $0.389 50.0%/1.0M (auto)"),
            "metrics line shows tokens, cache, cost and context: {metrics}"
        );

        // An image event renders a highlighted path line and records a click hitbox.
        let image_path = "/tmp/orch-shot.png".to_owned();
        assert!(control.emit(&dev, AgentEvent::Image { path: image_path.clone() }));
        drain_until(&mut event_client, &mut app, |app| {
            app.logs.get(&dev).is_some_and(|events| {
                events.iter().any(|logged| logged.event == AgentEvent::Image { path: image_path.clone() })
            })
        })?;
        let image_snap = snapshot(&app, 100, 30)?;
        assert!(image_snap.contains("image: /tmp/orch-shot.png"), "image path line is shown: {image_snap}");
        let hit = app.image_hits.borrow().first().cloned().ok_or("image line has a click hitbox")?;
        assert_eq!(app.click_at(hit.0.x.saturating_add(1), hit.0.y).as_deref(), Some(image_path.as_str()));
        assert_eq!(app.click_at(0, 0), None, "non-image cells do not open anything");

        // A permission request lands in the inbox and one keypress answers it.
        assert!(control.emit(
            &dev,
            AgentEvent::Permission(PermissionRequest {
                id: "r1".to_owned(),
                title: "Run a command?".to_owned(),
                detail: "cargo test".to_owned(),
                options: vec!["Allow once".to_owned(), "Allow for stream".to_owned(), "Deny".to_owned()],
            })
        ));
        drain_until(&mut event_client, &mut app, |app| !app.permissions.is_empty())?;
        let inbox = snapshot(&app, 100, 30)?;
        assert!(inbox.contains("Permissions (1)") && inbox.contains("r1"), "inbox lists the request: {inbox}");
        assert!(
            inbox.contains("permission request(s) waiting") && inbox.contains("answer in the popup"),
            "waiting permission shows the answer instruction banner: {inbox}"
        );
        assert!(
            inbox.contains("! 1 perm")
                && inbox.contains("Permission Required")
                && inbox.contains("Run a command?")
                && inbox.contains("cargo test")
                && inbox.contains("[1] Allow once")
                && inbox.contains("[2] Allow for stream")
                && inbox.contains("[3] Deny"),
            "an open permission always shows the full popup regardless of focus: {inbox}"
        );
        let _ = press(&mut app, KeyCode::Tab);
        let _ = press(&mut app, KeyCode::Tab);
        assert_eq!(app.focus, Focus::Inbox);
        let focused_inbox = snapshot(&app, 100, 30)?;
        assert!(
            focused_inbox.contains("Permission Required")
                && focused_inbox.contains("Run a command?")
                && focused_inbox.contains("cargo test")
                && focused_inbox.contains("[1] Allow once")
                && focused_inbox.contains("[2] Allow for stream")
                && focused_inbox.contains("[3] Deny"),
            "the focused permission popup shows the full question, detail and numbered options: {focused_inbox}"
        );
        let action = press(&mut app, KeyCode::Char('a')).ok_or("a key answers allow once")?;
        assert!(matches!(action, Action::Request { tag: RequestTag::Answer { .. }, .. }));
        let _ = dispatch_action(action, &mut app, &mut request_client, server.path());
        assert_eq!(
            control.calls(&dev).last(),
            Some(&FakeCall::Answer(orch_core::PermissionAnswer {
                request_id: "r1".to_owned(),
                choice: "Allow once".to_owned(),
            }))
        );
        drain_until(&mut event_client, &mut app, |app| app.last_permission_answer.is_some())?;
        let after_answer = snapshot(&app, 100, 30)?;
        assert!(after_answer.contains("Permissions (0)"), "answering unblocks the inbox: {after_answer}");
        assert!(
            after_answer.contains("no open permission requests")
                && after_answer.contains("last answered: dev r1 — Allow once (by owner)"),
            "the inbox shows who answered: {after_answer}"
        );
        assert!(
            after_answer.contains("owner: permission r1 answered: Allow once"),
            "the transcript shows who answered: {after_answer}"
        );
        let _ = press(&mut app, KeyCode::Tab);
        assert_eq!(app.focus, Focus::Streams);

        // Model picker calls set_model and the card shows the switched model.
        let action = press(&mut app, KeyCode::Char('m')).ok_or("m asks for the models")?;
        let _ = dispatch_action(action, &mut app, &mut request_client, server.path());
        assert_eq!(app.mode, Mode::ModelPicker);
        let picker = snapshot(&app, 100, 30)?;
        assert!(
            picker.contains("Models for `dev`") && picker.contains("p/m1") && picker.contains("q/m2"),
            "picker shows catalog: {picker}"
        );
        let _ = press(&mut app, KeyCode::Down);
        let action = press(&mut app, KeyCode::Enter).ok_or("Enter switches the model")?;
        assert!(matches!(action, Action::Request { tag: RequestTag::SetModel, .. }));
        let _ = dispatch_action(action, &mut app, &mut request_client, server.path());
        assert_eq!(
            supervisor.stream(&dev)?.model,
            ModelChoice { provider: Some("q".to_owned()), model: "m2".to_owned() }
        );
        drain_until(&mut event_client, &mut app, |app| {
            app.streams.iter().any(|view| view.key == dev && view.model.model == "m2")
        })?;
        let switched = snapshot(&app, 100, 30)?;
        assert!(switched.contains("q/m2"), "the card shows the switched model: {switched}");

        // Thinking level picker calls set_thinking_level and the card shows the level.
        assert!(press(&mut app, KeyCode::Char('t')).is_none());
        assert_eq!(app.mode, Mode::ThinkingPicker);
        let level_picker = snapshot(&app, 100, 30)?;
        assert!(
            level_picker.contains("Thinking level for `dev`")
                && level_picker.contains("off")
                && level_picker.contains("high"),
            "thinking picker shows levels: {level_picker}"
        );
        for _ in 0..4 {
            let _ = press(&mut app, KeyCode::Down);
        }
        let action = press(&mut app, KeyCode::Enter).ok_or("Enter sets the thinking level")?;
        assert!(matches!(
            action,
            Action::Request { tag: RequestTag::SetThinkingLevel { level: ref picked, .. }, .. } if picked == "high"
        ));
        let _ = dispatch_action(action, &mut app, &mut request_client, server.path());
        assert_eq!(supervisor.stream(&dev)?.thinking_level.as_deref(), Some("high"));
        assert_eq!(control.calls(&dev).last(), Some(&FakeCall::SetThinkingLevel("high".to_owned())));
        assert!(control.emit(&dev, AgentEvent::ThinkingLevelChanged { level: "high".to_owned() }));
        drain_until(&mut event_client, &mut app, |app| {
            app.logs.get(&dev).is_some_and(|events| {
                events.iter().any(
                    |logged| matches!(&logged.event, AgentEvent::ThinkingLevelChanged { level } if level == "high"),
                )
            })
        })?;
        let leveled = snapshot(&app, 100, 30)?;
        assert!(leveled.contains("thinking high"), "the card and info line show the level: {leveled}");
        assert!(leveled.contains("thinking level: high"), "the transcript logs the thinking level change: {leveled}");

        // Tab moves focus and the focused pane border/title marker follows it.
        let _ = press(&mut app, KeyCode::Tab);
        assert_eq!(app.focus, Focus::Log);
        let log_focus = snapshot(&app, 100, 30)?;
        assert!(log_focus.contains("* Stream `dev`"), "the focused transcript title is marked: {log_focus}");
        assert!(!log_focus.contains("* Streams"), "the streams pane is unfocused: {log_focus}");
        if let Some(events) = app.logs.get_mut(&dev) {
            for index in 0..40 {
                events.push(LoggedEvent {
                    seq: 10_000 + index,
                    event: AgentEvent::Message { text: format!("scroll filler {index}") },
                });
            }
        }
        let _ = snapshot(&app, 100, 18)?;
        let _ = press(&mut app, KeyCode::Char('k'));
        assert!(app.scroll > 0, "k scrolls back through the log");
        let _ = press(&mut app, KeyCode::Char('j'));
        let _ = press(&mut app, KeyCode::Tab);
        assert_eq!(app.focus, Focus::Inbox);
        let inbox_focus = snapshot(&app, 100, 30)?;
        assert!(inbox_focus.contains("* Permissions (0)"), "the focused inbox title is marked: {inbox_focus}");
        let _ = press(&mut app, KeyCode::Tab);
        assert_eq!(app.focus, Focus::Streams);

        // Reconnect banner appears and clears.
        app.mark_disconnected("no supervisor is listening");
        let banner = snapshot(&app, 100, 30)?;
        assert!(banner.contains("supervisor unavailable"), "reconnect banner is visible: {banner}");
        app.mark_connected();
        let cleared = snapshot(&app, 100, 30)?;
        assert!(!cleared.contains("supervisor unavailable"), "reconnect banner clears: {cleared}");

        // Closing and reopening the console loses nothing: the supervisor still has the board and log.
        drop(app);
        let mut reopened = TuiApp::new();
        refresh_from_supervisor(&mut reopened, &mut request_client, server.path());
        assert_eq!(reopened.streams.len(), 2);
        assert_eq!(reopened.streams.get(1).map(|view| view.label.clone()), Some(None));
        assert_eq!(
            reopened.streams.first().map(|view| view.model.clone()),
            Some(ModelChoice { provider: Some("q".to_owned()), model: "m2".to_owned() })
        );
        let again = snapshot(&reopened, 100, 30)?;
        assert!(
            again.contains("q/m2") && again.contains("hello from agent"),
            "reopened console shows model and log: {again}"
        );
        Ok(())
    }
    #[test]
    fn styles_distinguish_statuses_events_and_permission_shortcuts() {
        assert_eq!(Palette::truecolor().status_color(Status::Idle), COLOR_IDLE);
        assert_eq!(Palette::truecolor().status_color(Status::Idle), Color::Rgb(95, 235, 140));
        assert_eq!(Palette::truecolor().status_color(Status::Working), COLOR_WORKING);
        assert_eq!(Palette::truecolor().status_color(Status::WaitingForPermission), COLOR_WAITING);
        assert_eq!(Palette::truecolor().status_color(Status::Crashed), COLOR_CRASHED);
        assert_eq!(Palette::truecolor().status_color(Status::Resuming), COLOR_RESUMING);
        assert_eq!(Palette::truecolor().status_color(Status::Sleeping), COLOR_SLEEPING);
        for color in [COLOR_IDLE, COLOR_WORKING, COLOR_WAITING, COLOR_CRASHED, COLOR_RESUMING, COLOR_SLEEPING] {
            assert!(matches!(color, Color::Rgb(..)), "status colors are explicit RGB, not the theme palette");
        }
        assert_eq!(pane_title(true, "Streams"), "* Streams");
        assert_eq!(pane_title(false, "Streams"), "Streams");
        assert_eq!(Palette::truecolor().pane_border_style(true).fg, Some(COLOR_FOCUS_BORDER));
        assert_eq!(Palette::truecolor().pane_border_style(false).fg, Some(COLOR_UNFOCUSED_BORDER));
        let prefix_fg = |line: &Line| line.spans.first().and_then(|span| span.style.fg);
        let prefix_text = |line: &Line| line.spans.first().map(|span| span.content.as_ref().to_owned());
        let call = Palette::truecolor()
            .event_lines(&AgentEvent::ToolCall { name: "read".to_owned(), summary: "a.rs".to_owned() }, false);
        assert_eq!(prefix_fg(call.first().expect("call line")), Some(COLOR_TOOL_CALL));
        assert_eq!(prefix_text(call.first().expect("call line")).as_deref(), Some("🔧 read: "));
        let failed_result = Palette::truecolor().event_lines(
            &AgentEvent::ToolResult { name: "bash".to_owned(), ok: false, summary: "denied".to_owned() },
            false,
        );
        assert_eq!(prefix_fg(failed_result.first().expect("failed line")), Some(COLOR_TOOL_ERR));
        assert_eq!(prefix_text(failed_result.first().expect("failed line")).as_deref(), Some("🔧 bash error: "));
        let ok_result = Palette::truecolor().event_lines(
            &AgentEvent::ToolResult { name: "bash".to_owned(), ok: true, summary: "done".to_owned() },
            false,
        );
        assert_eq!(prefix_fg(ok_result.first().expect("ok line")), Some(COLOR_TOOL_OK));
        assert_eq!(prefix_text(ok_result.first().expect("ok line")).as_deref(), Some("🔧 bash ok: "));
        let message = Palette::truecolor().event_lines(&AgentEvent::Message { text: "hello".to_owned() }, false);
        assert_eq!(prefix_fg(message.first().expect("message line")), Some(COLOR_AGENT));
        assert_eq!(prefix_text(message.first().expect("message line")).as_deref(), Some("agent: "));
        let chief_message = Palette::truecolor().event_lines(&AgentEvent::Message { text: "hello".to_owned() }, true);
        let chief_line = chief_message.first().expect("chief message line");
        assert_eq!(prefix_text(chief_line).as_deref(), Some("🤖 "));
        assert!(
            chief_line
                .spans
                .iter()
                .all(|span| span.style.bg == Some(COLOR_CHIEF_BG) && span.style.add_modifier.contains(Modifier::BOLD)),
            "the chief's message carries its own highlight background and bold weight"
        );
        assert_eq!(chief_line.spans.get(1).and_then(|span| span.style.fg), Some(COLOR_TEXT));
        assert_eq!(
            Palette::system()
                .event_lines(&AgentEvent::Message { text: "hello".to_owned() }, true)
                .first()
                .and_then(|line| line.spans.first())
                .and_then(|span| span.style.bg),
            Some(Color::DarkGray)
        );
        let prompt = Palette::truecolor()
            .event_lines(&AgentEvent::Prompt { sent_by: "person".to_owned(), text: "do it".to_owned() }, false);
        let prompt_line = prompt.first().expect("prompt line");
        assert_eq!(prefix_text(prompt_line).as_deref(), Some("do it"));
        assert_eq!(prefix_fg(prompt_line), Some(COLOR_TEXT));
        assert!(
            prompt_line
                .spans
                .iter()
                .all(|span| span.style.bg == Some(COLOR_USER_BG) && span.style.add_modifier.contains(Modifier::BOLD)),
            "the person's prompt carries the highlight background and bold weight"
        );
        assert_eq!(
            Palette::system()
                .event_lines(&AgentEvent::Prompt { sent_by: "person".to_owned(), text: "do it".to_owned() }, false,)
                .first()
                .and_then(|line| line.spans.first())
                .and_then(|span| span.style.bg),
            Some(Color::DarkGray)
        );
        let chief_prompt = Palette::truecolor()
            .event_lines(&AgentEvent::Prompt { sent_by: "chief".to_owned(), text: "check".to_owned() }, false);
        assert_eq!(prefix_text(chief_prompt.first().expect("chief prompt line")).as_deref(), Some("chief: "));
        let started =
            Palette::truecolor().event_lines(&AgentEvent::Started { detail: "pi rpc pid 1".to_owned() }, false);
        let started_line = started.first().expect("started line");
        assert_eq!(prefix_fg(started_line), Some(COLOR_STARTED));
        assert_eq!(prefix_text(started_line).as_deref(), Some("started: "));
        assert_eq!(started_line.spans.get(1).and_then(|span| span.style.fg), Some(COLOR_STARTED));
        let permission = Palette::truecolor().event_lines(
            &AgentEvent::Permission(PermissionRequest {
                id: "r1".to_owned(),
                title: "Run?".to_owned(),
                detail: "ls".to_owned(),
                options: vec!["Yes".to_owned()],
            }),
            false,
        );
        assert_eq!(prefix_fg(permission.first().expect("permission line")), Some(COLOR_PERMISSION));
        assert!(option_matches('a', "Yes"));
        assert!(option_matches('f', "Yes, allow bash \"x\" for this session"));
        assert!(option_matches('d', "No"));
        assert!(!option_matches('f', "No, provide reason"));

        let system = Palette::system();
        assert_eq!(system.status_color(Status::Idle), Color::Green);
        assert_eq!(system.status_color(Status::Working), Color::Yellow);
        assert_eq!(system.status_color(Status::WaitingForPermission), Color::Red);
        assert_eq!(system.status_color(Status::Sleeping), Color::DarkGray);
        assert_eq!(system.tool_call, Color::Cyan);
        assert_eq!(system.tool_ok, Color::Yellow);
        assert_eq!(system.tool_err, Color::Red);
        assert_eq!(system.started, Color::Blue);
        assert_eq!(system.text, Color::White);
        assert_ne!(TuiApp::with_system_colors(true).palette.tool_call, COLOR_TOOL_CALL);
        assert_eq!(TuiApp::with_system_colors(false).palette.tool_call, COLOR_TOOL_CALL);
    }
    #[test]
    fn usage_metrics_format_like_the_pi_footer() {
        assert_eq!(format_tokens(950), "950");
        assert_eq!(format_tokens(1_000), "1.0k");
        assert_eq!(format_tokens(9_000), "9.0k");
        assert_eq!(format_tokens(268_000), "268k");
        assert_eq!(format_tokens(1_000_000), "1.0M");
        assert_eq!(format_tokens(71_000_000), "71M");
        let usage = UsageSummary {
            input: 268_000,
            output: 305_000,
            cache_read: 71_000_000,
            cache_write: 0,
            cost_micros: 435_000,
            context_tokens: 559_000,
            context_window: Some(1_000_000),
            auto_compact: true,
            cache_hit_tenths: Some(1000),
        };
        assert_eq!(format_usage_summary(&usage), "↑268k ↓305k R71M CH100.0% $0.435 55.9%/1.0M (auto)");
        assert_eq!(format_usage_summary(&UsageSummary::default()), "tokens: no usage yet");
    }
    #[test]
    fn a_notice_shows_in_the_banner_until_escape() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        app.apply_event(&Json::object(vec![
            ("kind", Json::string("notice")),
            ("from", Json::string("chief-agent")),
            ("message", Json::string("stream core has no tasks")),
        ]));
        let snap = snapshot(&app, 100, 20)?;
        assert!(snap.contains("NOTICE from chief-agent: stream core has no tasks"), "notice is visible: {snap}");
        let _ = press(&mut app, KeyCode::Esc);
        let cleared = snapshot(&app, 100, 20)?;
        assert!(!cleared.contains("NOTICE from"), "escape clears the notice: {cleared}");
        Ok(())
    }
    #[test]
    fn a_session_reset_event_clears_the_transcript_and_usage() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        let dev = key("dev")?;
        app.logs.insert(
            dev.clone(),
            vec![LoggedEvent { seq: 1, event: AgentEvent::Message { text: "old context".to_owned() } }],
        );
        assert!(app.logs.get(&dev).map(Vec::len).unwrap_or(0) > 0, "old event is in the transcript");
        app.apply_event(&Json::object(vec![("kind", Json::string("session_reset")), ("stream", Json::string("dev"))]));
        assert_eq!(app.logs.get(&dev).map(Vec::len), Some(0), "session reset clears the transcript");
        Ok(())
    }
    #[test]
    fn the_chief_stream_is_separated_by_a_divider_line() -> Result<(), Box<dyn std::error::Error>> {
        let view = |name: &str| StreamView {
            key: StreamKey::new(name).expect("valid key"),
            workdir: PathBuf::from("/tmp/work"),
            label: None,
            group: None,
            backend: "fake".to_owned(),
            model: ModelChoice { provider: Some("p".to_owned()), model: "m".to_owned() },
            status: Status::Idle,
            exit_code: None,
            pending_prompts: 0,
            open_permissions: Vec::new(),
            usage: UsageSummary::default(),
            thinking_level: None,
            resources: None,
            reasoning: None,
            reasoning_finished: false,
        };
        let mut app = TuiApp::new();
        let mut chief = view("chief");
        chief.label = Some("chief agent".to_owned());
        chief.thinking_level = Some("high".to_owned());
        app.streams = vec![view("dev"), chief];
        let snap = snapshot(&app, 60, 20)?;
        let lines: Vec<&str> = snap.lines().collect();
        let chief_row = lines.iter().position(|line| line.contains("chief ·")).ok_or("chief row")?;
        let divider_row = lines.get(chief_row.saturating_sub(1)).ok_or("divider row")?;
        assert!(divider_row.contains("────"), "a horizontal divider sits above chief: {snap}");
        let chief_line = lines.get(chief_row).ok_or("chief row line")?;
        let icon_at = chief_line.find(CHIEF_ICON).ok_or("chief icon")?;
        let name_at = chief_line.find("chief").ok_or("chief name")?;
        assert!(icon_at < name_at, "the robot icon sits to the left of the chief label: {snap}");
        assert!(!chief_line.contains("(chief agent)"), "the chief row hides its label: {snap}");
        assert!(!snap.contains("thinking high"), "the chief row has no detail line: {snap}");
        assert!(
            lines.iter().filter(|line| line.contains("dev ·")).all(|line| !line.contains(CHIEF_ICON)),
            "ordinary streams do not get the robot icon: {snap}"
        );
        Ok(())
    }
    #[test]
    fn working_streams_animate_a_spinner_like_pi() -> Result<(), Box<dyn std::error::Error>> {
        let view = |name: &str, status: Status| StreamView {
            key: StreamKey::new(name).expect("valid key"),
            workdir: PathBuf::from(format!("/tmp/{name}")),
            label: None,
            group: None,
            backend: "fake".to_owned(),
            model: ModelChoice { provider: Some("p".to_owned()), model: "m".to_owned() },
            status,
            exit_code: None,
            pending_prompts: 0,
            open_permissions: Vec::new(),
            usage: UsageSummary::default(),
            thinking_level: None,
            resources: None,
            reasoning: None,
            reasoning_finished: false,
        };
        let mut app = TuiApp::new();
        app.streams = vec![view("dev", Status::Working), view("quiet", Status::Idle)];
        let frame0 = SPINNER_FRAMES.first().copied().unwrap_or("⠋");
        let frame1 = SPINNER_FRAMES.get(1).copied().unwrap_or("");
        let first = snapshot(&app, 80, 20)?;
        assert!(first.contains(&format!("dev · {frame0} working")), "working row shows the spinner: {first}");
        assert!(
            first.lines().any(|line| line.contains(&format!("stream dev · {frame0} working"))),
            "selected info line shows the spinner: {first}"
        );
        assert!(first.contains("quiet · idle"), "idle row keeps plain status: {first}");
        let spinning_lines =
            first.lines().filter(|line| SPINNER_FRAMES.iter().any(|frame| line.contains(frame))).count();
        assert_eq!(spinning_lines, 2, "only the working stream card and info line spin: {first}");
        app.advance_spinner();
        let second = snapshot(&app, 80, 20)?;
        assert!(second.contains(&format!("dev · {frame1} working")), "the next animation frame is shown: {second}");
        assert!(
            second.lines().any(|line| line.contains(&format!("stream dev · {frame1} working"))),
            "the info line advances too: {second}"
        );
        for _ in 0..SPINNER_FRAMES.len().saturating_sub(1) {
            app.advance_spinner();
        }
        let wrapped = snapshot(&app, 80, 20)?;
        assert!(wrapped.contains(&format!("dev · {frame0} working")), "spinner frames wrap around: {wrapped}");
        Ok(())
    }
    #[test]
    fn chief_row_stays_pinned_bottom_and_other_streams_scroll_with_space_jump() -> Result<(), Box<dyn std::error::Error>>
    {
        let view = |name: &str| StreamView {
            key: StreamKey::new(name).expect("valid key"),
            workdir: PathBuf::from(format!("/tmp/{name}")),
            label: None,
            group: None,
            backend: "fake".to_owned(),
            model: ModelChoice { provider: Some("p".to_owned()), model: "m".to_owned() },
            status: Status::Idle,
            exit_code: None,
            pending_prompts: 0,
            open_permissions: Vec::new(),
            usage: UsageSummary::default(),
            thinking_level: None,
            resources: None,
            reasoning: None,
            reasoning_finished: false,
        };
        let mut app = TuiApp::new();
        let mut streams: Vec<StreamView> = (0..12).map(|index| view(&format!("s{index:02}"))).collect();
        streams.insert(2, view("chief"));
        app.streams = streams;
        let snap = snapshot(&app, 80, 24)?;
        let left = left_panel(&snap);
        assert!(left.contains("> s00"), "the first stream is selected: {left}");
        assert!(left.contains("chief ·"), "the chief row is visible: {left}");
        assert!(!left.contains("s11"), "later streams are off the view until scrolled: {left}");
        let lines: Vec<&str> = left.lines().collect();
        let chief_row = lines.iter().position(|line| line.contains("chief ·")).ok_or("chief row")?;
        assert!(
            lines.get(chief_row.wrapping_sub(1)).is_some_and(|line| line.contains("────")),
            "a divider sits above the pinned chief row: {left}"
        );
        assert_eq!(
            chief_row.saturating_add(1),
            lines.len(),
            "the single-line chief row is the last thing in the pane: {left}"
        );

        for _ in 0..8 {
            let _ = press(&mut app, KeyCode::Char('j'));
        }
        let _ = app.take_refresh();
        assert_eq!(app.selected_key().map(|key| key.as_str().to_owned()), Some("s08".to_owned()));
        let scrolled = snapshot(&app, 80, 24)?;
        let left = left_panel(&scrolled);
        assert!(left.contains("> s08"), "moving down scrolls the selected stream into view: {left}");
        assert!(left.contains("chief ·"), "the chief row stays pinned while others scroll: {left}");
        assert!(!left.contains("s00"), "early streams scroll out of the list: {left}");

        let action = press(&mut app, KeyCode::Char(' '));
        assert!(action.is_none(), "Space only selects the stream");
        assert_eq!(app.selected_key().map(|key| key.as_str().to_owned()), Some("chief".to_owned()));
        assert!(app.take_refresh(), "jumping to the chief reloads its transcript");
        let jumped = snapshot(&app, 80, 24)?;
        let left = left_panel(&jumped);
        assert!(
            left.contains("> 🤖") && left.lines().any(|line| line.contains("> ") && line.contains("chief ·")),
            "the chief row is selected after Space: {left}"
        );
        assert!(
            jumped.lines().any(|line| {
                let Some(icon_at) = line.find(CHIEF_ICON) else { return false };
                let Some(title_at) = line.find("Stream `chief`") else { return false };
                icon_at < title_at
            }),
            "the chief transcript title puts the robot icon left of its caption: {jumped}"
        );
        let _ = app.take_refresh();
        let _ = press(&mut app, KeyCode::Char(' '));
        assert_eq!(
            app.selected_key().map(|key| key.as_str().to_owned()),
            Some("s08".to_owned()),
            "Space again returns to the stream selected before the chief"
        );
        assert!(app.take_refresh(), "returning from the chief reloads the stream's transcript");
        let _ = press(&mut app, KeyCode::Char(' '));
        assert_eq!(app.selected_key().map(|key| key.as_str().to_owned()), Some("chief".to_owned()));
        let _ = press(&mut app, KeyCode::Char('k'));
        assert_eq!(
            app.selected_key().map(|key| key.as_str().to_owned()),
            Some("s11".to_owned()),
            "moving up from the pinned chief goes to the last other stream"
        );

        let mut solo = TuiApp::new();
        solo.streams = vec![view("solo")];
        let _ = press(&mut solo, KeyCode::Char(' '));
        assert!(
            solo.last_error.as_deref().is_some_and(|error| error.contains("chief")),
            "Space without a chief stream says so"
        );
        Ok(())
    }

    #[test]
    fn assistant_is_pinned_above_the_chief_with_a_brain_icon_and_space_skips_it()
    -> Result<(), Box<dyn std::error::Error>> {
        let view = |name: &str| StreamView {
            key: StreamKey::new(name).expect("valid key"),
            workdir: PathBuf::from(format!("/tmp/{name}")),
            label: None,
            group: None,
            backend: "fake".to_owned(),
            model: ModelChoice { provider: Some("p".to_owned()), model: "m".to_owned() },
            status: Status::Idle,
            exit_code: None,
            pending_prompts: 0,
            open_permissions: Vec::new(),
            usage: UsageSummary::default(),
            thinking_level: None,
            resources: None,
            reasoning: None,
            reasoning_finished: false,
        };
        let mut app = TuiApp::new();
        app.streams = vec![view("dev"), view("assistant"), view("chief")];
        let snap = snapshot(&app, 80, 24)?;
        let left = left_panel(&snap);
        let lines: Vec<&str> = left.lines().collect();
        let dev_row = lines.iter().position(|line| line.contains("dev ·")).ok_or("dev row")?;
        let assistant_row = lines.iter().position(|line| line.contains("assistant ·")).ok_or("assistant row")?;
        let chief_row = lines.iter().position(|line| line.contains("chief ·")).ok_or("chief row")?;
        let divider_row = lines
            .iter()
            .enumerate()
            .skip(dev_row.saturating_add(1))
            .find(|(_, line)| line.contains("────"))
            .map(|(index, _)| index)
            .ok_or("divider row")?;
        assert!(dev_row < divider_row && divider_row < assistant_row, "the divider sits above the pinned pair: {left}");
        assert!(assistant_row < chief_row, "the assistant sits above the chief: {left}");
        let assistant_line = lines.get(assistant_row).ok_or("assistant line")?;
        let brain_at = assistant_line.find(ASSISTANT_ICON).ok_or("brain icon")?;
        let name_at = assistant_line.find("assistant").ok_or("assistant name")?;
        assert!(brain_at < name_at, "the brain icon sits left of the assistant name: {left}");

        let action = press(&mut app, KeyCode::Char(' '));
        assert!(action.is_none(), "Space only selects the stream");
        assert_eq!(
            app.selected_key().map(|key| key.as_str().to_owned()),
            Some("chief".to_owned()),
            "Space jumps to the chief, never to the assistant"
        );
        let chief_snap = snapshot(&app, 80, 24)?;
        assert!(
            chief_snap.lines().any(|line| { line.contains(CHIEF_ICON) && line.contains("Stream `chief`") }),
            "the chief transcript title keeps the robot icon: {chief_snap}"
        );
        let _ = app.take_refresh();
        let _ = press(&mut app, KeyCode::Char(' '));
        assert_eq!(
            app.selected_key().map(|key| key.as_str().to_owned()),
            Some("dev".to_owned()),
            "Space returns to the last ordinary stream"
        );

        let _ = press(&mut app, KeyCode::Char('j'));
        assert_eq!(
            app.selected_key().map(|key| key.as_str().to_owned()),
            Some("assistant".to_owned()),
            "the assistant remains selectable by normal navigation"
        );
        let assistant_snap = snapshot(&app, 80, 24)?;
        assert!(
            assistant_snap.lines().any(|line| { line.contains(ASSISTANT_ICON) && line.contains("Stream `assistant`") }),
            "the assistant transcript title shows the brain icon: {assistant_snap}"
        );
        let _ = app.take_refresh();
        let _ = press(&mut app, KeyCode::Char(' '));
        assert_eq!(app.selected_key().map(|key| key.as_str().to_owned()), Some("chief".to_owned()));
        let _ = app.take_refresh();
        let _ = press(&mut app, KeyCode::Char(' '));
        assert_eq!(
            app.selected_key().map(|key| key.as_str().to_owned()),
            Some("dev".to_owned()),
            "Space from the assistant returns to the last ordinary stream, not the assistant"
        );
        Ok(())
    }

    #[test]
    fn exclamation_routes_terminal_commands_and_marks_bash_mode() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        let dev = key("dev")?;
        app.streams = vec![StreamView {
            key: dev,
            workdir: PathBuf::from("/tmp/dev"),
            label: None,
            group: None,
            backend: "fake".to_owned(),
            model: ModelChoice { provider: Some("p".to_owned()), model: "m".to_owned() },
            status: Status::Idle,
            exit_code: None,
            pending_prompts: 0,
            open_permissions: Vec::new(),
            usage: UsageSummary::default(),
            thinking_level: None,
            resources: None,
            reasoning: None,
            reasoning_finished: false,
        }];
        let _ = press(&mut app, KeyCode::Char('i'));
        app.input.insert_text("!ls -la");
        let bash_mode = snapshot(&app, 120, 20)?;
        assert!(bash_mode.contains("terminal command"), "leading ! names bash mode: {bash_mode}");
        assert!(
            bash_mode.contains("output stays local, never sent to the agent"),
            "bash hint says the command stays out of the agent context: {bash_mode}"
        );
        let action = press(&mut app, KeyCode::Enter).ok_or("! sends run_command")?;
        match action {
            Action::Request { tag: RequestTag::RunCommand(_), command } => {
                assert_eq!(command.get("command").and_then(Json::as_str), Some("run_command"));
                assert_eq!(command.get("stream").and_then(Json::as_str), Some("dev"));
                assert_eq!(command.get("text").and_then(Json::as_str), Some("ls -la"));
                assert_eq!(
                    command.get("exclude_from_context").and_then(Json::as_bool),
                    Some(true),
                    "a person's terminal command never enters the agent context"
                );
            }
            other => return Err(format!("expected a run_command request, got {other:?}").into()),
        }
        let _ = press(&mut app, KeyCode::Char('i'));
        let action = type_text(&mut app, "!!pwd").ok_or("!! sends run_command")?;
        match action {
            Action::Request { tag: RequestTag::RunCommand(_), command } => {
                assert_eq!(command.get("text").and_then(Json::as_str), Some("pwd"));
                assert_eq!(command.get("exclude_from_context").and_then(Json::as_bool), Some(true));
            }
            other => return Err(format!("expected a run_command request, got {other:?}").into()),
        }
        let _ = press(&mut app, KeyCode::Char('i'));
        assert!(type_text(&mut app, "!").is_none(), "an empty terminal command is not sent");
        assert!(app.last_error.as_deref().is_some_and(|error| error.contains("terminal command after `!` is empty")));
        Ok(())
    }

    #[test]
    fn slash_menu_filters_completes_and_runs_builtin_commands() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        let dev = key("dev")?;
        app.streams = vec![StreamView {
            key: dev,
            workdir: PathBuf::from("/tmp/dev"),
            label: None,
            group: None,
            backend: "fake".to_owned(),
            model: ModelChoice { provider: Some("p".to_owned()), model: "m".to_owned() },
            status: Status::Idle,
            exit_code: None,
            pending_prompts: 0,
            open_permissions: Vec::new(),
            usage: UsageSummary::default(),
            thinking_level: None,
            resources: None,
            reasoning: None,
            reasoning_finished: false,
        }];
        let _ = press(&mut app, KeyCode::Char('i'));
        let _ = press(&mut app, KeyCode::Char('/'));
        assert_eq!(app.visible_slash_matches().len(), SLASH_COMMANDS.len());
        let menu = snapshot(&app, 120, 24)?;
        assert!(menu.contains("/model [provider/model]"), "slash menu lists commands: {menu}");
        assert!(menu.contains("Choose a model"), "slash menu shows descriptions: {menu}");
        assert!(menu.contains("Tab complete · Enter run"), "slash menu hints its keys: {menu}");
        assert!(menu.contains("Assign the selected stream to a group"), "slash menu lists /group: {menu}");
        let _ = press(&mut app, KeyCode::Tab);
        assert_eq!(app.input.text(), "/model ", "Tab completes the selected command with a space");
        assert_eq!(app.mode, Mode::Input);
        app.input.clear();
        let _ = press(&mut app, KeyCode::Char('/'));
        for ch in "mod".chars() {
            let _ = press(&mut app, KeyCode::Char(ch));
        }
        assert_eq!(app.visible_slash_matches().len(), 1);
        let action = press(&mut app, KeyCode::Enter).ok_or("/model opens the model picker")?;
        match action {
            Action::Request { tag: RequestTag::ListModels(_), command } => {
                assert_eq!(command.get("command").and_then(Json::as_str), Some("list_models"));
            }
            other => return Err(format!("expected a list_models request, got {other:?}").into()),
        }
        let _ = press(&mut app, KeyCode::Char('i'));
        app.input.insert_text("/model p/m2");
        let action = press(&mut app, KeyCode::Enter).ok_or("/model provider/model switches")?;
        match action {
            Action::Request { tag: RequestTag::SetModel, command } => {
                assert_eq!(command.get("model").and_then(Json::as_str), Some("m2"));
                assert_eq!(command.get("provider").and_then(Json::as_str), Some("p"));
            }
            other => return Err(format!("expected a set_model request, got {other:?}").into()),
        }
        let _ = press(&mut app, KeyCode::Char('i'));
        app.input.insert_text("/thinking high");
        let action = press(&mut app, KeyCode::Enter).ok_or("/thinking <level> sets the level")?;
        match action {
            Action::Request { tag: RequestTag::SetThinkingLevel { key, level }, command } => {
                assert_eq!(key.as_str(), "dev");
                assert_eq!(level, "high");
                assert_eq!(command.get("command").and_then(Json::as_str), Some("set_thinking_level"));
                assert_eq!(command.get("stream").and_then(Json::as_str), Some("dev"));
                assert_eq!(command.get("level").and_then(Json::as_str), Some("high"));
            }
            other => return Err(format!("expected a set_thinking_level request, got {other:?}").into()),
        }
        let _ = press(&mut app, KeyCode::Char('i'));
        let _ = press(&mut app, KeyCode::Char('/'));
        let _ = press(&mut app, KeyCode::Down);
        assert_eq!(app.autocomplete_cursor, 1);
        let _ = press(&mut app, KeyCode::Up);
        assert_eq!(app.autocomplete_cursor, 0);
        let _ = press(&mut app, KeyCode::Esc);
        assert_eq!(app.mode, Mode::Input, "Esc closes the menu before leaving the input");
        assert!(app.visible_slash_matches().is_empty());
        let _ = press(&mut app, KeyCode::Esc);
        assert_eq!(app.mode, Mode::Normal);
        app.input.clear();
        let _ = press(&mut app, KeyCode::Char('i'));
        app.input.insert_text("/help");
        assert!(press(&mut app, KeyCode::Enter).is_none());
        assert!(app.help_overlay, "/help opens the keyboard help overlay");
        assert_eq!(app.mode, Mode::Normal, "/help leaves the input mode");
        let _ = press(&mut app, KeyCode::Esc);
        assert!(!app.help_overlay, "Esc closes the help overlay");
        let _ = press(&mut app, KeyCode::Char('i'));
        app.input.insert_text("/select");
        assert!(press(&mut app, KeyCode::Enter).is_none());
        assert!(app.select_mode, "/select enters select mode");
        let _ = press(&mut app, KeyCode::Esc);
        assert!(!app.select_mode, "Esc leaves select mode before normal input resumes");
        let _ = press(&mut app, KeyCode::Char('i'));
        app.input.insert_text("/quit");
        assert_eq!(press(&mut app, KeyCode::Enter), Some(Action::Quit));
        let _ = press(&mut app, KeyCode::Char('i'));
        app.input.insert_text("/nope");
        let action = press(&mut app, KeyCode::Enter).ok_or("unknown slash text goes to the agent")?;
        match action {
            Action::Request { tag: RequestTag::Prompt(_), command } => {
                assert_eq!(command.get("text").and_then(Json::as_str), Some("/nope"));
            }
            other => return Err(format!("expected a prompt request, got {other:?}").into()),
        }
        let _ = press(&mut app, KeyCode::Char('i'));
        app.input.insert_text("/new");
        assert!(press(&mut app, KeyCode::Enter).is_none());
        assert!(app.confirm_new_session.is_some(), "/new asks for the same confirmation as n");
        let _ = press(&mut app, KeyCode::Esc);
        let _ = press(&mut app, KeyCode::Char('i'));
        app.input.insert_text("/new extra");
        assert!(press(&mut app, KeyCode::Enter).is_none());
        assert!(app.last_error.as_deref().is_some_and(|error| error.contains("`/new` takes no arguments")));
        Ok(())
    }

    #[test]
    fn multiline_input_wraps_grows_and_inserts_newlines() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        let dev = key("dev")?;
        app.streams = vec![StreamView {
            key: dev,
            workdir: PathBuf::from("/tmp/dev"),
            label: None,
            group: None,
            backend: "fake".to_owned(),
            model: ModelChoice { provider: Some("p".to_owned()), model: "m".to_owned() },
            status: Status::Idle,
            exit_code: None,
            pending_prompts: 0,
            open_permissions: Vec::new(),
            usage: UsageSummary::default(),
            thinking_level: None,
            resources: None,
            reasoning: None,
            reasoning_finished: false,
        }];
        assert!(press(&mut app, KeyCode::Char('i')).is_none());
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL));
        let _ = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
        let _ = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        assert_eq!(app.input.text(), "\n\n\n", "Ctrl+J, Shift+Enter and Alt+Enter insert newlines without sending");
        app.input.clear();
        app.apply_paste("line one\r\nline two");
        assert_eq!(app.input.text(), "line one\nline two", "paste keeps line breaks and normalises CRLF");
        app.input.set_text(&format!("{}\nlast-visible-line", "x".repeat(120)));
        let height = app.input_height(40, 20);
        assert!(height > 3 && height <= 9, "input box grows with wrapped rows up to a cap: {height}");
        let snap = snapshot(&app, 40, 20)?;
        assert!(snap.contains("> x"), "the wrapped input keeps its leading marker: {snap}");
        assert!(snap.contains("last-visible-line_"), "the tail and cursor stay visible: {snap}");
        assert!(snap.contains("Shift+Enter/Ctrl+J newline"), "the hint names the newline keys: {snap}");
        let action = press(&mut app, KeyCode::Enter).ok_or("Enter still sends the prompt")?;
        match action {
            Action::Request { tag: RequestTag::Prompt(_), command } => {
                let text = command.get("text").and_then(Json::as_str).unwrap_or_default();
                assert!(text.ends_with("\nlast-visible-line"), "the sent prompt keeps its newlines: {text}");
            }
            other => return Err(format!("expected a prompt request, got {other:?}").into()),
        }
        let (rows, row) = wrapped_input_display("abcdef\nx", 7, 3);
        assert_eq!(rows, vec!["abc", "def", "_x"]);
        assert_eq!(row, 2, "the marker row follows the cursor");
        let (rows, row) = wrapped_input_display("", 0, 5);
        assert_eq!(rows, vec!["_"]);
        assert_eq!(row, 0);
        Ok(())
    }

    #[test]
    fn input_editor_moves_edits_and_browses_history() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        let dev = key("dev")?;
        app.streams = vec![StreamView {
            key: dev,
            workdir: PathBuf::from("/tmp/dev"),
            label: None,
            group: None,
            backend: "fake".to_owned(),
            model: ModelChoice { provider: Some("p".to_owned()), model: "m".to_owned() },
            status: Status::Idle,
            exit_code: None,
            pending_prompts: 0,
            open_permissions: Vec::new(),
            usage: UsageSummary::default(),
            thinking_level: None,
            resources: None,
            reasoning: None,
            reasoning_finished: false,
        }];
        let _ = press(&mut app, KeyCode::Char('i'));
        app.input.insert_text("one two");
        let _ = press(&mut app, KeyCode::Home);
        let _ = press(&mut app, KeyCode::Right);
        let _ = press(&mut app, KeyCode::Right);
        let _ = press(&mut app, KeyCode::Delete);
        assert_eq!(app.input.text(), "on two", "Delete removes the character at the cursor");
        let _ = press(&mut app, KeyCode::End);
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(app.input.text(), "on ", "Ctrl+W deletes the word before the cursor");
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL));
        assert_eq!(app.input.text(), "on two", "Ctrl+Y yanks the deleted word back");
        app.input.set_text("abc\\");
        let action = press(&mut app, KeyCode::Enter);
        assert!(action.is_none(), "backslash-enter inserts a newline instead of submitting");
        assert_eq!(app.input.text(), "abc\n");
        assert_eq!(app.mode, Mode::Input, "backslash-enter keeps the editor open");
        app.input.clear();
        app.input.insert_text("line1");
        let _ = press(&mut app, KeyCode::Enter);
        let _ = press(&mut app, KeyCode::Char('i'));
        app.input.insert_text("line2");
        let _ = press(&mut app, KeyCode::Enter);
        let _ = press(&mut app, KeyCode::Char('i'));
        let _ = press(&mut app, KeyCode::Up);
        assert_eq!(app.input.text(), "line2", "Up recalls the most recent prompt");
        let _ = press(&mut app, KeyCode::Up);
        assert_eq!(app.input.text(), "line1", "Up again recalls the older prompt");
        let _ = press(&mut app, KeyCode::Down);
        assert_eq!(app.input.text(), "line2");
        let _ = press(&mut app, KeyCode::Down);
        assert_eq!(app.input.text(), "", "Down past the newest prompt restores the draft");
        app.input.set_text("multi\nline");
        let _ = press(&mut app, KeyCode::Up);
        assert_eq!(app.input.line_col(), 4, "Up moves within a multi-line prompt instead of history");
        let action = app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(action.is_none(), "Ctrl+C clears a non-empty editor before quitting");
        assert!(app.input.is_empty());
        let action = app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert_eq!(action, Some(Action::Quit), "Ctrl+C on an empty editor quits");
        let action = app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
        assert_eq!(action, Some(Action::Quit), "Ctrl+D on an empty editor quits");
        Ok(())
    }

    #[test]
    fn model_picker_scrolls_to_keep_the_selection_visible() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(picker_window(0, 30, 10), (0, 10));
        assert_eq!(picker_window(15, 30, 10), (6, 16));
        assert_eq!(picker_window(29, 30, 10), (20, 30));
        assert_eq!(picker_window(3, 4, 10), (0, 4));
        let mut app = TuiApp::new();
        let dev = key("dev")?;
        app.picker = Some(PickerState {
            key: dev,
            providers: vec!["p".to_owned()],
            models: (0..30)
                .map(|index| ModelChoice { provider: Some("p".to_owned()), model: format!("m{index:02}") })
                .collect(),
            query: String::new(),
            cursor: 0,
        });
        app.mode = Mode::ModelPicker;
        let first = snapshot(&app, 80, 16)?;
        assert!(first.contains("Models for `dev` · 1/30"), "picker names cursor and total: {first}");
        assert!(first.contains("search: _"), "picker shows the search input: {first}");
        assert!(first.contains("> p/m00") && !first.contains("p/m29"), "first page starts at the top: {first}");
        for _ in 0..15 {
            let _ = press(&mut app, KeyCode::Down);
        }
        assert_eq!(app.picker.as_ref().map(|picker| picker.cursor), Some(15));
        let scrolled = snapshot(&app, 80, 16)?;
        assert!(scrolled.contains("16/30"), "title follows the cursor: {scrolled}");
        assert!(scrolled.contains("> p/m15"), "selected row stays visible after scrolling: {scrolled}");
        assert!(!scrolled.contains("p/m00"), "earlier rows scrolled out of the window: {scrolled}");
        let _ = press(&mut app, KeyCode::End);
        let end = snapshot(&app, 80, 16)?;
        assert!(end.contains("30/30") && end.contains("> p/m29"), "End reaches the last model: {end}");
        let _ = press(&mut app, KeyCode::PageUp);
        assert_eq!(app.picker.as_ref().map(|picker| picker.cursor), Some(19));
        let page = snapshot(&app, 80, 16)?;
        assert!(page.contains("20/30") && page.contains("> p/m19"), "PageUp moves and scrolls: {page}");
        let _ = press(&mut app, KeyCode::Home);
        let home = snapshot(&app, 80, 16)?;
        assert!(home.contains("1/30") && home.contains("> p/m00"), "Home returns to the first row: {home}");
        assert!(!home.contains("p/m29"), "the window scrolls back up: {home}");
        Ok(())
    }

    #[test]
    fn model_picker_search_filters_and_selects() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        let dev = key("dev")?;
        let models = || {
            vec![
                ModelChoice { provider: Some("p".to_owned()), model: "alpha".to_owned() },
                ModelChoice { provider: Some("p".to_owned()), model: "m10".to_owned() },
                ModelChoice { provider: Some("q".to_owned()), model: "m11".to_owned() },
                ModelChoice { provider: Some("q".to_owned()), model: "m25".to_owned() },
            ]
        };
        app.picker = Some(PickerState {
            key: dev.clone(),
            providers: vec!["p".to_owned(), "q".to_owned()],
            models: models(),
            query: String::new(),
            cursor: 0,
        });
        app.mode = Mode::ModelPicker;
        for ch in "m1".chars() {
            let _ = press(&mut app, KeyCode::Char(ch));
        }
        let filtered = snapshot(&app, 100, 24)?;
        assert!(filtered.contains("search: m1_"), "search line shows the query: {filtered}");
        assert!(
            filtered.contains("Models for `dev` · search \"m1\" · 1/2"),
            "title shows query and filtered count: {filtered}"
        );
        assert!(
            filtered.contains("> p/m10")
                && filtered.contains("q/m11")
                && !filtered.contains("p/alpha")
                && !filtered.contains("q/m25"),
            "only matching models are listed: {filtered}"
        );
        let _ = press(&mut app, KeyCode::Down);
        let action = press(&mut app, KeyCode::Enter).ok_or("Enter switches the filtered model")?;
        match action {
            Action::Request { tag: RequestTag::SetModel, command } => {
                assert_eq!(command.get("model").and_then(Json::as_str), Some("m11"));
                assert_eq!(command.get("provider").and_then(Json::as_str), Some("q"));
            }
            other => return Err(format!("expected a set_model request, got {other:?}").into()),
        }
        app.picker = Some(PickerState {
            key: dev,
            providers: vec!["p".to_owned(), "q".to_owned()],
            models: models(),
            query: String::new(),
            cursor: 0,
        });
        app.mode = Mode::ModelPicker;
        for ch in "q m25".chars() {
            let _ = press(&mut app, KeyCode::Char(ch));
        }
        let single = snapshot(&app, 100, 24)?;
        assert!(single.contains("search: q m25_") && single.contains("> q/m25"), "tokens filter together: {single}");
        assert!(!single.contains("p/alpha") && !single.contains("p/m10"), "other models are filtered out: {single}");
        let _ = press(&mut app, KeyCode::Backspace);
        assert_eq!(app.picker.as_ref().map(|picker| picker.query.as_str()), Some("q m2"));
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(app.picker.as_ref().map(|picker| picker.query.as_str()), Some(""));
        for ch in "zzz".chars() {
            let _ = press(&mut app, KeyCode::Char(ch));
        }
        let none = snapshot(&app, 100, 24)?;
        assert!(none.contains("no models match `zzz`"), "no match is named: {none}");
        assert!(press(&mut app, KeyCode::Enter).is_none(), "Enter with no match does nothing");
        assert_eq!(app.mode, Mode::ModelPicker, "the picker stays open after a no-match Enter");
        let _ = press(&mut app, KeyCode::Esc);
        assert_eq!(app.mode, Mode::Normal);
        Ok(())
    }

    #[test]
    fn queued_prompt_outcome_points_at_steer_and_abort() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        let dev = key("dev")?;
        app.streams = vec![StreamView {
            key: dev.clone(),
            workdir: PathBuf::from("/tmp/dev"),
            label: None,
            group: None,
            backend: "fake".to_owned(),
            model: ModelChoice { provider: Some("p".to_owned()), model: "m".to_owned() },
            status: Status::Working,
            exit_code: None,
            pending_prompts: 0,
            open_permissions: Vec::new(),
            usage: UsageSummary::default(),
            thinking_level: None,
            resources: None,
            reasoning: None,
            reasoning_finished: false,
        }];
        assert!(press(&mut app, KeyCode::Char('i')).is_none());
        let busy = snapshot(&app, 100, 20)?;
        assert!(busy.contains("Enter queues prompt"), "busy input says Enter queues: {busy}");
        assert!(busy.contains("Ctrl+S steers now"), "busy input names immediate steering: {busy}");
        app.apply_response(
            RequestTag::Prompt(dev.clone()),
            Ok(Json::object(vec![("outcome", Json::string("queued"))])),
        );
        let queued = snapshot(&app, 100, 20)?;
        assert!(
            queued.contains("prompt queued until the turn ends")
                && queued.contains("Ctrl+S steers")
                && queued.contains("x aborts"),
            "queued outcome names the wait and interrupt keys: {queued}"
        );
        app.apply_response(
            RequestTag::Steer(dev.clone()),
            Ok(Json::object(vec![("outcome", Json::string("steered"))])),
        );
        assert!(snapshot(&app, 100, 20)?.contains("steering delivered to `dev`"));
        app.apply_response(RequestTag::Abort(dev.clone()), Ok(Json::object(vec![("outcome", Json::string("idle"))])));
        assert!(snapshot(&app, 100, 20)?.contains("had no running turn to abort"));
        app.apply_response(RequestTag::Abort(dev), Ok(Json::object(vec![("outcome", Json::string("aborted"))])));
        assert!(snapshot(&app, 100, 20)?.contains("aborted `dev`"));
        Ok(())
    }

    #[test]
    fn permission_answers_are_focus_gated_confirmed_and_show_the_actor() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        let dev = key("dev")?;
        let mut view = tui_stream_view("dev")?;
        view.status = Status::WaitingForPermission;
        let request = PermissionRequest {
            id: "r1".to_owned(),
            title: "Run a command?".to_owned(),
            detail: "cargo test".to_owned(),
            options: vec!["Allow once".to_owned(), "Allow for stream".to_owned(), "Deny".to_owned()],
        };
        view.open_permissions = vec![request.clone()];
        app.streams = vec![view];
        app.permissions = vec![OpenPermission { stream: dev.clone(), request: request.clone() }];

        // Outside permissions focus the request is still a modal popup and answer keys act immediately.
        let streams_snap = snapshot(&app, 100, 24)?;
        assert!(streams_snap.contains("! 1 perm"), "the card and header badge show the request: {streams_snap}");
        assert!(
            streams_snap.contains("! 1 perm") && streams_snap.contains("answer in the popup"),
            "the banner names the request and where to answer: {streams_snap}"
        );
        assert!(
            streams_snap.contains("Permission Required")
                && streams_snap.contains("Run a command?")
                && streams_snap.contains("[1] Allow once"),
            "the popup appears without permissions focus: {streams_snap}"
        );
        let digit_action = press(&mut app, KeyCode::Char('1')).ok_or("digit answers outside focus")?;
        assert!(matches!(digit_action, Action::Request { tag: RequestTag::Answer { .. }, .. }));
        assert!(app.permissions.len() == 1, "the request stays open until the reply is sent");
        let _ = press(&mut app, KeyCode::Tab);
        assert_eq!(app.focus, Focus::Log);
        assert!(snapshot(&app, 100, 24)?.contains("Permission Required"), "log focus keeps the popup visible");

        let _ = press(&mut app, KeyCode::Tab);
        assert_eq!(app.focus, Focus::Inbox);
        let focused = snapshot(&app, 100, 24)?;
        assert!(
            focused.contains("Permission Required")
                && focused.contains("Run a command?")
                && focused.contains("cargo test")
                && focused.contains("[1] Allow once")
                && focused.contains("[2] Allow for stream")
                && focused.contains("[3] Deny"),
            "permissions focus shows full details and options: {focused}"
        );

        // Allow once fires immediately; deny and session answers ask for confirmation first.
        let action = press(&mut app, KeyCode::Char('a')).ok_or("allow once answers immediately")?;
        assert!(matches!(action, Action::Request { tag: RequestTag::Answer { .. }, .. }));
        let _ = press(&mut app, KeyCode::Char('d'));
        assert!(app.confirm_permission_answer.is_some(), "deny asks for confirmation");
        let confirm = snapshot(&app, 100, 24)?;
        assert!(
            confirm.contains("Confirm permission answer")
                && confirm.contains("Choice: Deny")
                && confirm.contains("Press y or Enter to confirm"),
            "the confirmation names the irreversible choice: {confirm}"
        );
        let _ = press(&mut app, KeyCode::Esc);
        assert!(app.confirm_permission_answer.is_none(), "Esc cancels the answer");
        assert!(app.permissions.len() == 1, "cancelling leaves the request open");
        let _ = press(&mut app, KeyCode::Char('d'));
        let action = press(&mut app, KeyCode::Char('y')).ok_or("y confirms deny")?;
        match action {
            Action::Request { tag: RequestTag::Answer { .. }, command } => {
                assert_eq!(command.get("choice").and_then(Json::as_str), Some("Deny"));
            }
            other => return Err(format!("expected confirmed deny action, got {other:?}").into()),
        }
        let _ = press(&mut app, KeyCode::Char('f'));
        assert!(app.confirm_permission_answer.is_some(), "remember-for-session asks for confirmation");
        let action = press(&mut app, KeyCode::Enter).ok_or("Enter confirms session answer")?;
        match action {
            Action::Request { tag: RequestTag::Answer { .. }, command } => {
                assert_eq!(command.get("choice").and_then(Json::as_str), Some("Allow for stream"));
            }
            other => return Err(format!("expected confirmed session action, got {other:?}").into()),
        }
        let _ = press(&mut app, KeyCode::Char('3'));
        assert!(app.confirm_permission_answer.is_some(), "a numbered deny option also confirms");
        let _ = press(&mut app, KeyCode::Esc);

        // The answer event records the actor in both the transcript and the inbox.
        app.apply_event(&Json::object(vec![
            ("kind", Json::string("permission_answered")),
            ("stream", Json::string("dev")),
            ("request_id", Json::string("r1")),
            ("choice", Json::string("Allow once")),
            ("answered_by", Json::string("person")),
        ]));
        let answered = snapshot(&app, 100, 24)?;
        assert!(
            answered.contains("last answered: dev r1 — Allow once (by owner)"),
            "inbox names the owner as answerer: {answered}"
        );
        assert!(
            answered.contains("owner: permission r1 answered: Allow once"),
            "transcript names the owner as answerer: {answered}"
        );
        let chief_request = PermissionRequest {
            id: "r2".to_owned(),
            title: "Allow network?".to_owned(),
            detail: "curl example.com".to_owned(),
            options: vec!["Allow once".to_owned(), "Deny".to_owned()],
        };
        app.permissions.push(OpenPermission { stream: dev.clone(), request: chief_request });
        app.apply_event(&Json::object(vec![
            ("kind", Json::string("permission_answered")),
            ("stream", Json::string("dev")),
            ("request_id", Json::string("r2")),
            ("choice", Json::string("Allow once")),
            ("answered_by", Json::string("chief")),
        ]));
        let chief_answered = snapshot(&app, 100, 24)?;
        assert!(
            chief_answered.contains("last answered: dev r2 — Allow once (by chief (auto))"),
            "inbox names the chief auto answer: {chief_answered}"
        );
        assert!(
            chief_answered.contains("chief (auto): permission r2 answered: Allow once"),
            "transcript names the chief auto answer: {chief_answered}"
        );
        Ok(())
    }

    #[test]
    fn permission_popup_scrolls_long_text_and_keeps_options_visible() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        let dev = StreamKey::new("dev").map_err(|error| std::io::Error::other(error.0))?;
        let detail = (1..=40).map(|line| format!("detail line {line:02}")).collect::<Vec<_>>().join("\n");
        app.permissions.push(OpenPermission {
            stream: dev.clone(),
            request: PermissionRequest {
                id: "r1".to_owned(),
                title: "Run a very long command?".to_owned(),
                detail,
                options: vec!["Allow once".to_owned(), "Allow for stream".to_owned(), "Deny".to_owned()],
            },
        });
        app.focus = Focus::Inbox;
        let top = snapshot(&app, 100, 24)?;
        assert!(top.contains("Permission Required"), "popup title shows: {top}");
        assert!(
            top.contains("detail line 01") && !top.contains("detail line 40"),
            "long detail starts at the top and is clipped: {top}"
        );
        assert!(
            top.contains("[1] Allow once")
                && top.contains("[2] Allow for stream")
                && top.contains("[3] Deny")
                && top.contains("PgUp/PgDn scroll text"),
            "options and scroll hint stay visible below long text: {top}"
        );
        assert!(app.permission_scroll_limit.get() > 0, "long text has scroll range");
        for _ in 0..20 {
            let _ = press(&mut app, KeyCode::PageDown);
        }
        let bottom = snapshot(&app, 100, 24)?;
        assert!(
            bottom.contains("detail line 40") && !bottom.contains("detail line 01"),
            "PgDn scrolls the detail text down: {bottom}"
        );
        assert!(
            bottom.contains("[1] Allow once") && bottom.contains("[3] Deny"),
            "options remain visible after scrolling: {bottom}"
        );
        assert_eq!(app.permission_scroll, app.permission_scroll_limit.get(), "scroll clamps at the end");
        for _ in 0..20 {
            let _ = press(&mut app, KeyCode::PageUp);
        }
        assert_eq!(app.permission_scroll, 0, "PgUp returns to the top");
        let again = snapshot(&app, 100, 24)?;
        assert!(again.contains("detail line 01"), "the top is visible again: {again}");

        let _ = press(&mut app, KeyCode::PageDown);
        app.permissions.push(OpenPermission {
            stream: dev,
            request: PermissionRequest {
                id: "r2".to_owned(),
                title: "Refuse?".to_owned(),
                detail: "short".to_owned(),
                options: vec!["Yes".to_owned(), "No".to_owned()],
            },
        });
        app.focus = Focus::Inbox;
        let _ = press(&mut app, KeyCode::Char('j'));
        let _ = snapshot(&app, 100, 24)?;
        assert_eq!(app.permission_scroll, 0, "moving to another request resets the text scroll");
        assert!(app.permission_cursor == 1, "the second request is selected");
        Ok(())
    }

    #[test]
    fn terminal_command_output_is_framed_green_and_ansi_colored() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        let dev = key("dev")?;
        app.logs.insert(
            dev.clone(),
            vec![
                LoggedEvent {
                    seq: 1,
                    event: AgentEvent::Command { command: "git diff".to_owned(), exclude_from_context: true },
                },
                LoggedEvent {
                    seq: 2,
                    event: AgentEvent::CommandOutput {
                        text: "\u{1b}(B\u{1b}[32m+added\u{1b}[0m\n\tindented\n".to_owned(),
                    },
                },
                LoggedEvent {
                    seq: 3,
                    event: AgentEvent::CommandOutput { text: "\u{1b}[31m-removed\u{1b}[m".to_owned() },
                },
                LoggedEvent { seq: 4, event: AgentEvent::CommandFinished { exit_code: Some(0), cancelled: false } },
            ],
        );
        let lines = app.transcript_lines(&dev, 24);
        let texts: Vec<String> =
            lines.iter().map(|(line, _)| line.spans.iter().map(|span| span.content.as_ref()).collect()).collect();
        assert!(texts.iter().any(|text| text == "$ git diff"), "command line is shown: {texts:?}");
        assert!(
            !texts.iter().any(|text| text.contains('\u{1b}') || text.contains("(B")),
            "raw ANSI escapes and charset artifacts are stripped: {texts:?}"
        );
        assert!(texts.iter().any(|text| text.contains("indented")), "tabs expand to spaces: {texts:?}");
        let rules: Vec<&Line<'static>> = lines
            .iter()
            .map(|(line, _)| line)
            .filter(|line| {
                let text: String = line.spans.iter().map(|span| span.content.as_ref()).collect();
                !text.is_empty() && text.chars().all(|ch| ch == '─')
            })
            .collect();
        assert_eq!(rules.len(), 2, "the output block has one rule above and one below: {texts:?}");
        for rule in &rules {
            assert_eq!(
                rule.spans.first().and_then(|span| span.style.fg),
                Some(app.palette.green),
                "the frame rule is green: {texts:?}"
            );
        }
        let color_of = |needle: &str| {
            lines
                .iter()
                .flat_map(|(line, _)| line.spans.iter())
                .find(|span| span.content.contains(needle))
                .and_then(|span| span.style.fg)
        };
        assert_eq!(color_of("+added"), Some(Color::Green), "SGR green maps to the terminal green");
        assert_eq!(color_of("-removed"), Some(Color::Red), "SGR red maps to the terminal red");
        let command_index = texts.iter().position(|text| text == "$ git diff").unwrap_or(0);
        let rule_indices: Vec<usize> = texts
            .iter()
            .enumerate()
            .filter(|(_, text)| !text.is_empty() && text.chars().all(|ch| ch == '─'))
            .map(|(index, _)| index)
            .collect();
        assert!(rule_indices.first().is_some_and(|index| command_index < *index), "rule follows the command");
        assert!(
            texts.iter().position(|text| text.contains("indented")).is_some_and(|index| {
                rule_indices.first().is_some_and(|first| *first < index)
                    && rule_indices.get(1).is_some_and(|last| index < *last)
            }),
            "output lines sit between the two rules: {texts:?}"
        );
        let finish_index = texts.iter().position(|text| text.contains("command finished")).unwrap_or(usize::MAX);
        assert!(rule_indices.get(1).is_some_and(|last| *last < finish_index), "the bottom rule precedes the finish");
        Ok(())
    }

    #[test]
    fn transcript_wraps_long_agent_messages_to_the_pane_width() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        let dev = key("dev")?;
        app.streams = vec![StreamView {
            key: dev.clone(),
            workdir: PathBuf::from("/tmp/dev"),
            label: None,
            group: None,
            backend: "fake".to_owned(),
            model: ModelChoice { provider: Some("p".to_owned()), model: "m".to_owned() },
            status: Status::Idle,
            exit_code: None,
            pending_prompts: 0,
            open_permissions: Vec::new(),
            usage: UsageSummary::default(),
            thinking_level: None,
            resources: None,
            reasoning: None,
            reasoning_finished: false,
        }];
        let long = format!("begin {}finish-marker", "word ".repeat(30));
        app.logs.insert(
            dev.clone(),
            vec![
                LoggedEvent { seq: 1, event: AgentEvent::Message { text: long } },
                LoggedEvent {
                    seq: 2,
                    event: AgentEvent::ToolResult {
                        name: "read".to_owned(),
                        ok: true,
                        summary: "first line\nsecond line".to_owned(),
                    },
                },
            ],
        );
        let snap = snapshot(&app, 80, 24)?;
        assert!(snap.contains("begin word"), "the transcript keeps the message start: {snap}");
        assert!(snap.contains("finish-marker"), "long agent messages wrap instead of clipping: {snap}");
        assert!(
            snap.contains("first line") && snap.contains("second line"),
            "newlines in a summary become rows: {snap}"
        );
        let lines = app.transcript_lines(&dev, 12);
        assert!(lines.len() > 4, "wrapped lines count grows with the pane wrap: {}", lines.len());
        Ok(())
    }

    #[test]
    fn group_slash_command_assigns_and_clears_the_selected_stream() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        let dev = key("dev")?;
        app.streams = vec![tui_stream_view("dev")?];

        let _ = press(&mut app, KeyCode::Char('i'));
        app.input.insert_text("/group icon bench");
        let action = press(&mut app, KeyCode::Enter).ok_or("/group sends set_group")?;
        match &action {
            Action::Request { tag: RequestTag::SetGroup { key }, command } => {
                assert_eq!(key.as_str(), "dev");
                assert_eq!(command.get("command").and_then(Json::as_str), Some("set_group"));
                assert_eq!(command.get("stream").and_then(Json::as_str), Some("dev"));
                assert_eq!(command.get("group").and_then(Json::as_str), Some("icon bench"));
            }
            other => return Err(format!("expected a set_group request, got {other:?}").into()),
        }
        let mut updated = app.streams.first().cloned().ok_or("dev view")?;
        updated.group = Some("icon bench".to_owned());
        app.apply_response(
            RequestTag::SetGroup { key: dev.clone() },
            Ok(orch_supervisor::protocol::stream_view_to_json(&updated)),
        );
        assert_eq!(app.streams.first().and_then(|view| view.group.as_deref()), Some("icon bench"));
        assert!(app.notice.as_deref().is_some_and(|notice| notice.contains("icon bench")), "notice names the group");
        assert!(app.refresh_needed, "the board refreshes after a group assignment");
        let framed = snapshot(&app, 120, 24)?;
        assert!(framed.contains("▾ icon bench (1)"), "the new group header renders immediately: {framed}");

        let _ = press(&mut app, KeyCode::Char('i'));
        app.input.insert_text("/group");
        let action = press(&mut app, KeyCode::Enter).ok_or("/group without a name clears the group")?;
        match &action {
            Action::Request { tag: RequestTag::SetGroup { key }, command } => {
                assert_eq!(key.as_str(), "dev");
                assert_eq!(command.get("group"), Some(&Json::Null));
            }
            other => return Err(format!("expected a set_group clear request, got {other:?}").into()),
        }
        updated.group = None;
        app.apply_response(
            RequestTag::SetGroup { key: dev },
            Ok(orch_supervisor::protocol::stream_view_to_json(&updated)),
        );
        assert_eq!(app.streams.first().and_then(|view| view.group.as_deref()), None);
        assert!(app.notice.as_deref().is_some_and(|notice| notice.contains("no longer in a group")));
        Ok(())
    }

    #[test]
    fn agent_markdown_renders_headings_lists_inline_and_code_blocks() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        let dev = key("dev")?;
        let text = [
            "# Heading",
            "",
            "Some **bold** and *italic* and `inline` and [site](https://example.com).",
            "",
            "- one",
            "- [x] done",
            "1. first",
            "",
            "> quoted",
            "",
            "---",
            "",
            "```rust",
            "let x = 1;",
            "```",
        ]
        .join("\n");
        app.logs.insert(dev.clone(), vec![LoggedEvent { seq: 1, event: AgentEvent::Message { text } }]);
        let lines = app.transcript_lines(&dev, 60);
        let texts: Vec<String> =
            lines.iter().map(|(line, _)| line.spans.iter().map(|span| span.content.as_ref()).collect()).collect();
        let joined = texts.join("\n");
        assert!(joined.contains("agent: Heading"), "heading keeps the stream prefix once: {joined}");
        assert_eq!(texts.iter().filter(|text| text.starts_with("agent:")).count(), 1, "prefix appears once");
        assert!(
            !joined.contains("**") && !joined.contains('`') && !joined.contains("# Heading"),
            "markers are parsed: {joined}"
        );
        assert!(joined.contains("• one"), "unordered lists become bullets: {joined}");
        assert!(joined.contains("☑ done"), "task lists show a checked box: {joined}");
        assert!(joined.contains("1. first"), "ordered lists keep their number: {joined}");
        assert!(joined.contains("│ quoted"), "blockquotes get a quote bar: {joined}");
        assert!(joined.contains("┌─ rust") && joined.contains("let x = 1;"), "code blocks are framed: {joined}");
        assert!(
            texts.iter().any(|text| text.contains("───") && text.chars().all(|ch| ch == '─')),
            "horizontal rule renders"
        );
        let span_with = |needle: &str| {
            lines.iter().flat_map(|(line, _)| line.spans.iter()).find(|span| span.content.contains(needle))
        };
        assert!(span_with("bold").is_some_and(|span| span.style.add_modifier.contains(Modifier::BOLD)));
        assert!(span_with("italic").is_some_and(|span| span.style.add_modifier.contains(Modifier::ITALIC)));
        let inline = span_with("inline").ok_or("inline code span")?;
        assert_eq!(inline.style.bg, Some(COLOR_CODE_BG));
        assert_eq!(inline.style.fg, Some(COLOR_CODE_FG));
        assert!(span_with("site").is_some_and(|span| span.style.add_modifier.contains(Modifier::UNDERLINED)));
        let code = span_with("let x = 1;").ok_or("code line span")?;
        assert_eq!(code.style.bg, Some(COLOR_CODE_BG));
        assert_eq!(code.style.fg, Some(COLOR_CODE_FG));
        Ok(())
    }

    #[test]
    fn markdown_tables_fit_pane_width_and_malformed_markdown_is_safe() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        let dev = key("dev")?;
        let table =
            ["| Name | Value | Note |", "| :--- | ---: | :---: |", "| alpha | 1 | ok |", "| beta longer | 22 | x |"]
                .join("\n");
        app.logs.insert(dev.clone(), vec![LoggedEvent { seq: 1, event: AgentEvent::Message { text: table } }]);
        let lines = app.transcript_lines(&dev, 44);
        let texts: Vec<String> =
            lines.iter().map(|(line, _)| line.spans.iter().map(|span| span.content.as_ref()).collect()).collect();
        let joined = texts.join("\n");
        for text in &texts {
            assert!(text.chars().count() <= 44, "table row fits the pane: {text:?}");
        }
        for mark in ['┌', '┬', '┐', '├', '┼', '┤', '└', '┴', '┘', '│'] {
            assert!(joined.contains(mark), "table uses box border {mark}: {joined}");
        }
        assert!(
            joined.contains("Name") && joined.contains("Value") && joined.contains("alpha"),
            "cells survive: {joined}"
        );
        assert!(joined.contains("beta longer"), "wide cells stay readable and cycle within their column: {joined}");
        let top = texts.iter().find(|text| text.contains('┌')).ok_or("top border")?;
        let top_after_prefix = top.strip_prefix("agent: ").unwrap_or(top);
        let bottom = texts.iter().find(|text| text.contains('└')).ok_or("bottom border")?;
        assert_eq!(top_after_prefix.chars().count(), bottom.chars().count(), "table borders stay aligned");

        // Malformed inline markdown and a table too narrow for columns never panic or lose the text.
        let malformed = "unclosed **bold and `code\n\n| A | B |\n| --- | --- |\n| 1 | 2 |";
        app.logs.insert(
            dev.clone(),
            vec![LoggedEvent { seq: 1, event: AgentEvent::Message { text: malformed.to_owned() } }],
        );
        let narrow = app.transcript_lines(&dev, 12);
        let narrow_text: String = narrow
            .iter()
            .map(|(line, _)| line.spans.iter().map(|span| span.content.as_ref()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(narrow_text.contains("unclosed") && narrow_text.contains("bold") && narrow_text.contains("code"));
        assert!(
            narrow_text.contains("A") && narrow_text.contains("B"),
            "narrow fallback keeps table text: {narrow_text}"
        );
        Ok(())
    }

    #[test]
    fn markdown_fences_respect_length_and_render_markdown_fences_formatted() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        let dev = key("dev")?;
        let text = [
            "Intro",
            "",
            "````markdown",
            "# Документ",
            "",
            "```json",
            "{\"a\": 1}",
            "```",
            "",
            "| A | B |",
            "| --- | --- |",
            "| 1 | 2 |",
            "````",
            "",
            "~~~markdown",
            "## Второй",
            "~~~",
        ]
        .join("\n");
        app.logs.insert(dev.clone(), vec![LoggedEvent { seq: 1, event: AgentEvent::Message { text } }]);
        let lines = app.transcript_lines(&dev, 60);
        let texts: Vec<String> =
            lines.iter().map(|(line, _)| line.spans.iter().map(|span| span.content.as_ref()).collect()).collect();
        let joined = texts.join("\n");
        assert!(joined.contains("Intro"), "prose before the fence is kept: {joined}");
        assert!(
            joined.contains("Документ") && !joined.contains("# Документ"),
            "outer markdown fence renders heading: {joined}"
        );
        assert!(
            joined.contains("Второй") && !joined.contains("## Второй"),
            "tilde markdown fence renders heading: {joined}"
        );
        assert!(!joined.contains("````") && !joined.contains("~~~"), "fence markers are not shown: {joined}");
        assert!(
            joined.contains("┌─ json") && joined.contains("{\"a\": 1}"),
            "nested json stays a code block: {joined}"
        );
        assert!(joined.contains('┌') && joined.contains('│'), "table inside markdown fence is boxed: {joined}");

        let rust = ["````rust", "fn main() {", "```", "}", "````"].join("\n");
        app.logs.insert(dev.clone(), vec![LoggedEvent { seq: 1, event: AgentEvent::Message { text: rust } }]);
        let rust_lines = app.transcript_lines(&dev, 60);
        let rust_text: String = rust_lines
            .iter()
            .map(|(line, _)| line.spans.iter().map(|span| span.content.as_ref()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            rust_text.contains("┌─ rust") && rust_text.contains("fn main() {"),
            "rust block stays framed: {rust_text}"
        );
        assert!(
            rust_text.contains("```"),
            "a shorter inner fence stays literal inside a longer code fence: {rust_text}"
        );
        Ok(())
    }

    #[test]
    fn russian_layout_shortcuts_drive_navigation_and_actions() -> Result<(), Box<dyn std::error::Error>> {
        let view = |name: &str| StreamView {
            key: StreamKey::new(name).expect("valid key"),
            workdir: PathBuf::from("/tmp/work"),
            label: None,
            group: None,
            backend: "fake".to_owned(),
            model: ModelChoice { provider: Some("p".to_owned()), model: "m".to_owned() },
            status: Status::Idle,
            exit_code: None,
            pending_prompts: 0,
            open_permissions: Vec::new(),
            usage: UsageSummary::default(),
            thinking_level: None,
            resources: None,
            reasoning: None,
            reasoning_finished: false,
        };
        assert_eq!(latin_shortcut('о'), 'j');
        assert_eq!(latin_shortcut('л'), 'k');
        assert_eq!(latin_shortcut('О'), 'j');
        let mut app = TuiApp::new();
        app.streams = vec![view("dev"), view("qa")];
        let _ = press(&mut app, KeyCode::Char('о'));
        assert_eq!(app.selected, 1, "Cyrillic о moves down like j");
        let _ = press(&mut app, KeyCode::Char('л'));
        assert_eq!(app.selected, 0, "Cyrillic л moves up like k");
        let _ = press(&mut app, KeyCode::Char('ш'));
        assert_eq!(app.mode, Mode::Input, "Cyrillic ш opens the prompt editor like i");
        let _ = press(&mut app, KeyCode::Char('и'));
        assert_eq!(app.input.text(), "и", "the prompt editor keeps Cyrillic text unmapped");
        let _ = press(&mut app, KeyCode::Esc);
        let _ = press(&mut app, KeyCode::Char('ы'));
        assert!(app.select_mode, "Cyrillic ы toggles select mode like s");
        let _ = press(&mut app, KeyCode::Char('ы'));
        let _ = press(&mut app, KeyCode::Char('к'));
        assert!(app.take_refresh(), "Cyrillic к refreshes like r");
        let _ = press(&mut app, KeyCode::Char('т'));
        assert!(app.confirm_new_session.is_some(), "Cyrillic т opens the new-session confirmation like n");
        let action = press(&mut app, KeyCode::Char('н'));
        assert!(
            matches!(action, Some(Action::Request { tag: RequestTag::NewSession(_), .. })),
            "Cyrillic н confirms like y"
        );
        let action = press(&mut app, KeyCode::Char('ч'));
        assert!(matches!(action, Some(Action::Request { tag: RequestTag::Abort(_), .. })), "Cyrillic ч aborts like x");
        let action = press(&mut app, KeyCode::Char('ь'));
        assert!(
            matches!(action, Some(Action::Request { tag: RequestTag::ListModels(_), .. })),
            "Cyrillic ь asks for models like m"
        );
        let _ = press(&mut app, KeyCode::Char('е'));
        assert_eq!(app.mode, Mode::ThinkingPicker, "Cyrillic е opens the thinking picker like t");
        let _ = press(&mut app, KeyCode::Esc);
        assert_eq!(app.mode, Mode::Normal);
        app.picker = Some(PickerState {
            key: key("dev")?,
            providers: Vec::new(),
            models: vec![
                ModelChoice { provider: None, model: "m1".to_owned() },
                ModelChoice { provider: None, model: "m2".to_owned() },
            ],
            query: String::new(),
            cursor: 0,
        });
        app.mode = Mode::ModelPicker;
        let _ = press(&mut app, KeyCode::Down);
        assert_eq!(app.picker.as_ref().map(|picker| picker.cursor), Some(1), "Down moves in the picker");
        let _ = press(&mut app, KeyCode::Up);
        assert_eq!(app.picker.as_ref().map(|picker| picker.cursor), Some(0), "Up moves back in the picker");
        let _ = press(&mut app, KeyCode::Char('й'));
        assert_eq!(
            app.picker.as_ref().map(|picker| picker.query.as_str()),
            Some("q"),
            "Russian й types Latin q into the picker search"
        );
        Ok(())
    }

    #[test]
    fn metrics_line_shows_cpu_and_memory_resources() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        let dev = key("dev")?;
        app.streams = vec![StreamView {
            key: dev.clone(),
            workdir: PathBuf::from("/tmp/dev"),
            label: None,
            group: None,
            backend: "fake".to_owned(),
            model: ModelChoice { provider: Some("p".to_owned()), model: "m".to_owned() },
            status: Status::Idle,
            exit_code: None,
            pending_prompts: 0,
            open_permissions: Vec::new(),
            usage: UsageSummary::default(),
            thinking_level: None,
            resources: Some(ResourceUsage { memory_bytes: 128 * 1024 * 1024, cpu_tenths: Some(125) }),
            reasoning: None,
            reasoning_finished: false,
        }];
        let snap = snapshot(&app, 110, 20)?;
        assert!(snap.contains("CPU 12.5% · RAM 128M"), "metrics line shows CPU and RAM: {snap}");
        app.apply_event(&Json::object(vec![
            ("kind", Json::string("resources")),
            ("stream", Json::string("dev")),
            (
                "resources",
                Json::object(vec![
                    ("memory_bytes", Json::integer(64 * 1024 * 1024)),
                    ("cpu_tenths", Json::integer(50)),
                ]),
            ),
        ]));
        assert_eq!(
            app.streams.first().and_then(|view| view.resources),
            Some(ResourceUsage { memory_bytes: 64 * 1024 * 1024, cpu_tenths: Some(50) })
        );
        let updated = snapshot(&app, 110, 20)?;
        assert!(updated.contains("CPU 5.0% · RAM 64M"), "resources event updates the metrics line: {updated}");
        app.apply_event(&Json::object(vec![
            ("kind", Json::string("resources")),
            ("stream", Json::string("dev")),
            ("resources", Json::Null),
        ]));
        let cleared = snapshot(&app, 110, 20)?;
        assert!(!cleared.contains("RAM"), "a null resources event clears the resource segment: {cleared}");
        Ok(())
    }

    #[test]
    fn sleeping_stream_is_gray_and_wake_sleep_keys_work() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        let dev = key("dev")?;
        app.streams = vec![StreamView {
            key: dev,
            workdir: PathBuf::from("/tmp/dev"),
            label: None,
            group: None,
            backend: "fake".to_owned(),
            model: ModelChoice { provider: Some("p".to_owned()), model: "m".to_owned() },
            status: Status::Sleeping,
            exit_code: None,
            pending_prompts: 0,
            open_permissions: Vec::new(),
            usage: UsageSummary::default(),
            thinking_level: None,
            resources: None,
            reasoning: None,
            reasoning_finished: false,
        }];
        assert_eq!(app.palette.status_color(Status::Sleeping), COLOR_SLEEPING);
        assert_ne!(COLOR_SLEEPING, COLOR_IDLE, "sleeping is gray, not the idle green");
        let snap = snapshot(&app, 100, 20)?;
        assert!(snap.contains("sleeping"), "the card says the stream is sleeping: {snap}");
        let action = press(&mut app, KeyCode::Char('w')).ok_or("w wakes the selected stream")?;
        match action {
            Action::Request { tag: RequestTag::StartStream(_), command } => {
                assert_eq!(command.get("command").and_then(Json::as_str), Some("start_stream"));
                assert_eq!(command.get("stream").and_then(Json::as_str), Some("dev"));
            }
            other => return Err(format!("expected start_stream, got {other:?}").into()),
        }
        assert!(press(&mut app, KeyCode::Char('z')).is_none(), "z asks for sleep confirmation first");
        let confirm = snapshot(&app, 100, 20)?;
        assert!(
            confirm.contains("Stop stream `dev`?") && confirm.contains("Press y or Enter to confirm"),
            "sleep opens a confirmation popup: {confirm}"
        );
        assert!(press(&mut app, KeyCode::Esc).is_none(), "Esc cancels the sleep confirmation");
        assert!(app.confirm_stop_stream.is_none());
        assert!(press(&mut app, KeyCode::Char('z')).is_none());
        let action = press(&mut app, KeyCode::Char('y')).ok_or("y confirms sleep")?;
        assert!(matches!(action, Action::Request { tag: RequestTag::StopStream(_), .. }));
        let action = press(&mut app, KeyCode::Char('ц')).ok_or("Russian ц wakes like w")?;
        assert!(matches!(action, Action::Request { tag: RequestTag::StartStream(_), .. }));
        assert!(press(&mut app, KeyCode::Char('я')).is_none(), "Russian я asks for sleep confirmation like z");
        assert!(app.confirm_stop_stream.is_some());
        let _ = press(&mut app, KeyCode::Esc);
        let _ = press(&mut app, KeyCode::Char('i'));
        app.input.insert_text("/wake");
        let action = press(&mut app, KeyCode::Enter).ok_or("/wake starts the stream")?;
        assert!(matches!(action, Action::Request { tag: RequestTag::StartStream(_), .. }));
        let _ = press(&mut app, KeyCode::Char('i'));
        app.input.insert_text("/sleep");
        assert!(press(&mut app, KeyCode::Enter).is_none(), "/sleep asks for confirmation");
        assert!(app.confirm_stop_stream.is_some());
        let action = press(&mut app, KeyCode::Enter).ok_or("Enter confirms /sleep")?;
        assert!(matches!(action, Action::Request { tag: RequestTag::StopStream(_), .. }));
        app.apply_event(&Json::object(vec![("kind", Json::string("session_reset")), ("stream", Json::string("dev"))]));
        assert_eq!(app.streams.first().map(|view| view.status), Some(Status::Sleeping));
        app.apply_event(&Json::object(vec![
            ("kind", Json::string("status")),
            ("stream", Json::string("dev")),
            ("status", Json::string("sleeping")),
        ]));
        assert_eq!(app.streams.first().map(|view| view.status), Some(Status::Sleeping));
        Ok(())
    }

    #[test]
    fn sleep_confirmation_warns_about_a_busy_stream_before_stopping_it() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        let mut view = tui_stream_view("dev")?;
        view.status = Status::Working;
        app.streams = vec![view];
        assert!(press(&mut app, KeyCode::Char('z')).is_none());
        let popup = snapshot(&app, 110, 20)?;
        assert!(
            popup.contains("Stop stream `dev`?")
                && popup.contains("is working")
                && popup.contains("abort the turn first"),
            "the sleep confirmation warns that a busy stream cannot be stopped: {popup}"
        );
        assert!(press(&mut app, KeyCode::Char('n')).is_none(), "any other key cancels");
        assert!(app.confirm_stop_stream.is_none());
        Ok(())
    }

    #[test]
    fn select_mode_releases_mouse_capture_and_shows_a_hint() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        assert!(app.mouse_capture_enabled(), "image clicks capture the mouse by default");
        let _ = press(&mut app, KeyCode::Char('s'));
        assert!(!app.mouse_capture_enabled(), "s releases the mouse for terminal selection");
        let select = snapshot(&app, 110, 20)?;
        assert!(select.contains("SELECT MODE"), "select mode is named: {select}");
        assert!(
            select.contains("v select text") && select.contains("y copy"),
            "select mode hints vim selection: {select}"
        );
        let _ = press(&mut app, KeyCode::Char('s'));
        assert!(app.mouse_capture_enabled(), "s again restores image clicks");
        let normal = snapshot(&app, 110, 20)?;
        assert!(!normal.contains("SELECT MODE"), "select hint disappears: {normal}");
        Ok(())
    }

    #[test]
    fn log_cursor_mode_moves_selects_and_copies_text() -> Result<(), Box<dyn std::error::Error>> {
        let dev = key("dev")?;
        let mut app = TuiApp::new();
        app.streams.push(tui_stream_view("dev")?);
        app.logs.insert(
            dev.clone(),
            vec![
                LoggedEvent { seq: 1, event: AgentEvent::Message { text: "alpha beta gamma".to_owned() } },
                LoggedEvent { seq: 2, event: AgentEvent::Message { text: "delta epsilon".to_owned() } },
            ],
        );
        let _ = press(&mut app, KeyCode::Char('s'));
        assert!(app.select_mode && app.log_cursor.is_some(), "s enters the modal log cursor mode");
        let lines = app.selected_log_text_lines();
        let first = lines.iter().position(|line| line.contains("alpha beta")).ok_or("first rendered line")?;
        let col = lines.get(first).and_then(|line| line.find("alpha")).ok_or("alpha text")?;
        assert!(lines.iter().any(|line| line.contains("delta epsilon")), "second message renders");
        assert!(first.saturating_add(1) < lines.len(), "another transcript row follows");

        app.log_cursor = Some(LogCursor { row: first, col, visual: None });
        let _ = press(&mut app, KeyCode::Char('v'));
        assert!(app.log_cursor.as_ref().is_some_and(|cursor| cursor.visual.is_some()), "v begins visual selection");
        let _ = press(&mut app, KeyCode::Char('4'));
        let _ = press(&mut app, KeyCode::Char('l'));
        assert_eq!(app.log_cursor.as_ref().map(|cursor| cursor.col), Some(col.saturating_add(4)));
        let action = press(&mut app, KeyCode::Char('y')).ok_or("y copies the visual selection")?;
        match action {
            Action::Copy { text, stream, label } => {
                assert_eq!(text, "alpha", "characterwise selection copies its inclusive range");
                assert_eq!(stream, "dev");
                assert!(label.contains("selected text"), "label names the selection: {label}");
            }
            other => return Err(format!("expected a copy action, got {other:?}").into()),
        }
        assert!(app.select_mode, "copying keeps the modal cursor mode active");
        assert!(app.log_cursor.as_ref().is_some_and(|cursor| cursor.visual.is_none()), "y leaves visual mode");

        let line = lines.get(first).cloned().unwrap_or_default();
        let action = press(&mut app, KeyCode::Char('y')).ok_or("y without selection copies the current line")?;
        match action {
            Action::Copy { text, label, .. } => {
                assert_eq!(text, line);
                assert!(label.contains("log line"), "label names the copied line: {label}");
            }
            other => return Err(format!("expected a copy action, got {other:?}").into()),
        }

        app.log_cursor = Some(LogCursor { row: first, col: 0, visual: None });
        let _ = press(&mut app, KeyCode::Char('V'));
        let _ = press(&mut app, KeyCode::Char('j'));
        let action = press(&mut app, KeyCode::Char('y')).ok_or("y copies the linewise selection")?;
        let next_line = lines.get(first.saturating_add(1)).cloned().unwrap_or_default();
        match action {
            Action::Copy { text, label, .. } => {
                assert_eq!(text, format!("{line}\n{next_line}"), "linewise selection joins whole rows");
                assert!(label.contains("log lines"), "label names the line range: {label}");
            }
            other => return Err(format!("expected a copy action, got {other:?}").into()),
        }

        let _ = press(&mut app, KeyCode::Char('v'));
        let _ = press(&mut app, KeyCode::Esc);
        assert!(app.select_mode, "first Esc only cancels visual selection");
        assert!(app.log_cursor.as_ref().is_some_and(|cursor| cursor.visual.is_none()));
        let _ = press(&mut app, KeyCode::Esc);
        assert!(!app.select_mode && app.log_cursor.is_none(), "second Esc leaves the modal cursor mode");
        Ok(())
    }

    #[test]
    fn log_cursor_motions_clamp_and_highlight_the_cursor_cell() -> Result<(), Box<dyn std::error::Error>> {
        let dev = key("dev")?;
        let mut app = TuiApp::new();
        app.streams.push(tui_stream_view("dev")?);
        app.logs.insert(
            dev,
            vec![
                LoggedEvent { seq: 1, event: AgentEvent::Message { text: "alpha beta gamma".to_owned() } },
                LoggedEvent { seq: 2, event: AgentEvent::Message { text: "delta epsilon".to_owned() } },
            ],
        );
        let _ = press(&mut app, KeyCode::Char('s'));
        let lines = app.selected_log_text_lines();
        let first = lines.iter().position(|line| line.contains("alpha beta")).ok_or("first rendered line")?;
        let col = lines.get(first).and_then(|line| line.find("alpha")).ok_or("alpha text")?;
        app.log_cursor = Some(LogCursor { row: first, col, visual: None });

        let _ = press(&mut app, KeyCode::Char('w'));
        let after_w = app.log_cursor.clone().ok_or("cursor remains")?;
        let tail: String =
            lines.get(after_w.row).map(|line| line.chars().skip(after_w.col).collect()).unwrap_or_default();
        assert!(tail.starts_with("beta"), "w jumps to the next word: {tail}");
        let _ = press(&mut app, KeyCode::Char('b'));
        assert_eq!(app.log_cursor.as_ref().map(|cursor| cursor.col), Some(col), "b returns to the word start");
        let _ = press(&mut app, KeyCode::Char('e'));
        let end_tail: String = {
            let cursor = app.log_cursor.clone().ok_or("cursor remains")?;
            lines.get(cursor.row).map(|line| line.chars().skip(cursor.col).collect()).unwrap_or_default()
        };
        assert!(end_tail.starts_with('a') && end_tail.contains(' '), "e lands on the word end: {end_tail}");

        let _ = press(&mut app, KeyCode::Char('0'));
        assert_eq!(app.log_cursor.as_ref().map(|cursor| cursor.col), Some(0));
        let _ = press(&mut app, KeyCode::Char('$'));
        let last_col = lines
            .get(app.log_cursor.as_ref().map(|cursor| cursor.row).unwrap_or(0))
            .map(|line| line.chars().count().saturating_sub(1))
            .unwrap_or(0);
        assert_eq!(app.log_cursor.as_ref().map(|cursor| cursor.col), Some(last_col));

        let _ = press(&mut app, KeyCode::Char('g'));
        let _ = press(&mut app, KeyCode::Char('g'));
        assert_eq!(app.log_cursor.as_ref().map(|cursor| cursor.row), Some(0), "gg jumps to the top row");
        let _ = press(&mut app, KeyCode::Char('G'));
        assert_eq!(
            app.log_cursor.as_ref().map(|cursor| cursor.row),
            Some(lines.len().saturating_sub(1)),
            "G jumps to the last row"
        );
        let _ = press(&mut app, KeyCode::Char('h'));
        assert_eq!(app.log_cursor.as_ref().map(|cursor| cursor.col), Some(0), "h clamps at line start");
        let _ = press(&mut app, KeyCode::Char('3'));
        let _ = press(&mut app, KeyCode::Char('k'));
        let _ = press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.log_cursor.as_ref().map(|cursor| cursor.row), Some(0), "k clamps at the first row");

        app.log_cursor = Some(LogCursor { row: first, col, visual: None });
        let backend = TestBackend::new(110, 30);
        let mut terminal = Terminal::new(backend).expect("test terminal starts");
        terminal.draw(|frame| app.render(frame)).expect("test frame draws");
        let buffer = terminal.backend().buffer();
        let reversed = (0..buffer.area.height).any(|y| {
            (0..buffer.area.width)
                .any(|x| buffer.cell((x, y)).is_some_and(|cell| cell.modifier.contains(Modifier::REVERSED)))
        });
        assert!(reversed, "the log cursor cell renders with the reversed modifier");
        let rendered = snapshot(&app, 110, 30)?;
        assert!(
            rendered.contains("S (log cursor mode)") || rendered.contains("CURSOR"),
            "cursor title renders: {rendered}"
        );
        Ok(())
    }
    #[test]
    fn new_session_key_asks_for_confirmation_and_sends_a_person_reset() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        let dev = key("dev")?;
        app.streams = vec![StreamView {
            key: dev.clone(),
            workdir: PathBuf::from("/tmp/dev"),
            label: Some("development".to_owned()),
            group: None,
            backend: "fake".to_owned(),
            model: ModelChoice { provider: Some("p".to_owned()), model: "m".to_owned() },
            status: Status::Idle,
            exit_code: None,
            pending_prompts: 0,
            open_permissions: Vec::new(),
            usage: UsageSummary::default(),
            thinking_level: None,
            resources: None,
            reasoning: None,
            reasoning_finished: false,
        }];
        assert!(press(&mut app, KeyCode::Char('n')).is_none(), "n only opens the confirmation");
        let popup = snapshot(&app, 100, 24)?;
        assert!(popup.contains("New session?") && popup.contains("`dev`"), "confirmation names the stream: {popup}");
        assert!(popup.contains("y / Enter confirm"), "confirmation shows the keys: {popup}");
        assert!(press(&mut app, KeyCode::Esc).is_none(), "Esc cancels the confirmation");
        assert!(!snapshot(&app, 100, 24)?.contains("New session?"), "cancel closes the popup");

        let _ = press(&mut app, KeyCode::Char('n'));
        let action = press(&mut app, KeyCode::Char('y')).ok_or("y confirms the new session")?;
        match action {
            Action::Request { tag: RequestTag::NewSession(stream), command } => {
                assert_eq!(stream, dev);
                assert_eq!(command.get("command").and_then(Json::as_str), Some("new_session"));
                assert_eq!(command.get("stream").and_then(Json::as_str), Some("dev"));
                assert!(command.get("sent_by").is_none(), "a TUI reset is sent as the person");
            }
            other => return Err(format!("expected a new_session request, got {other:?}").into()),
        }
        assert!(!snapshot(&app, 100, 24)?.contains("New session?"), "confirming closes the popup");
        Ok(())
    }
    #[test]
    fn attention_badges_header_summary_jump_keys_and_notify() -> Result<(), Box<dyn std::error::Error>> {
        let view = |name: &str, status: Status| StreamView {
            key: StreamKey::new(name).expect("valid key"),
            workdir: PathBuf::from(format!("/tmp/{name}")),
            label: None,
            group: None,
            backend: "fake".to_owned(),
            model: ModelChoice { provider: Some("p".to_owned()), model: "m".to_owned() },
            status,
            exit_code: None,
            pending_prompts: 0,
            open_permissions: Vec::new(),
            usage: UsageSummary::default(),
            thinking_level: None,
            resources: None,
            reasoning: None,
            reasoning_finished: false,
        };
        let agent_record = |key: &StreamKey, seq: u64, event: &AgentEvent| {
            let seq = i64::try_from(seq).unwrap_or(i64::MAX);
            Json::object(vec![
                ("kind", Json::string("agent")),
                ("stream", Json::string(key.as_str())),
                ("seq", Json::integer(seq)),
                ("event", orch_supervisor::protocol::agent_event_to_json(event)),
            ])
        };
        let text = |line: &Line| line.spans.iter().map(|span| span.content.as_ref()).collect::<String>();
        let dev = key("dev")?;
        let qa = key("qa")?;
        let chief = key("chief")?;
        let mut app = TuiApp::new().with_notify(true);
        app.streams = vec![view("dev", Status::Working), view("qa", Status::Idle), view("chief", Status::Idle)];

        // Selected stream events are seen; another stream accumulates unread events.
        app.apply_event(&agent_record(&dev, 1, &AgentEvent::Message { text: "dev reply".to_owned() }));
        app.apply_event(&agent_record(&qa, 1, &AgentEvent::Message { text: "qa reply".to_owned() }));
        assert_eq!(app.unread_count(&dev), 0, "events on the selected stream are seen");
        assert_eq!(app.unread_count(&qa), 1, "background stream events are unread");
        let qa_card = app.stream_lines(1).into_iter().map(|line| text(&line)).collect::<Vec<_>>().join("\n");
        assert!(qa_card.contains("● 1"), "the card shows the unread badge: {qa_card}");

        // A permission request marks the card and triggers the optional notification once.
        let permission = AgentEvent::Permission(PermissionRequest {
            id: "r1".to_owned(),
            title: "Run a command?".to_owned(),
            detail: "cargo test".to_owned(),
            options: vec!["Allow once".to_owned(), "Deny".to_owned()],
        });
        app.apply_event(&agent_record(&qa, 2, &permission));
        assert!(app.take_notification(), "a new permission request rings the bell when --notify is on");
        assert!(!app.take_notification(), "the notification is consumed once");
        app.apply_event(&agent_record(&qa, 3, &permission));
        assert!(!app.take_notification(), "a duplicate permission request does not ring again");
        let qa_card = app.stream_lines(1).into_iter().map(|line| text(&line)).collect::<Vec<_>>().join("\n");
        assert!(qa_card.contains("· waiting ·") && qa_card.contains("! 1 perm"), "card shows attention: {qa_card}");
        assert!(qa_card.contains("● 3"), "unread count grows with new events: {qa_card}");

        // A status transition into crashed also notifies and shows the badge.
        app.apply_event(&Json::object(vec![
            ("kind", Json::string("status")),
            ("stream", Json::string("chief")),
            ("status", Json::string("crashed")),
        ]));
        assert!(app.take_notification(), "a stream entering crashed rings the bell");
        app.apply_event(&Json::object(vec![
            ("kind", Json::string("status")),
            ("stream", Json::string("chief")),
            ("status", Json::string("crashed")),
        ]));
        assert!(!app.take_notification(), "staying crashed does not ring again");
        let chief_card = app.stream_lines(2).into_iter().map(|line| text(&line)).collect::<Vec<_>>().join("\n");
        assert!(chief_card.contains("! crashed"), "crashed card shows the attention badge: {chief_card}");

        // The header summarizes working, waiting, crashed, unread and the chief's state.
        let with_permission = snapshot(&app, 200, 30)?;
        assert!(
            with_permission.contains("1 working · 1 waiting · 1 crashed · 1 unread · chief crashed"),
            "the header summarizes the board: {with_permission}"
        );

        // ] and [ jump between attention streams wrapping around and reloading their logs.
        let action = press(&mut app, KeyCode::Char(']'));
        assert!(action.is_none());
        assert_eq!(app.selected_key(), Some(qa.clone()), "] selects the next waiting stream");
        assert!(app.take_refresh(), "selecting an attention stream reloads its transcript");
        assert_eq!(app.unread_count(&qa), 0, "jumping to a stream marks its unread events seen");
        let action = press(&mut app, KeyCode::Char('ъ'));
        assert!(action.is_none());
        assert_eq!(app.selected_key(), Some(chief.clone()), "Russian ъ jumps like ] to the crashed stream");
        let _ = app.take_refresh();
        let action = press(&mut app, KeyCode::Char('['));
        assert!(action.is_none());
        assert_eq!(app.selected_key(), Some(qa.clone()), "[ selects the previous attention stream");
        let _ = app.take_refresh();
        let action = press(&mut app, KeyCode::Char('х'));
        assert!(action.is_none());
        assert_eq!(app.selected_key(), Some(chief.clone()), "Russian х jumps back like [");

        // With no unread events the crash footer becomes permission-only; clear the queue and see the idle summary.
        app.permissions.clear();
        for view in &mut app.streams {
            view.open_permissions.clear();
        }
        app.apply_event(&Json::object(vec![
            ("kind", Json::string("status")),
            ("stream", Json::string("chief")),
            ("status", Json::string("idle")),
        ]));
        app.streams[0].status = Status::Idle;
        app.streams[1].status = Status::Idle;
        app.permissions.clear();
        app.last_seen.insert(qa.clone(), 3);
        let idle = snapshot(&app, 140, 30)?;
        assert!(idle.contains("0 working · 0 waiting · chief idle"), "the header follows status changes: {idle}");
        let action = press(&mut app, KeyCode::Char(']'));
        assert!(action.is_none());
        assert_eq!(app.notice.as_deref(), Some("no stream needs attention"), "no attention stream is named");
        Ok(())
    }
    fn tui_stream_view(name: &str) -> Result<StreamView, Box<dyn std::error::Error>> {
        Ok(StreamView {
            key: StreamKey::new(name)?,
            workdir: PathBuf::from(format!("/tmp/{name}")),
            label: None,
            group: None,
            backend: "fake".to_owned(),
            model: ModelChoice { provider: Some("p".to_owned()), model: "m".to_owned() },
            status: Status::Idle,
            exit_code: None,
            pending_prompts: 0,
            open_permissions: Vec::new(),
            usage: UsageSummary::default(),
            thinking_level: None,
            resources: None,
            reasoning: None,
            reasoning_finished: false,
        })
    }

    #[test]
    fn vim_motions_work_in_lists_inbox_log_and_pickers() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        for index in 0..6 {
            app.streams.push(tui_stream_view(&format!("s{index}"))?);
        }
        let _ = press(&mut app, KeyCode::Char('2'));
        assert_eq!(app.pending_count, Some(2));
        let _ = press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.selected, 2, "a count before j moves that many streams");
        let _ = press(&mut app, KeyCode::Char('G'));
        assert_eq!(app.selected, 5, "G selects the last stream");
        let _ = press(&mut app, KeyCode::Char('g'));
        let _ = press(&mut app, KeyCode::Char('g'));
        assert_eq!(app.selected, 0, "gg selects the first stream");
        let _ = press(&mut app, KeyCode::Char('3'));
        let _ = press(&mut app, KeyCode::Char('G'));
        assert_eq!(app.selected, 2, "a count before G jumps to that item");
        let _ = press(&mut app, KeyCode::Char('П'));
        assert_eq!(app.selected, 5, "Russian uppercase П acts as G");
        let _ = press(&mut app, KeyCode::Char('п'));
        let _ = press(&mut app, KeyCode::Char('п'));
        assert_eq!(app.selected, 0, "gg accepts Russian layout too");

        let _ = press(&mut app, KeyCode::Char('h'));
        assert_eq!(app.focus, Focus::Inbox, "h moves focus to the previous pane");
        let _ = press(&mut app, KeyCode::Char('l'));
        assert_eq!(app.focus, Focus::Streams, "l moves focus to the next pane");
        let _ = press(&mut app, KeyCode::Char('l'));
        assert_eq!(app.focus, Focus::Log);

        if let Some(selected) = app.selected_key() {
            app.logs.insert(
                selected,
                (1..=40)
                    .map(|index| LoggedEvent {
                        seq: index,
                        event: AgentEvent::Message { text: format!("vim scroll line {index:02}") },
                    })
                    .collect(),
            );
        }
        let _ = snapshot(&app, 100, 16)?;
        let _ = press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.scroll, 1, "k still scrolls the transcript");
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert_eq!(app.scroll, 11, "Ctrl+U scrolls half a page up");
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
        assert_eq!(app.scroll, 1, "Ctrl+D scrolls half a page down");
        let _ = press(&mut app, KeyCode::Char('g'));
        let _ = press(&mut app, KeyCode::Char('g'));
        assert_eq!(
            app.scroll,
            app.transcript_max_scroll.get(),
            "gg returns the transcript to the oldest line at the top"
        );
        let _ = press(&mut app, KeyCode::Char('G'));
        assert_eq!(app.scroll, 0, "G returns the transcript to the tail");

        app.permissions = (0..5)
            .map(|index| OpenPermission {
                stream: key("s0").expect("valid key"),
                request: PermissionRequest {
                    id: format!("r{index}"),
                    title: "ask".to_owned(),
                    detail: String::new(),
                    options: vec!["Allow once".to_owned()],
                },
            })
            .collect();
        app.focus = Focus::Inbox;
        let _ = press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.permission_cursor, 1, "j moves in the permission inbox");
        let _ = press(&mut app, KeyCode::Char('G'));
        assert_eq!(app.permission_cursor, 4);
        let _ = press(&mut app, KeyCode::Char('g'));
        let _ = press(&mut app, KeyCode::Char('g'));
        assert_eq!(app.permission_cursor, 0);
        app.permissions.clear();

        app.picker = Some(PickerState {
            key: key("s0")?,
            providers: vec!["p".to_owned()],
            models: (0..30)
                .map(|index| ModelChoice { provider: Some("p".to_owned()), model: format!("m{index:02}") })
                .collect(),
            query: String::new(),
            cursor: 0,
        });
        app.mode = Mode::ModelPicker;
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
        assert_eq!(app.picker.as_ref().map(|picker| picker.cursor), Some(10), "Ctrl+D pages the picker");
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
        assert_eq!(app.picker.as_ref().map(|picker| picker.cursor), Some(9), "Ctrl+P moves up the picker");
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL));
        assert_eq!(app.picker.as_ref().map(|picker| picker.cursor), Some(10), "Ctrl+N moves down the picker");
        let _ = press(&mut app, KeyCode::Char('G'));
        assert_eq!(
            app.picker.as_ref().map(|picker| picker.query.as_str()),
            Some("G"),
            "G still types into picker search"
        );
        Ok(())
    }

    #[test]
    fn chief_message_is_framed_green_with_a_highlighted_block() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        let chief = key("chief")?;
        let dev = key("dev")?;
        app.logs.insert(
            chief.clone(),
            vec![
                LoggedEvent { seq: 1, event: AgentEvent::Message { text: "chief says hi".to_owned() } },
                LoggedEvent {
                    seq: 2,
                    event: AgentEvent::Message { text: "long chief note that wraps cleanly over rows".to_owned() },
                },
            ],
        );
        app.logs
            .insert(dev.clone(), vec![LoggedEvent { seq: 1, event: AgentEvent::Message { text: "plain".to_owned() } }]);
        let lines = app.transcript_entries(&chief, 20);
        let texts: Vec<String> =
            lines.iter().map(|(line, _, _)| line.spans.iter().map(|span| span.content.as_ref()).collect()).collect();
        let rule_indices: Vec<usize> = texts
            .iter()
            .enumerate()
            .filter(|(_, text)| !text.is_empty() && text.chars().all(|ch| ch == '─'))
            .map(|(index, _)| index)
            .collect();
        assert_eq!(rule_indices.len(), 4, "each chief message has a rule above and below: {texts:?}");
        for line in &lines {
            let text: String = line.0.spans.iter().map(|span| span.content.as_ref()).collect();
            if !text.is_empty() && text.chars().all(|ch| ch == '─') {
                assert_eq!(line.0.spans.first().and_then(|span| span.style.fg), Some(app.palette.agent));
            }
        }
        let first_start = rule_indices.first().copied().unwrap_or(0);
        let first_end = rule_indices.get(1).copied().unwrap_or(usize::MAX);
        for (line, _, _) in lines.get(first_start..=first_end).unwrap_or(&[]) {
            let text: String = line.spans.iter().map(|span| span.content.as_ref()).collect();
            if !text.is_empty() && text.chars().all(|ch| ch == '─') {
                continue;
            }
            assert_eq!(text.chars().count(), 20, "each wrapped chief row fills the pane width: {text:?}");
            assert!(line.spans.iter().all(|span| span.style.bg == Some(app.palette.chief_bg)));
        }
        let ordinary = app.transcript_entries(&dev, 20);
        assert!(
            !ordinary
                .iter()
                .any(|(line, _, _)| line.spans.iter().all(|span| span.style.bg == Some(app.palette.chief_bg))),
            "ordinary stream messages do not get the chief highlight"
        );
        Ok(())
    }

    #[test]
    fn person_markdown_renders_formatted_inside_the_highlighted_block() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        let dev = key("dev")?;
        let text = [
            "## Задача",
            "",
            "Сделай **важное** и `быстро`, глянь [спеку](https://example.com).",
            "",
            "- пункт",
            "1. шаг",
            "",
            "```rust",
            "let n = 42;",
            "```",
            "",
            "| Поле | Значение |",
            "| --- | ---: |",
            "| имя | тест |",
        ]
        .join("\n");
        app.logs.insert(
            dev.clone(),
            vec![LoggedEvent { seq: 1, event: AgentEvent::Prompt { sent_by: "person".to_owned(), text } }],
        );
        let lines = app.transcript_entries(&dev, 44);
        let texts: Vec<String> =
            lines.iter().map(|(line, _, _)| line.spans.iter().map(|span| span.content.as_ref()).collect()).collect();
        let joined = texts.join("\n");
        assert!(joined.contains("Задача") && !joined.contains("## Задача"), "heading parsed: {joined}");
        assert!(joined.contains("важное") && !joined.contains("**"), "bold parsed: {joined}");
        assert!(joined.contains("быстро") && !joined.contains('`'), "inline code parsed: {joined}");
        assert!(joined.contains("спецу") || joined.contains("спеку"), "link label kept: {joined}");
        assert!(joined.contains("• пункт") && joined.contains("1. шаг"), "lists parsed: {joined}");
        assert!(joined.contains("┌─ rust") && joined.contains("let n = 42;"), "code block framed: {joined}");
        assert!(joined.contains('┌') && joined.contains('│'), "table boxed: {joined}");
        assert!(texts.iter().all(|text| !text.starts_with("you:")), "no you prefix");
        for text in &texts {
            assert!(text.chars().count() <= 44, "person markdown fits the pane: {text:?}");
        }
        for (line, _, _) in &lines {
            let text: String = line.spans.iter().map(|span| span.content.as_ref()).collect();
            if !text.is_empty() && text.chars().all(|ch| ch == '─') {
                continue;
            }
            let has_highlight = line.spans.iter().any(|span| span.style.bg == Some(app.palette.user_bg));
            let has_code = line.spans.iter().any(|span| span.style.bg == Some(app.palette.code_bg));
            assert!(has_highlight || has_code, "person markdown rows keep the block highlight: {text:?}");
        }
        let code_span = lines
            .iter()
            .flat_map(|(line, _, _)| line.spans.iter())
            .find(|span| span.content.contains("let n = 42;"))
            .ok_or("code span")?;
        assert_eq!(code_span.style.bg, Some(app.palette.code_bg));
        Ok(())
    }

    #[test]
    fn person_prompt_is_framed_with_rules_and_a_highlighted_block() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        let dev = key("dev")?;
        app.logs.insert(
            dev.clone(),
            vec![
                LoggedEvent {
                    seq: 1,
                    event: AgentEvent::Prompt {
                        sent_by: "person".to_owned(),
                        text: "please draw a long icon message that wraps to the next row cleanly".to_owned(),
                    },
                },
                LoggedEvent { seq: 2, event: AgentEvent::Message { text: "agent reply".to_owned() } },
                LoggedEvent {
                    seq: 3,
                    event: AgentEvent::Prompt { sent_by: "chief".to_owned(), text: "chief prompt".to_owned() },
                },
            ],
        );
        let lines = app.transcript_entries(&dev, 20);
        let texts: Vec<String> =
            lines.iter().map(|(line, _, _)| line.spans.iter().map(|span| span.content.as_ref()).collect()).collect();
        let rule_indices: Vec<usize> = texts
            .iter()
            .enumerate()
            .filter(|(_, text)| !text.is_empty() && text.chars().all(|ch| ch == '─'))
            .map(|(index, _)| index)
            .collect();
        assert_eq!(rule_indices.len(), 2, "the person's prompt has one rule above and one below: {texts:?}");
        let start = rule_indices.first().copied().unwrap_or(0);
        let end = rule_indices.get(1).copied().unwrap_or(usize::MAX);
        assert!(start < end, "the rules frame the prompt in order");
        assert!(
            texts.get(start.saturating_add(1)..end).unwrap_or(&[]).iter().all(|text| !text.starts_with("you:")),
            "wrapped person prompt rows carry no you: prefix: {texts:?}"
        );
        for (line, _, _) in lines.get(start..=end).unwrap_or(&[]) {
            if line.spans.iter().map(|span| span.content.as_ref()).collect::<String>().chars().all(|ch| ch == '─') {
                continue;
            }
            assert_eq!(
                line.spans.iter().map(|span| span.content.chars().count()).sum::<usize>(),
                20,
                "each wrapped prompt row fills the pane width with its highlight"
            );
            assert!(
                line.spans.iter().all(|span| span.style.bg == Some(app.palette.user_bg)),
                "every cell of the wrapped prompt keeps the highlight background"
            );
        }
        let chief = texts.iter().position(|text| text.contains("chief prompt")).unwrap_or(usize::MAX);
        assert!(chief > end, "another sender's prompt is not inside the person's highlighted block: {texts:?}");
        Ok(())
    }

    #[test]
    fn transcript_message_cursor_search_and_highlight_work() -> Result<(), Box<dyn std::error::Error>> {
        let dev = key("dev")?;
        let mut app = TuiApp::new();
        app.streams.push(tui_stream_view("dev")?);
        app.logs.insert(
            dev.clone(),
            vec![
                LoggedEvent {
                    seq: 1,
                    event: AgentEvent::Prompt { sent_by: "person".to_owned(), text: "alpha first".to_owned() },
                },
                LoggedEvent { seq: 2, event: AgentEvent::Message { text: "beta needle".to_owned() } },
                LoggedEvent { seq: 3, event: AgentEvent::Message { text: "gamma needle".to_owned() } },
                LoggedEvent { seq: 4, event: AgentEvent::TurnEnded },
            ],
        );
        let _ = press(&mut app, KeyCode::Tab);
        assert_eq!(app.focus, Focus::Log);
        assert_eq!(app.message_cursor, Some(3), "entering the log starts on the last message");
        let _ = press(&mut app, KeyCode::Char('K'));
        let _ = press(&mut app, KeyCode::Char('K'));
        assert_eq!(app.message_cursor, Some(1), "K moves the message cursor up between events");
        let _ = press(&mut app, KeyCode::Char('J'));
        assert_eq!(app.message_cursor, Some(2), "J moves it down again");
        let _ = press(&mut app, KeyCode::Char('K'));

        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).expect("test terminal starts");
        terminal.draw(|frame| app.render(frame)).expect("test frame draws");
        let buffer = terminal.backend().buffer();
        let mut highlighted = false;
        for y in 0..buffer.area.height {
            let row: String = (0..buffer.area.width)
                .filter_map(|x| buffer.cell((x, y)).map(|cell| cell.symbol().to_owned()))
                .collect();
            if row.contains("beta needle") {
                highlighted = (0..buffer.area.width)
                    .any(|x| buffer.cell((x, y)).is_some_and(|cell| cell.bg == app.palette.selected_bg));
            }
        }
        assert!(highlighted, "the selected message row is highlighted");

        let _ = press(&mut app, KeyCode::Char('/'));
        assert_eq!(app.mode, Mode::Search);
        for ch in "needle".chars() {
            let _ = press(&mut app, KeyCode::Char(ch));
        }
        assert_eq!(app.search_query, "needle");
        let _ = press(&mut app, KeyCode::Enter);
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(app.message_cursor, Some(2), "search selects the next match after the cursor");
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL));
        assert_eq!(app.message_cursor, Some(1), "Ctrl+N wraps to the next match");
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
        assert_eq!(app.message_cursor, Some(2), "Ctrl+P goes to the previous match");
        let _ = press(&mut app, KeyCode::Char('/'));
        for ch in "alpha".chars() {
            let _ = press(&mut app, KeyCode::Char(ch));
        }
        let _ = press(&mut app, KeyCode::Enter);
        assert_eq!(app.message_cursor, Some(0), "search wraps across the transcript");
        let _ = press(&mut app, KeyCode::Char('/'));
        for ch in "zzz".chars() {
            let _ = press(&mut app, KeyCode::Char(ch));
        }
        let _ = press(&mut app, KeyCode::Enter);
        assert_eq!(app.message_cursor, Some(0), "a missing search does not move the cursor");
        assert!(
            app.notice.as_deref().is_some_and(|notice| notice.contains("no transcript match")),
            "a missing match is named"
        );
        Ok(())
    }

    #[test]
    fn scrolling_a_short_transcript_or_a_resized_pane_never_clips_bottom_lines()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        let dev = key("dev")?;
        app.streams.push(tui_stream_view("dev")?);
        app.logs.insert(
            dev.clone(),
            vec![
                LoggedEvent { seq: 1, event: AgentEvent::Message { text: "first line".to_owned() } },
                LoggedEvent { seq: 2, event: AgentEvent::Message { text: "middle line".to_owned() } },
                LoggedEvent { seq: 3, event: AgentEvent::Message { text: "last line".to_owned() } },
            ],
        );
        let _ = snapshot(&app, 100, 30)?;
        let _ = press(&mut app, KeyCode::Tab);
        for _ in 0..5 {
            let _ = press(&mut app, KeyCode::Char('k'));
        }
        assert_eq!(app.scroll, 0, "a transcript shorter than the pane cannot scroll up");
        let short = snapshot(&app, 100, 30)?;
        assert!(
            short.contains("first line") && short.contains("middle line") && short.contains("last line"),
            "scrolling up in a short transcript keeps every line: {short}"
        );
        assert!(!short.contains("scrolled (G tail)"), "short transcript is not marked scrolled: {short}");

        // A transcript scrolled up in a small terminal shows everything once the pane grows taller.
        let mut long = TuiApp::new();
        long.streams.push(tui_stream_view("dev")?);
        let events: Vec<LoggedEvent> = (1..=30)
            .map(|index| LoggedEvent { seq: index, event: AgentEvent::Message { text: format!("line {index:02}") } })
            .collect();
        long.logs.insert(dev, events);
        let _ = snapshot(&long, 100, 12)?;
        let _ = press(&mut long, KeyCode::Tab);
        for _ in 0..5 {
            let _ = press(&mut long, KeyCode::Char('k'));
        }
        assert!(long.scroll > 0, "the long transcript scrolls up");
        let grown = snapshot(&long, 100, 50)?;
        assert!(
            grown.contains("line 01") && grown.contains("line 30"),
            "growing past the content height shows both top and bottom without clipping: {grown}"
        );
        assert!(!grown.contains("scrolled (G tail)"), "a clamped view is not marked scrolled: {grown}");
        Ok(())
    }

    #[test]
    fn follow_tail_only_while_at_the_bottom() -> Result<(), Box<dyn std::error::Error>> {
        let dev = key("dev")?;
        let mut app = TuiApp::new();
        app.streams.push(tui_stream_view("dev")?);
        let record = |seq: u64, text: &str| {
            let seq = i64::try_from(seq).unwrap_or(i64::MAX);
            Json::object(vec![
                ("kind", Json::string("agent")),
                ("stream", Json::string("dev")),
                ("seq", Json::integer(seq)),
                (
                    "event",
                    orch_supervisor::protocol::agent_event_to_json(&AgentEvent::Message { text: text.to_owned() }),
                ),
            ])
        };
        for index in 0..30u64 {
            app.apply_event(&record(index.saturating_add(1), &format!("message {index}")));
        }
        app.logs.get_mut(&dev).map(|events| events.last().map(|logged| logged.seq));
        let _ = snapshot(&app, 100, 20)?;
        let _ = press(&mut app, KeyCode::Tab);
        assert_eq!(app.focus, Focus::Log);
        assert_eq!(app.scroll, 0, "a fresh transcript follows the tail");
        let _ = press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.scroll, 1);
        let viewport = {
            let _ = snapshot(&app, 100, 20)?;
            let lines = app.transcript_entries(&dev, 80);
            let visible = 20usize.saturating_sub(3).max(1);
            let end = lines.len().saturating_sub(app.scroll.min(lines.len()));
            let start = end.saturating_sub(visible);
            lines
                .get(start..end)
                .map(|rows| {
                    rows.iter()
                        .map(|(line, _, _)| line.spans.iter().map(|span| span.content.as_ref()).collect::<String>())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };
        app.apply_event(&record(31, "message 30"));
        assert!(app.scroll > 1, "the scrolled view is anchored, not pulled to the tail");
        let anchored = {
            let _ = snapshot(&app, 100, 20)?;
            let lines = app.transcript_entries(&dev, 80);
            let visible = 20usize.saturating_sub(3).max(1);
            let end = lines.len().saturating_sub(app.scroll.min(lines.len()));
            let start = end.saturating_sub(visible);
            lines
                .get(start..end)
                .map(|rows| {
                    rows.iter()
                        .map(|(line, _, _)| line.spans.iter().map(|span| span.content.as_ref()).collect::<String>())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };
        assert_eq!(viewport, anchored, "new events do not move the visible transcript rows");
        let indicator = snapshot(&app, 100, 20)?;
        assert!(
            indicator.contains("new line") && indicator.contains("below"),
            "the title shows how many new lines arrived below: {indicator}"
        );
        let _ = press(&mut app, KeyCode::Char('G'));
        assert_eq!(app.scroll, 0, "G returns to the tail and follows again");
        app.apply_event(&record(32, "message 31"));
        assert_eq!(app.unread_count(&dev), 0, "the tail marks new events seen");
        let _ = press(&mut app, KeyCode::Char('k'));
        assert!(app.scroll > 0);
        let before = app.scroll;
        app.apply_event(&record(33, "message 32"));
        assert!(app.scroll > before, "the scrolled view stays anchored while new events arrive");
        assert_eq!(app.unread_count(&dev), 1, "scrolled-away events stay unread while not following");
        Ok(())
    }
    #[test]
    fn raw_message_text_yanks_without_prefixes_wrapping_or_lost_newlines() -> Result<(), Box<dyn std::error::Error>> {
        let reply = AgentEvent::Message { text: "line one\nline two\n".to_owned() };
        let extracted = event_clipboard_text(&reply).ok_or("a message has clipboard text")?;
        assert_eq!(extracted.text, "line one\nline two\n", "raw newlines are kept without a prefix");
        assert!(!extracted.truncated);
        let prompt =
            event_clipboard_text(&AgentEvent::Prompt { sent_by: "person".to_owned(), text: "ask this".to_owned() })
                .ok_or("a prompt has clipboard text")?;
        assert_eq!(prompt.text, "ask this", "no `you:` prefix is copied");
        assert!(event_clipboard_text(&AgentEvent::TurnEnded).is_none(), "markers have nothing to yank");
        let long = "x".repeat(CLIPBOARD_CHAR_LIMIT.saturating_add(10));
        let bounded = event_clipboard_text(&AgentEvent::Message { text: long }).ok_or("long text still yanks")?;
        assert!(bounded.truncated, "oversized text is marked truncated");
        assert!(bounded.text.chars().count() <= CLIPBOARD_CHAR_LIMIT.saturating_add(1), "yank allocation is bounded");

        let dev = key("dev")?;
        let mut app = TuiApp::new();
        app.streams.push(tui_stream_view("dev")?);
        app.logs.insert(
            dev.clone(),
            vec![
                LoggedEvent {
                    seq: 1,
                    event: AgentEvent::Prompt { sent_by: "person".to_owned(), text: "ask\nme".to_owned() },
                },
                LoggedEvent { seq: 2, event: AgentEvent::Message { text: "first\nreply".to_owned() } },
                LoggedEvent { seq: 3, event: AgentEvent::TurnEnded },
                LoggedEvent { seq: 4, event: AgentEvent::Message { text: "last\nreply".to_owned() } },
            ],
        );
        let _ = press(&mut app, KeyCode::Tab);
        app.message_cursor = Some(1);
        let action = press(&mut app, KeyCode::Char('y')).ok_or("y returns a copy action")?;
        match action {
            Action::Copy { text, stream, label } => {
                assert_eq!(text, "first\nreply");
                assert_eq!(stream, "dev");
                assert!(
                    label.contains("message 2") && label.contains("agent reply"),
                    "label names the message: {label}"
                );
            }
            other => return Err(format!("expected a copy action, got {other:?}").into()),
        }
        let action = press(&mut app, KeyCode::Char('Y')).ok_or("Y returns a copy action")?;
        match action {
            Action::Copy { text, stream, label } => {
                assert_eq!(text, "last\nreply");
                assert_eq!(stream, "dev");
                assert!(label.contains("last agent reply"), "label names the last reply: {label}");
            }
            other => return Err(format!("expected a copy action, got {other:?}").into()),
        }
        let notice = clipboard_notice("dev", "last agent reply", 11, "OSC 52");
        assert!(
            notice.contains("`dev`") && notice.contains("last agent reply") && notice.contains("OSC 52"),
            "notice names the copied stream, message and clipboard path: {notice}"
        );
        app.message_cursor = Some(2);
        assert!(press(&mut app, KeyCode::Char('y')).is_none(), "a marker message is not copied");
        assert!(
            app.last_error.as_deref().is_some_and(|error| error.contains("has no text to yank")),
            "an empty message explains why nothing was copied"
        );
        app.logs.insert(
            dev,
            vec![LoggedEvent {
                seq: 1,
                event: AgentEvent::Prompt { sent_by: "person".to_owned(), text: "only ask".to_owned() },
            }],
        );
        assert!(press(&mut app, KeyCode::Char('Y')).is_none(), "Y needs an agent reply");
        assert!(
            app.last_error.as_deref().is_some_and(|error| error.contains("no agent reply to yank")),
            "missing reply is named"
        );
        Ok(())
    }

    #[test]
    fn osc52_encoding_and_clipboard_helper_fallback_work() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64_encode("hi\n".as_bytes()), "aGkK");
        assert_eq!(osc52_sequence("hi\n"), b"\x1b]52;c;aGkK\x07");

        let mut captured = Vec::new();
        let method = deliver_clipboard(
            "hello",
            &mut |bytes| {
                captured.extend_from_slice(bytes);
                Ok(())
            },
            Some(("false", &[])),
        )?;
        assert_eq!(method, "OSC 52", "OSC 52 is the primary clipboard path");
        assert_eq!(captured, b"\x1b]52;c;aGVsbG8=\x07");

        let temp = TempDir::new("clipboard")?;
        let output = temp.path().join("clip.txt");
        let script = format!("cat > '{}'", output.display());
        let args = vec!["-c".to_owned(), script];
        let method = deliver_clipboard(
            "helper\ntext\n",
            &mut |_| Err(std::io::Error::other("OSC 52 unavailable")),
            Some(("sh", args.as_slice())),
        )?;
        assert_eq!(method, "sh", "the helper runs when the OSC 52 write fails");
        assert_eq!(std::fs::read_to_string(&output)?, "helper\ntext\n", "the helper receives the raw text");

        let error = deliver_clipboard("nothing", &mut |_| Err(std::io::Error::other("OSC 52 unavailable")), None)
            .err()
            .ok_or("no path reports an error")?;
        assert!(error.contains("clipboard helper"), "the failure explains what is missing: {error}");
        Ok(())
    }
    fn type_chars(app: &mut TuiApp, text: &str) {
        for ch in text.chars() {
            let _ = press(app, KeyCode::Char(ch));
        }
    }

    #[test]
    fn input_drafts_history_and_target_are_per_stream() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        app.streams = vec![tui_stream_view("dev")?, tui_stream_view("qa")?, tui_stream_view("chief")?];

        let _ = press(&mut app, KeyCode::Char('i'));
        type_chars(&mut app, "draft dev");
        for _ in 0..3 {
            let _ = press(&mut app, KeyCode::Left);
        }
        assert_eq!(app.input.cursor, 6);
        let dev_input = snapshot(&app, 120, 24)?;
        assert!(dev_input.contains("to dev"), "input names the target stream: {dev_input}");
        let _ = press(&mut app, KeyCode::Esc);
        assert_eq!(app.mode, Mode::Normal);
        assert_eq!(app.input.text(), "draft dev", "leaving the prompt keeps the draft for its stream");

        let _ = press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.selected_key().map(|key| key.as_str().to_owned()), Some("qa".to_owned()));
        assert!(app.input.is_empty(), "another stream does not inherit the previous draft");
        let _ = press(&mut app, KeyCode::Char('i'));
        let qa_input = snapshot(&app, 120, 24)?;
        assert!(qa_input.contains("to qa"), "input names the new target: {qa_input}");
        type_chars(&mut app, "!echo qa");
        let _ = press(&mut app, KeyCode::Esc);

        let _ = press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.selected_key().map(|key| key.as_str().to_owned()), Some("dev".to_owned()));
        let _ = press(&mut app, KeyCode::Char('i'));
        assert_eq!(app.input.text(), "draft dev", "returning restores the stream draft");
        assert_eq!(app.input.cursor, 6, "the draft cursor position is restored too");
        app.input.set_text("!echo dev");
        let _ = press(&mut app, KeyCode::Esc);
        let _ = press(&mut app, KeyCode::Char('j'));
        let _ = press(&mut app, KeyCode::Char('i'));
        assert_eq!(app.input.text(), "!echo qa", "the ! command belongs to qa");
        let _ = press(&mut app, KeyCode::Esc);
        let _ = press(&mut app, KeyCode::Char('k'));
        let _ = press(&mut app, KeyCode::Char('i'));
        let action = press(&mut app, KeyCode::Enter).ok_or("! runs in its own stream")?;
        match action {
            Action::Request { tag: RequestTag::RunCommand(stream), command } => {
                assert_eq!(stream.as_str(), "dev");
                assert_eq!(command.get("stream").and_then(Json::as_str), Some("dev"));
                assert_eq!(command.get("text").and_then(Json::as_str), Some("echo dev"));
            }
            other => return Err(format!("expected a run_command for dev, got {other:?}").into()),
        }

        let _ = press(&mut app, KeyCode::Char(' '));
        assert_eq!(app.selected_key().map(|key| key.as_str().to_owned()), Some("chief".to_owned()));
        let _ = press(&mut app, KeyCode::Char('i'));
        let chief_input = snapshot(&app, 120, 24)?;
        let chief_target = chief_input.lines().find(|line| line.contains("to 🤖")).unwrap_or("");
        assert!(chief_target.contains("chief"), "the input target shows the chief robot icon: {chief_input}");
        let _ = press(&mut app, KeyCode::Esc);

        // Drafts survive a reconnect when the stream remains selected.
        let _ = press(&mut app, KeyCode::Char(' '));
        assert_eq!(app.selected_key().map(|key| key.as_str().to_owned()), Some("dev".to_owned()));
        let _ = press(&mut app, KeyCode::Char('i'));
        app.input.set_text("half written");
        let _ = press(&mut app, KeyCode::Esc);
        app.mark_disconnected("socket gone");
        let streams = Json::array(app.streams.iter().map(orch_supervisor::protocol::stream_view_to_json).collect());
        app.apply_response(RequestTag::ListStreams, Ok(Json::object(vec![("streams", streams)])));
        app.mark_connected();
        assert_eq!(app.input.text(), "half written", "reconnect keeps the active stream draft");

        let remaining =
            Json::array(app.streams.iter().skip(1).map(orch_supervisor::protocol::stream_view_to_json).collect());
        app.apply_response(RequestTag::ListStreams, Ok(Json::object(vec![("streams", remaining)])));
        assert_eq!(app.selected_key().map(|key| key.as_str().to_owned()), Some("qa".to_owned()));
        assert_eq!(app.input.text(), "!echo qa", "the fallback stream gets its own restored draft");
        let restored = Json::array(vec![
            orch_supervisor::protocol::stream_view_to_json(&tui_stream_view("dev")?),
            orch_supervisor::protocol::stream_view_to_json(&tui_stream_view("qa")?),
        ]);
        app.apply_response(RequestTag::ListStreams, Ok(Json::object(vec![("streams", restored)])));
        let _ = press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.selected_key().map(|key| key.as_str().to_owned()), Some("dev".to_owned()));
        assert_eq!(app.input.text(), "half written", "a temporarily missing stream keeps its draft");

        // History is per stream with a global fallback.
        let mut history = TuiApp::new();
        history.streams = vec![tui_stream_view("dev")?, tui_stream_view("qa")?];
        let _ = press(&mut history, KeyCode::Char('i'));
        history.input.set_text("dev prompt");
        let _ = press(&mut history, KeyCode::Enter);
        let _ = press(&mut history, KeyCode::Char('i'));
        history.input.set_text("dev second");
        let _ = press(&mut history, KeyCode::Enter);
        let _ = press(&mut history, KeyCode::Char('j'));
        let _ = press(&mut history, KeyCode::Char('i'));
        let _ = press(&mut history, KeyCode::Up);
        assert_eq!(history.input.text(), "dev second", "qa falls back to the global prompt history");
        let _ = press(&mut history, KeyCode::Enter);
        let _ = press(&mut history, KeyCode::Char('i'));
        history.input.set_text("qa own");
        let _ = press(&mut history, KeyCode::Enter);
        let _ = press(&mut history, KeyCode::Char('k'));
        let _ = press(&mut history, KeyCode::Char('i'));
        let _ = press(&mut history, KeyCode::Up);
        assert_eq!(history.input.text(), "dev second", "dev history comes first for dev");
        let _ = press(&mut history, KeyCode::Up);
        assert_eq!(history.input.text(), "dev prompt");
        let _ = press(&mut history, KeyCode::Up);
        assert_eq!(history.input.text(), "qa own", "global entries fill in behind the stream history");
        Ok(())
    }
    #[test]
    fn transcript_collapses_long_outputs_and_keeps_rows_aligned() -> Result<(), Box<dyn std::error::Error>> {
        let dev = key("dev")?;
        let mut app = TuiApp::new();
        app.streams.push(tui_stream_view("dev")?);
        let tool_summary = (1..=12).map(|line| format!("tool-line-{line:02}")).collect::<Vec<_>>().join("\n");
        let command_text = (1..=12).map(|line| format!("cmd-line-{line:02}\n")).collect::<String>();
        let mut events = vec![
            LoggedEvent { seq: 1, event: AgentEvent::Message { text: "intro".to_owned() } },
            LoggedEvent {
                seq: 2,
                event: AgentEvent::ToolResult { name: "bash".to_owned(), ok: true, summary: tool_summary.clone() },
            },
            LoggedEvent {
                seq: 3,
                event: AgentEvent::Command { command: "seq 12".to_owned(), exclude_from_context: true },
            },
        ];
        let lines: Vec<&str> = command_text.lines().collect();
        for (chunk_index, chunk) in lines.chunks(4).enumerate() {
            let text = chunk.iter().map(|line| format!("{line}\n")).collect::<String>();
            let chunk_index = i64::try_from(chunk_index).unwrap_or(0);
            events.push(LoggedEvent {
                seq: u64::try_from(chunk_index).unwrap_or(0).saturating_add(4),
                event: AgentEvent::CommandOutput { text },
            });
        }
        events.push(LoggedEvent { seq: 8, event: AgentEvent::Image { path: "/tmp/shot.png".to_owned() } });
        app.logs.insert(dev.clone(), events);
        let _ = press(&mut app, KeyCode::Tab);
        assert_eq!(app.focus, Focus::Log);

        let collapsed = snapshot(&app, 100, 30)?;
        assert!(
            collapsed.contains("bash ok: 12 lines — Enter expand]") && collapsed.contains(TOOL_ICON),
            "long tool result starts collapsed: {collapsed}"
        );
        assert!(
            collapsed.contains("[command output: 12 lines — Enter expand]"),
            "long command output starts collapsed: {collapsed}"
        );
        assert!(
            !collapsed.contains("tool-line-05") && !collapsed.contains("cmd-line-05"),
            "collapsed output does not flood the transcript: {collapsed}"
        );
        assert!(collapsed.contains("/tmp/shot.png"), "the image line remains after collapsed blocks: {collapsed}");

        let _ = press(&mut app, KeyCode::Char('g'));
        let _ = press(&mut app, KeyCode::Char('g'));
        let _ = press(&mut app, KeyCode::Char('J'));
        assert_eq!(app.message_cursor, Some(1));
        let _ = press(&mut app, KeyCode::Enter);
        let expanded = snapshot(&app, 100, 30)?;
        assert!(
            expanded.contains("tool-line-05") && expanded.contains("tool-line-12"),
            "Enter expands the selected long tool result: {expanded}"
        );
        assert!(
            expanded.contains("bash ok: 12 lines — Enter collapse]") && expanded.contains(TOOL_ICON),
            "header offers collapse"
        );
        let _ = press(&mut app, KeyCode::Enter);
        let collapsed_again = snapshot(&app, 100, 30)?;
        assert!(
            !collapsed_again.contains("tool-line-05") && collapsed_again.contains("Enter expand"),
            "Enter collapses it again: {collapsed_again}"
        );

        app.message_cursor = Some(4);
        let _ = press(&mut app, KeyCode::Enter);
        let command_expanded = snapshot(&app, 100, 30)?;
        assert!(
            command_expanded.contains("cmd-line-05") && command_expanded.contains("cmd-line-12"),
            "Enter expands a command output block even from a later output event: {command_expanded}"
        );
        assert!(
            command_expanded.contains("[command output: 12 lines — Enter collapse]"),
            "expanded command output shows the collapse summary: {command_expanded}"
        );
        assert!(!command_expanded.contains("tool-line-05"), "the other block stays collapsed");

        app.message_cursor = Some(1);
        let action = press(&mut app, KeyCode::Char('y')).ok_or("y copies the collapsed tool result")?;
        match action {
            Action::Copy { text, .. } => {
                assert_eq!(text, tool_summary, "yank copies the raw collapsed text, not the summary row");
            }
            other => return Err(format!("expected a copy action, got {other:?}").into()),
        }

        let aligned = snapshot(&app, 100, 30)?;
        let image_row =
            aligned.lines().position(|line| line.contains("/tmp/shot.png")).ok_or("image line is rendered")?;
        let image_row = u16::try_from(image_row)?;
        assert_eq!(app.click_at(50, image_row), Some("/tmp/shot.png".to_owned()), "image hitbox follows the rows");

        let _ = press(&mut app, KeyCode::Char('g'));
        let _ = press(&mut app, KeyCode::Char('g'));
        app.message_cursor = Some(5);
        let _ = press(&mut app, KeyCode::Enter);
        let recollapsed = snapshot(&app, 100, 30)?;
        assert!(!recollapsed.contains("cmd-line-05"), "the command block can be collapsed again: {recollapsed}");
        let image_row = recollapsed
            .lines()
            .position(|line| line.contains("/tmp/shot.png"))
            .ok_or("image line is rendered after collapsing")?;
        let image_row = u16::try_from(image_row)?;
        assert_eq!(
            app.click_at(50, image_row),
            Some("/tmp/shot.png".to_owned()),
            "image hitbox stays aligned after collapsing"
        );
        Ok(())
    }
    #[test]
    fn focus_aware_footer_and_help_overlay_render_keys_without_clipping() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        app.streams = vec![tui_stream_view("dev")?];

        let streams = snapshot(&app, 90, 24)?;
        let streams_footer = streams.lines().find(|line| line.contains("Tab/h/l focus")).ok_or("streams footer")?;
        assert!(
            streams_footer.contains("j/k select") && streams_footer.contains("? help"),
            "streams footer: {streams_footer}"
        );
        assert!(!streams_footer.contains("J/K message"), "streams footer does not list log-only keys");

        let _ = press(&mut app, KeyCode::Tab);
        let log = snapshot(&app, 90, 24)?;
        let log_footer = log.lines().find(|line| line.contains("Tab/h/l focus")).ok_or("log footer")?;
        assert!(log_footer.contains("j/k scroll") && log_footer.contains("J/K message"), "log footer: {log_footer}");
        assert!(!log_footer.contains("j/k select"), "log footer changes with focus");

        let _ = press(&mut app, KeyCode::Tab);
        let inbox = snapshot(&app, 90, 24)?;
        let inbox_footer = inbox.lines().find(|line| line.contains("Tab/h/l focus")).ok_or("inbox footer")?;
        assert!(
            inbox_footer.contains("j/k select request") && inbox_footer.contains("a allow once"),
            "permissions footer: {inbox_footer}"
        );

        let narrow = snapshot(&app, 40, 20)?;
        let narrow_footer = narrow.lines().find(|line| line.contains("Tab/h/l focus")).ok_or("narrow footer")?;
        assert!(narrow_footer.contains("j/k select request"), "the first focused hints stay visible: {narrow_footer}");
        let fitted = fit_hints(&["first", "second", "third"], 16);
        assert!(fitted.chars().count() <= 16, "fit_hints never exceeds the footer width: {fitted}");
        assert_eq!(fitted, "first · second");
        let elided = fit_hints(&["a long first segment", "second"], 8);
        assert!(elided.chars().count() <= 8 && elided.ends_with('…'), "a long first hint is elided: {elided}");

        // Mode hints replace the normal footer and are fitted to the width too.
        let _ = press(&mut app, KeyCode::Char('i'));
        let input = snapshot(&app, 60, 20)?;
        assert!(input.contains("Enter send") && input.contains("Shift+Enter/Ctrl+J newline"), "input footer: {input}");
        let _ = press(&mut app, KeyCode::Esc);
        let _ = press(&mut app, KeyCode::Char('/'));
        let search = snapshot(&app, 60, 20)?;
        assert!(search.contains("Enter search transcript"), "search footer: {search}");
        let _ = press(&mut app, KeyCode::Esc);

        // ? opens the full-screen grouped help overlay; Esc, ? and q close it.
        let _ = press(&mut app, KeyCode::Char('?'));
        assert!(app.help_overlay, "? opens the help overlay");
        let help = snapshot(&app, 110, 60)?;
        assert!(help.contains("Keyboard Help"), "help title is visible: {help}");
        assert!(help.contains("Global and panes"), "global keys are grouped: {help}");
        assert!(help.contains("Streams pane") && help.contains("Transcript pane"), "pane groups render: {help}");
        assert!(help.contains("Prompt input mode") && help.contains("Pickers"), "mode groups render: {help}");
        assert!(
            help.contains("Slash commands") && help.contains("/zoom"),
            "slash commands point at new actions: {help}"
        );
        assert!(help.contains("? help") || help.contains("?  "), "help names the overlay key: {help}");
        assert!(!help.contains("* Streams"), "help covers the whole screen: {help}");
        let _ = press(&mut app, KeyCode::Esc);
        assert!(!app.help_overlay, "Esc closes help");

        let _ = press(&mut app, KeyCode::Char('?'));
        let _ = press(&mut app, KeyCode::Char('?'));
        assert!(!app.help_overlay, "? closes help again");
        let _ = press(&mut app, KeyCode::Char('?'));
        let _ = press(&mut app, KeyCode::Char('q'));
        assert!(!app.help_overlay, "q closes help without quitting");

        // The slash menu exposes /help and the zoom command.
        let _ = press(&mut app, KeyCode::Char('i'));
        for ch in "/he".chars() {
            let _ = press(&mut app, KeyCode::Char(ch));
        }
        let menu = snapshot(&app, 120, 24)?;
        assert!(menu.contains("/help") && menu.contains("keyboard help overlay"), "slash menu lists help: {menu}");
        let _ = press(&mut app, KeyCode::Esc);
        let _ = press(&mut app, KeyCode::Esc);
        app.input.clear();
        let _ = press(&mut app, KeyCode::Char('i'));
        for ch in "/zo".chars() {
            let _ = press(&mut app, KeyCode::Char(ch));
        }
        assert!(press(&mut app, KeyCode::Enter).is_none());
        assert!(app.zoom, "/zoom toggles zoom like o");
        Ok(())
    }

    #[test]
    fn working_card_shows_reasoning_and_overlay_scrolls_and_clears_at_turn_end()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        let mut view = tui_stream_view("dev")?;
        view.status = Status::Working;
        view.reasoning = Some("first line\nsecond line".to_owned());
        app.streams = vec![view];

        let card = snapshot(&app, 100, 24)?;
        assert!(card.contains("second line"), "the working card shows the latest reasoning line: {card}");
        assert!(card.contains("thinking: second line"), "the card labels the indicator: {card}");

        assert!(press(&mut app, KeyCode::Char('v')).is_none());
        assert!(app.reasoning_overlay, "v opens the reasoning overlay");
        let overlay = snapshot(&app, 100, 24)?;
        assert!(
            overlay.contains("Live reasoning") && overlay.contains("live") && overlay.contains("first line"),
            "the overlay shows live reasoning: {overlay}"
        );
        assert!(overlay.contains("second line"), "the full reasoning buffer is visible: {overlay}");

        // Long reasoning wraps and scrolls inside the overlay.
        let long = (1..=40).map(|line| format!("thought line {line:02}")).collect::<Vec<_>>().join("\n");
        app.apply_event(&Json::object(vec![
            ("kind", Json::string("reasoning")),
            ("stream", Json::string("dev")),
            ("reasoning", Json::string(long)),
            ("finished", Json::Bool(false)),
        ]));
        let top = snapshot(&app, 100, 16)?;
        assert!(
            top.contains("thought line 01") && !top.contains("thought line 40"),
            "long reasoning starts at top: {top}"
        );
        for _ in 0..20 {
            let _ = press(&mut app, KeyCode::PageDown);
        }
        let bottom = snapshot(&app, 100, 16)?;
        assert!(
            bottom.contains("thought line 40") && !bottom.contains("thought line 01"),
            "PgDn scrolls reasoning: {bottom}"
        );
        let _ = press(&mut app, KeyCode::Esc);
        assert!(!app.reasoning_overlay, "Esc closes the reasoning overlay");

        // Turn end marks it finished and new session clears it.
        app.apply_event(&Json::object(vec![
            ("kind", Json::string("reasoning")),
            ("stream", Json::string("dev")),
            ("reasoning", Json::string("last thought")),
            ("finished", Json::Bool(true)),
        ]));
        assert!(app.streams.first().is_some_and(|view| view.reasoning_finished));
        let _ = press(&mut app, KeyCode::Char('v'));
        let finished = snapshot(&app, 100, 24)?;
        assert!(
            finished.contains("finished") && finished.contains("last thought"),
            "finished state is shown: {finished}"
        );
        let _ = press(&mut app, KeyCode::Char('q'));
        assert!(!app.reasoning_overlay, "q closes the overlay without quitting");

        // The slash command opens the same overlay; session reset clears reasoning.
        app.input.clear();
        let _ = press(&mut app, KeyCode::Char('i'));
        app.input.insert_text("/reasoning");
        assert!(press(&mut app, KeyCode::Enter).is_none());
        assert!(app.reasoning_overlay, "/reasoning opens the overlay");
        let _ = press(&mut app, KeyCode::Esc);
        app.apply_event(&Json::object(vec![("kind", Json::string("session_reset")), ("stream", Json::string("dev"))]));
        let reset = app.streams.first().ok_or("stream remains")?;
        assert_eq!(reset.reasoning, None);
        assert!(!reset.reasoning_finished);
        let _ = press(&mut app, KeyCode::Char('v'));
        let empty = snapshot(&app, 100, 24)?;
        assert!(empty.contains("no model reasoning captured"), "empty overlay is explicit: {empty}");
        Ok(())
    }

    #[test]
    fn access_overlay_renders_policy_consequence_rules_sources_shadows_and_config_path()
    -> Result<(), Box<dyn std::error::Error>> {
        use orch_supervisor::protocol::chief_access_to_json;
        use orch_supervisor::{ChiefAccess, ChiefAccessRule, PermissionRules};

        let mut app = TuiApp::new();
        app.streams = vec![tui_stream_view("chief")?];
        let _ = press(&mut app, KeyCode::Char('i'));
        app.input.insert_text("/access");
        let action = press(&mut app, KeyCode::Enter).ok_or("/access queries the supervisor")?;
        match action {
            Action::Request { tag: RequestTag::ChiefAccess, command } => {
                assert_eq!(command.get("command").and_then(Json::as_str), Some("chief_access"));
            }
            other => return Err(format!("expected chief_access request, got {other:?}").into()),
        }
        assert!(app.access_overlay, "/access opens the overlay");
        let loading = snapshot(&app, 100, 24)?;
        assert!(
            loading.contains("Chief access") && loading.contains("no chief access summary"),
            "loading state: {loading}"
        );

        let access = ChiefAccess {
            chief: Some("chief".to_owned()),
            policy: "ask".to_owned(),
            rules: vec!["never touch ~/.ssh".to_owned()],
            overrides: PermissionRules {
                allow_paths: vec!["/var/tmp/*".to_owned(), "**/.ssh/**".to_owned()],
                deny_paths: vec!["**/custom/**".to_owned()],
                allow_commands: vec!["sudo *".to_owned()],
                deny_commands: vec!["sudo *".to_owned()],
            },
            builtin: PermissionRules {
                allow_paths: vec!["*".to_owned()],
                deny_paths: vec!["**/.ssh/**".to_owned()],
                allow_commands: vec!["*".to_owned()],
                deny_commands: vec!["git reset --hard*".to_owned()],
            },
            effective: vec![
                ChiefAccessRule {
                    kind: "path".to_owned(),
                    action: "allow".to_owned(),
                    pattern: "*".to_owned(),
                    source: "built-in".to_owned(),
                    shadowed: false,
                },
                ChiefAccessRule {
                    kind: "path".to_owned(),
                    action: "allow".to_owned(),
                    pattern: "**/.ssh/**".to_owned(),
                    source: "orch.json".to_owned(),
                    shadowed: true,
                },
                ChiefAccessRule {
                    kind: "path".to_owned(),
                    action: "deny".to_owned(),
                    pattern: "**/.ssh/**".to_owned(),
                    source: "built-in".to_owned(),
                    shadowed: false,
                },
                ChiefAccessRule {
                    kind: "path".to_owned(),
                    action: "deny".to_owned(),
                    pattern: "**/custom/**".to_owned(),
                    source: "orch.json".to_owned(),
                    shadowed: false,
                },
                ChiefAccessRule {
                    kind: "command".to_owned(),
                    action: "allow".to_owned(),
                    pattern: "*".to_owned(),
                    source: "built-in".to_owned(),
                    shadowed: false,
                },
                ChiefAccessRule {
                    kind: "command".to_owned(),
                    action: "allow".to_owned(),
                    pattern: "sudo *".to_owned(),
                    source: "orch.json".to_owned(),
                    shadowed: true,
                },
                ChiefAccessRule {
                    kind: "command".to_owned(),
                    action: "deny".to_owned(),
                    pattern: "sudo *".to_owned(),
                    source: "orch.json".to_owned(),
                    shadowed: false,
                },
                ChiefAccessRule {
                    kind: "command".to_owned(),
                    action: "deny".to_owned(),
                    pattern: "git reset --hard*".to_owned(),
                    source: "built-in".to_owned(),
                    shadowed: false,
                },
            ],
            config_path: Some("/work/orch.json".to_owned()),
        };
        app.apply_response(RequestTag::ChiefAccess, Ok(chief_access_to_json(&access)));
        let shown = snapshot(&app, 100, 30)?;
        assert!(shown.contains("Chief access — policy ask"), "overlay names the mode: {shown}");
        assert!(
            shown.contains("Policy: ask") && shown.contains("may not answer permission requests itself"),
            "one-line consequence: {shown}"
        );
        assert!(
            shown.contains("Chief stream: chief") && shown.contains("Config file: /work/orch.json"),
            "config source path: {shown}"
        );
        assert!(
            shown.contains("Guidance rules") && shown.contains("never touch ~/.ssh"),
            "guidance rules render: {shown}"
        );
        assert!(shown.contains("Paths:") && shown.contains("Commands:"), "paths and commands are grouped: {shown}");
        assert!(shown.contains("[built-in]") && shown.contains("[orch.json]"), "source badges render: {shown}");
        assert!(shown.contains("(shadowed by deny)"), "shadowed allows are marked: {shown}");
        assert!(shown.contains("**/custom/**") && shown.contains("sudo *"), "allow and deny patterns render: {shown}");
        let _ = press(&mut app, KeyCode::Esc);
        assert!(!app.access_overlay, "Esc closes the access overlay");
        let _ = press(&mut app, KeyCode::Char('i'));
        app.input.clear();
        app.input.insert_text("/access");
        let _ = press(&mut app, KeyCode::Enter);
        let _ = press(&mut app, KeyCode::Char('q'));
        assert!(!app.access_overlay, "q closes the access overlay without quitting");
        Ok(())
    }

    #[test]
    fn access_overlay_edits_policy_and_rules_with_confirmation_inline_errors_and_cancel()
    -> Result<(), Box<dyn std::error::Error>> {
        use orch_supervisor::protocol::chief_access_to_json;
        use orch_supervisor::{ChiefAccess, ChiefAccessRule, PermissionRules};

        let base = ChiefAccess {
            chief: Some("chief".to_owned()),
            policy: "ask".to_owned(),
            rules: Vec::new(),
            overrides: PermissionRules {
                allow_paths: vec!["/var/tmp/*".to_owned()],
                deny_paths: vec!["**/.ssh/**".to_owned()],
                allow_commands: Vec::new(),
                deny_commands: vec!["curl *".to_owned()],
            },
            builtin: PermissionRules {
                allow_paths: vec!["*".to_owned()],
                deny_paths: vec!["**/.ssh/**".to_owned()],
                allow_commands: vec!["*".to_owned()],
                deny_commands: vec!["sudo *".to_owned()],
            },
            effective: vec![
                ChiefAccessRule {
                    kind: "path".to_owned(),
                    action: "allow".to_owned(),
                    pattern: "/var/tmp/*".to_owned(),
                    source: "orch.json".to_owned(),
                    shadowed: false,
                },
                ChiefAccessRule {
                    kind: "path".to_owned(),
                    action: "deny".to_owned(),
                    pattern: "**/.ssh/**".to_owned(),
                    source: "orch.json".to_owned(),
                    shadowed: false,
                },
            ],
            config_path: Some("/work/orch.json".to_owned()),
        };
        let mut app = TuiApp::new();
        app.streams = vec![tui_stream_view("chief")?];
        app.access = Some(base.clone());
        app.access_overlay = true;

        let shown = snapshot(&app, 110, 30)?;
        assert!(
            shown.contains("p policy")
                && shown.contains("a add")
                && shown.contains("x remove")
                && shown.contains("r reset"),
            "the overlay lists its editing keys: {shown}"
        );

        // Policy toggle asks for confirmation of the consequence and Esc restores overlay focus.
        let _ = press(&mut app, KeyCode::Char('p'));
        let confirm = snapshot(&app, 110, 30)?;
        assert!(
            confirm.contains("Change chief.permission_policy to `auto`?")
                && confirm.contains("may answer permission requests itself")
                && confirm.contains("Press y or Enter to confirm"),
            "policy confirmation shows the consequence: {confirm}"
        );
        assert!(press(&mut app, KeyCode::Esc).is_none());
        assert!(app.access_confirm.is_none() && app.access_overlay, "Esc restores overlay focus");
        let _ = press(&mut app, KeyCode::Char('p'));
        let action = press(&mut app, KeyCode::Char('y')).ok_or("y confirms the policy change")?;
        match action {
            Action::Request { tag: RequestTag::UpdateChiefAccess, command } => {
                assert_eq!(command.get("command").and_then(Json::as_str), Some("update_chief_access"));
                assert_eq!(command.get("actor").and_then(Json::as_str), Some("person"));
                assert_eq!(command.get("policy").and_then(Json::as_str), Some("auto"));
                assert!(command.get("overrides").is_none(), "policy edit leaves overrides alone");
            }
            other => return Err(format!("expected update_chief_access request, got {other:?}").into()),
        }
        assert!(app.access_dirty, "pending update is dirty");
        let dirty = snapshot(&app, 110, 30)?;
        assert!(dirty.contains("dirty:"), "dirty state is shown inline: {dirty}");
        app.apply_response(RequestTag::UpdateChiefAccess, Err("the supervisor refused the edit".to_owned()));
        assert!(app.access_error.is_some() && app.access_dirty, "error keeps the edit dirty");
        let error = snapshot(&app, 110, 30)?;
        assert!(error.contains("error: the supervisor refused the edit"), "error is shown inline: {error}");
        let mut updated = base.clone();
        updated.policy = "auto".to_owned();
        app.apply_response(RequestTag::UpdateChiefAccess, Ok(chief_access_to_json(&updated)));
        assert!(!app.access_dirty && app.access_error.is_none(), "a successful save clears dirty and error");
        assert!(snapshot(&app, 110, 30)?.contains("Chief access — policy auto"));

        // Add-rule wizard walks type -> action -> pattern with syntax hints and keeps its draft on error.
        let _ = press(&mut app, KeyCode::Char('a'));
        let start = snapshot(&app, 110, 30)?;
        assert!(
            start.contains("Add chief override rule") && start.contains("step 1/3") && start.contains("[p] path"),
            "add wizard starts at the type step: {start}"
        );
        let _ = press(&mut app, KeyCode::Char('p'));
        let action_step = snapshot(&app, 110, 30)?;
        assert!(action_step.contains("step 2/3") && action_step.contains("[a] allow"), "action step: {action_step}");
        let _ = press(&mut app, KeyCode::Char('a'));
        let pattern_step = snapshot(&app, 110, 30)?;
        assert!(
            pattern_step.contains("syntax hint: path glob") && pattern_step.contains("Pattern:"),
            "pattern step shows syntax hints: {pattern_step}"
        );
        for ch in "/tmp/scratch/*".chars() {
            let _ = press(&mut app, KeyCode::Char(ch));
        }
        let draft = snapshot(&app, 110, 30)?;
        assert!(draft.contains("/tmp/scratch/*") && draft.contains("dirty: add allow path"), "draft is dirty: {draft}");
        let action = press(&mut app, KeyCode::Enter).ok_or("Enter submits the new rule")?;
        match action {
            Action::Request { tag: RequestTag::UpdateChiefAccess, command } => {
                let overrides = command.get("overrides").ok_or("override payload")?;
                let paths = overrides
                    .get("allow")
                    .and_then(|allow| allow.get("paths"))
                    .and_then(Json::as_array)
                    .ok_or("allow paths array")?;
                assert!(paths.iter().any(|item| item.as_str() == Some("/tmp/scratch/*")));
            }
            other => return Err(format!("expected update_chief_access request, got {other:?}").into()),
        }
        assert!(app.access_wizard.as_ref().is_some_and(|wizard| wizard.pending), "wizard waits for the reply");
        app.apply_response(RequestTag::UpdateChiefAccess, Err("pattern is not allowed".to_owned()));
        let rejected = snapshot(&app, 110, 30)?;
        assert!(
            rejected.contains("error: pattern is not allowed") && rejected.contains("/tmp/scratch/*"),
            "the error stays inline without losing the draft: {rejected}"
        );
        let _ = press(&mut app, KeyCode::Esc);
        assert!(app.access_wizard.is_none() && app.access_overlay, "cancelling the wizard restores overlay focus");
        assert!(!app.access_dirty && app.access_error.is_none(), "cancel clears draft error and dirty state");

        // Remove-rule wizard and reset use the same validated update path.
        let _ = press(&mut app, KeyCode::Char('x'));
        let _ = press(&mut app, KeyCode::Char('p'));
        let _ = press(&mut app, KeyCode::Char('a'));
        let remove = snapshot(&app, 110, 30)?;
        assert!(
            remove.contains("Remove chief override rule") && remove.contains("> /var/tmp/*"),
            "remover lists rules: {remove}"
        );
        let action = press(&mut app, KeyCode::Enter).ok_or("Enter removes the selected override")?;
        match action {
            Action::Request { tag: RequestTag::UpdateChiefAccess, command } => {
                let paths = command
                    .get("overrides")
                    .and_then(|overrides| overrides.get("allow"))
                    .and_then(|allow| allow.get("paths"))
                    .and_then(Json::as_array)
                    .ok_or("allow paths array")?;
                assert!(paths.is_empty(), "the selected override rule was removed");
            }
            other => return Err(format!("expected update_chief_access request, got {other:?}").into()),
        }
        let mut removed = updated.clone();
        removed.overrides.allow_paths.clear();
        app.apply_response(RequestTag::UpdateChiefAccess, Ok(chief_access_to_json(&removed)));
        assert!(app.access_wizard.is_none(), "success closes the wizard");

        let _ = press(&mut app, KeyCode::Char('r'));
        let reset_confirm = snapshot(&app, 110, 30)?;
        assert!(
            reset_confirm.contains("Reset all chief.permission allow/deny"),
            "reset asks confirmation: {reset_confirm}"
        );
        let action = press(&mut app, KeyCode::Char('y')).ok_or("y confirms reset")?;
        match action {
            Action::Request { tag: RequestTag::UpdateChiefAccess, command } => {
                let overrides = command.get("overrides").ok_or("override payload")?;
                for (side, field) in
                    [("allow", "paths"), ("allow", "commands"), ("deny", "paths"), ("deny", "commands")]
                {
                    let list = overrides
                        .get(side)
                        .and_then(|value| value.get(field))
                        .and_then(Json::as_array)
                        .ok_or("override array")?;
                    assert!(list.is_empty(), "reset clears {side}.{field}");
                }
            }
            other => return Err(format!("expected update_chief_access request, got {other:?}").into()),
        }
        Ok(())
    }

    #[test]
    fn grouped_streams_render_ordered_headers_collapse_navigate_badges_and_attention_jumps()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        let dev_key = key("dev")?;
        let ops_key = key("ops")?;
        let mut dev = tui_stream_view("dev")?;
        dev.group = Some("core".to_owned());
        dev.status = Status::WaitingForPermission;
        dev.open_permissions = vec![PermissionRequest {
            id: "r1".to_owned(),
            title: "Run?".to_owned(),
            detail: "cargo test".to_owned(),
            options: vec!["Allow once".to_owned(), "Deny".to_owned()],
        }];
        let qa = tui_stream_view("qa")?;
        let mut feat = tui_stream_view("feat")?;
        feat.group = Some("ui".to_owned());
        feat.status = Status::Crashed;
        let mut ops = tui_stream_view("ops")?;
        ops.group = Some("core".to_owned());
        let mut chief = tui_stream_view("chief")?;
        chief.status = Status::Idle;
        app.streams = vec![dev, qa, feat, ops, chief];
        app.selected = 0;
        app.logs.insert(
            dev_key.clone(),
            vec![LoggedEvent { seq: 1, event: AgentEvent::Message { text: "dev transcript".to_owned() } }],
        );
        app.logs.insert(
            ops_key.clone(),
            vec![
                LoggedEvent { seq: 1, event: AgentEvent::Message { text: "one".to_owned() } },
                LoggedEvent { seq: 2, event: AgentEvent::Message { text: "two".to_owned() } },
            ],
        );

        let grouped = snapshot(&app, 120, 30)?;
        let left = left_panel(&grouped);
        let core_pos = left.find("core (2)").ok_or("core group header")?;
        let dev_pos = left.find("dev ·").ok_or("dev card")?;
        let ops_pos = left.find("ops ·").ok_or("ops card")?;
        let qa_pos = left.find("qa ·").ok_or("qa card")?;
        let ui_pos = left.find("ui (1)").ok_or("ui group header")?;
        let feat_pos = left.find("feat ·").ok_or("feat card")?;
        let chief_pos = left.find("chief ·").ok_or("chief card")?;
        assert!(
            core_pos < dev_pos
                && dev_pos < ops_pos
                && ops_pos < qa_pos
                && qa_pos < ui_pos
                && ui_pos < feat_pos
                && feat_pos < chief_pos,
            "groups follow first-seen order with ungrouped and chief distinct: {left}"
        );
        let core_header = left.lines().find(|line| line.contains("core (2)")).ok_or("core header line")?.to_owned();
        assert!(
            core_header.contains("! 1 perm") && core_header.contains("● 3"),
            "the group header aggregates permissions and unread badges across members: {core_header}"
        );
        let ui_header = left.lines().find(|line| line.contains("ui (1)")).ok_or("ui header line")?;
        assert!(ui_header.contains("! crashed"), "the group header aggregates crash attention: {ui_header}");

        // A highlighted header keeps the transcript of the last selected stream.
        let _ = press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.selected_group.as_deref(), Some("core"));
        assert_eq!(app.selected_key(), Some(dev_key.clone()));
        let header_selected = snapshot(&app, 120, 30)?;
        assert!(
            header_selected.contains("Stream `dev`") && header_selected.contains("dev transcript"),
            "the transcript stays on the last selected stream: {header_selected}"
        );

        // Enter collapses the group, hides members, keeps badges and does not open the prompt.
        assert!(press(&mut app, KeyCode::Enter).is_none());
        assert_eq!(app.mode, Mode::Normal, "Enter on a header toggles the group, not the prompt");
        let collapsed = snapshot(&app, 120, 30)?;
        let collapsed_left = left_panel(&collapsed);
        assert!(
            collapsed_left.contains("▸ core (2)")
                && !collapsed_left.contains("dev ·")
                && !collapsed_left.contains("ops ·"),
            "collapsing hides member rows: {collapsed_left}"
        );
        let collapsed_header =
            collapsed_left.lines().find(|line| line.contains("core (2)")).ok_or("collapsed header")?;
        assert!(
            collapsed_header.contains("! 1 perm") && collapsed_header.contains("● 3"),
            "collapsed headers keep aggregated badges: {collapsed_header}"
        );

        // Enter expands again; j moves from the header into the first member; Russian layout works.
        assert!(press(&mut app, KeyCode::Enter).is_none());
        assert_eq!(app.selected_group.as_deref(), Some("core"), "expanding keeps the header selected");
        let expanded = snapshot(&app, 120, 30)?;
        let expanded_left = left_panel(&expanded);
        assert!(expanded_left.contains("▾ core (2)") && expanded_left.contains("dev ·"), "expanding shows members");
        let _ = press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.selected_group, None, "moving down enters the first member stream");
        assert_eq!(app.selected_key(), Some(dev_key.clone()));
        let _ = press(&mut app, KeyCode::Char('л'));
        assert_eq!(app.selected_group.as_deref(), Some("core"), "Russian л moves back to the header like k");

        // Attention jump from qa expands a collapsed core group before selecting dev.
        app.streams[2].status = Status::Idle;
        app.last_seen.insert(ops_key.clone(), 2);
        let _ = press(&mut app, KeyCode::Enter);
        assert!(app.collapsed_groups.contains("core"));
        let _ = press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.selected_key(), Some(key("qa")?), "after a collapsed core header, j reaches qa");
        assert_eq!(app.selected_group, None);
        let _ = press(&mut app, KeyCode::Char(']'));
        assert!(!app.collapsed_groups.contains("core"), "attention jump expands the target group");
        assert_eq!(app.selected_group, None);
        assert_eq!(app.selected_key(), Some(dev_key.clone()), "attention jump selects the hidden member");
        let jumped = snapshot(&app, 120, 30)?;
        assert!(left_panel(&jumped).contains("▾ core (2)"), "the target group is visible after the jump");
        Ok(())
    }

    #[test]
    fn narrow_terminal_cycles_single_panes_and_zoom_expands_the_transcript() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        let dev = key("dev")?;
        app.streams = vec![tui_stream_view("dev")?];
        app.logs.insert(
            dev.clone(),
            vec![LoggedEvent { seq: 1, event: AgentEvent::Message { text: "hello from agent".to_owned() } }],
        );

        let narrow_streams = snapshot(&app, 60, 20)?;
        assert!(narrow_streams.contains("* Streams"), "narrow layout starts on the streams pane: {narrow_streams}");
        assert!(
            !narrow_streams.contains("Stream `dev`") && !narrow_streams.contains("hello from agent"),
            "narrow layout renders one pane at a time: {narrow_streams}"
        );
        assert!(!narrow_streams.contains("Permissions ("), "the inbox is not a separate band in narrow layout");

        let _ = press(&mut app, KeyCode::Tab);
        assert_eq!(app.focus, Focus::Log);
        let narrow_log = snapshot(&app, 60, 20)?;
        assert!(
            narrow_log.contains("* Stream `dev` — transcript") && narrow_log.contains("hello from agent"),
            "Tab reaches the transcript pane: {narrow_log}"
        );
        assert!(
            !narrow_log.contains("* Streams") && !narrow_log.contains("Permissions ("),
            "other panes stay hidden: {narrow_log}"
        );

        let _ = press(&mut app, KeyCode::Tab);
        assert_eq!(app.focus, Focus::Inbox);
        let narrow_inbox = snapshot(&app, 60, 20)?;
        assert!(narrow_inbox.contains("* Permissions (0)"), "Tab reaches the inbox pane: {narrow_inbox}");
        assert!(
            !narrow_inbox.contains("hello from agent"),
            "the transcript is hidden on the inbox pane: {narrow_inbox}"
        );
        let _ = press(&mut app, KeyCode::Tab);
        assert_eq!(app.focus, Focus::Streams, "Tab cycles back to streams");

        let wide = snapshot(&app, 100, 30)?;
        assert!(
            wide.contains("* Streams")
                && wide.contains("Stream `dev` — transcript")
                && wide.contains("Permissions (0)")
        );
        let _ = press(&mut app, KeyCode::Tab);
        assert_eq!(app.focus, Focus::Log);
        let _ = press(&mut app, KeyCode::Char('Z'));
        assert!(!app.zoom, "Z no longer toggles zoom so it cannot be confused with z sleep");
        let _ = press(&mut app, KeyCode::Char('o'));
        let zoomed = snapshot(&app, 100, 30)?;
        let title = zoomed.lines().find(|line| line.contains("Stream `dev` — transcript")).ok_or("zoomed title")?;
        assert!(title.starts_with('┌'), "zoomed transcript spans the full width: {zoomed}");
        assert!(
            !zoomed.contains("* Streams") && !zoomed.contains("Permissions ("),
            "zoom hides the other panes: {zoomed}"
        );
        let _ = press(&mut app, KeyCode::Char('o'));
        let restored = snapshot(&app, 100, 30)?;
        assert!(
            restored.contains("┌Streams")
                && restored.contains("* Stream `dev` — transcript")
                && restored.contains("Permissions (0)"),
            "zoom restores the split layout: {restored}"
        );
        Ok(())
    }

    #[test]
    fn inbox_grows_with_open_requests_up_to_a_cap_with_overflow() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        app.streams = vec![tui_stream_view("dev")?];
        app.mode = Mode::Search;
        let permission = |index: usize| OpenPermission {
            stream: key("dev").expect("valid key"),
            request: PermissionRequest {
                id: format!("r{index}"),
                title: format!("question-{index}"),
                detail: "details".to_owned(),
                options: vec!["Allow once".to_owned(), "Deny".to_owned()],
            },
        };
        for index in 1..=4 {
            app.permissions.push(permission(index));
        }
        let grown = snapshot(&app, 100, 30)?;
        assert!(
            grown.contains("Permissions (4)") && grown.contains("question-4"),
            "the inbox grows to show every open request: {grown}"
        );
        for index in 5..=10 {
            app.permissions.push(permission(index));
        }
        let capped = snapshot(&app, 100, 30)?;
        assert!(capped.contains("+3 more"), "overflow names how many requests are hidden: {capped}");
        assert!(capped.contains("question-7"), "requests up to the cap stay visible: {capped}");
        assert!(!capped.contains("question-8"), "requests past the cap are hidden: {capped}");
        Ok(())
    }

    #[test]
    fn supervisor_panel_shows_status_log_and_confirms_restart() -> Result<(), Box<dyn std::error::Error>> {
        let temp = TempDir::new("supervisor-panel")?;
        let log_path = temp.path().join("serve.log");
        let log_text = (1..=10).map(|line| format!("log line {line:02}\n")).collect::<String>();
        std::fs::write(&log_path, log_text)?;
        let socket = temp.path().join("orch.sock");
        let mut app = TuiApp::new();
        app.streams = vec![tui_stream_view("dev")?, tui_stream_view("qa")?];
        app.streams[0].status = Status::Working;
        app.set_supervisor_info(socket.clone(), log_path.clone(), Some(4321));

        assert!(press(&mut app, KeyCode::Char('p')).is_none());
        assert!(app.supervisor_panel, "p opens the supervisor panel");
        let panel = snapshot(&app, 120, 30)?;
        assert!(panel.contains("Supervisor"), "panel title is visible: {panel}");
        assert!(panel.contains("Connection: connected"), "panel names the connection state: {panel}");
        assert!(panel.contains(&socket.display().to_string()), "panel names the socket path: {panel}");
        assert!(panel.contains("pid 4321"), "panel shows the owned PID: {panel}");
        assert!(panel.contains(&log_path.display().to_string()), "panel names the log path: {panel}");
        assert!(panel.contains("log line 09") && panel.contains("log line 10"), "panel shows the log tail: {panel}");
        assert!(!panel.contains("log line 01"), "only the tail is shown: {panel}");
        assert!(
            panel.contains("r reload config")
                && panel.contains("R restart supervisor")
                && panel.contains("S stop supervisor"),
            "panel lists its actions: {panel}"
        );

        let action = press(&mut app, KeyCode::Char('r')).ok_or("r reloads the supervisor config")?;
        match action {
            Action::Request { tag: RequestTag::Reload, command } => {
                assert_eq!(command.get("command").and_then(Json::as_str), Some("reload"));
            }
            other => return Err(format!("expected a reload request, got {other:?}").into()),
        }
        app.apply_response(
            RequestTag::Reload,
            Ok(Json::object(vec![
                ("added", Json::array(vec![Json::string("new")])),
                ("updated", Json::array(Vec::new())),
                ("removed", Json::array(Vec::new())),
            ])),
        );
        assert!(
            app.notice.as_deref().is_some_and(|notice| notice.contains("1 added")),
            "reload result is reported: {:?}",
            app.notice
        );

        assert!(press(&mut app, KeyCode::Char('R')).is_none());
        assert!(app.confirm_restart_supervisor);
        let confirm = snapshot(&app, 120, 30)?;
        assert!(confirm.contains("Restart the supervisor?"), "restart asks for confirmation: {confirm}");
        assert!(
            confirm.contains("active stream(s) will be interrupted"),
            "confirmation warns that running turns are interrupted: {confirm}"
        );
        assert!(press(&mut app, KeyCode::Esc).is_none(), "Esc cancels a restart");
        assert!(!app.confirm_restart_supervisor);
        let _ = press(&mut app, KeyCode::Char('R'));
        let action = press(&mut app, KeyCode::Char('y')).ok_or("y confirms restart")?;
        assert!(matches!(action, Action::RestartSupervisor), "restart action is returned");

        assert!(press(&mut app, KeyCode::Char('S')).is_none());
        assert!(app.confirm_stop_supervisor);
        let stop_confirm = snapshot(&app, 120, 30)?;
        assert!(stop_confirm.contains("Stop the supervisor?"), "stop asks for confirmation: {stop_confirm}");
        assert!(
            stop_confirm.contains("supervisor stays in the background"),
            "stop warns that nothing stays running: {stop_confirm}"
        );
        assert!(press(&mut app, KeyCode::Esc).is_none(), "Esc cancels a stop");
        assert!(!app.confirm_stop_supervisor);
        let _ = press(&mut app, KeyCode::Char('S'));
        let action = press(&mut app, KeyCode::Char('y')).ok_or("y confirms stop")?;
        assert!(matches!(action, Action::StopSupervisor), "stop action is returned");

        let _ = press(&mut app, KeyCode::Esc);
        assert!(!app.supervisor_panel, "Esc closes the panel");

        app.set_supervisor_info(socket, log_path, None);
        let _ = press(&mut app, KeyCode::Char('p'));
        let attached = snapshot(&app, 120, 30)?;
        assert!(
            attached.contains("attached to an already running supervisor"),
            "an attached console says it does not own the supervisor: {attached}"
        );

        app.supervisor_panel = false;
        let _ = press(&mut app, KeyCode::Char('i'));
        app.input.insert_text("/supervisor");
        assert!(press(&mut app, KeyCode::Enter).is_none());
        assert!(app.supervisor_panel, "the /supervisor command opens the panel");
        let _ = press(&mut app, KeyCode::Esc);
        let _ = press(&mut app, KeyCode::Char('i'));
        app.input.insert_text("/stop-supervisor");
        assert!(press(&mut app, KeyCode::Enter).is_none());
        assert!(app.confirm_stop_supervisor, "/stop-supervisor asks for the same confirmation");
        let slash_confirm = snapshot(&app, 120, 30)?;
        assert!(slash_confirm.contains("Stop the supervisor?"), "slash command shows the popup: {slash_confirm}");
        let _ = press(&mut app, KeyCode::Esc);
        assert!(!app.confirm_stop_supervisor);

        app.supervisor_stopped = true;
        app.mark_disconnected("supervisor stopped");
        let stopped = snapshot(&app, 120, 30)?;
        assert!(
            stopped.contains("supervisor stopped") && stopped.contains("press p then R"),
            "the console names the stopped state instead of reconnecting blindly: {stopped}"
        );
        assert!(!stopped.contains("supervisor unavailable"), "stopped state is not shown as reconnecting: {stopped}");
        app.mark_connected();
        assert!(!app.supervisor_stopped, "reconnecting clears the stopped state");
        Ok(())
    }

    #[test]
    fn stop_supervisor_sends_shutdown_and_releases_the_socket() -> Result<(), Box<dyn std::error::Error>> {
        let temp = TempDir::new("stop")?;
        let supervisor = Arc::new(Supervisor::new()?);
        let server = SocketServer::start(temp.path().join("orch.sock"), supervisor)?;
        let socket = server.path().to_path_buf();
        assert!(SocketClient::connect(&socket).is_ok(), "the supervisor is listening before stop");
        stop_supervisor(&socket)?;
        assert!(SocketClient::connect(&socket).is_err(), "the socket is released and no supervisor keeps listening");
        drop(server);
        Ok(())
    }

    #[test]
    fn detached_supervisor_launch_logs_and_attaches_without_spawning() -> Result<(), Box<dyn std::error::Error>> {
        let temp = TempDir::new("spawn")?;
        let log = temp.path().join("serve.log");
        let mut child = spawn_detached_process(
            Path::new("/bin/sh"),
            &["-c".to_owned(), "echo launched-from-child".to_owned()],
            &log,
        )?;
        assert!(child.id() > 0, "the detached child has a pid");
        let status = child.wait()?;
        assert!(status.success(), "the detached child ran");
        let text = std::fs::read_to_string(&log)?;
        assert!(text.contains("launched-from-child"), "stdout goes to the supervisor log: {text}");

        let tail = read_log_tail(&log, 4, 1024);
        assert_eq!(tail, vec!["launched-from-child".to_owned()]);
        std::fs::write(&log, "one\ntwo\nthree\nfour\nfive\n")?;
        assert_eq!(read_log_tail(&log, 2, 1024), vec!["four".to_owned(), "five".to_owned()]);
        assert_eq!(supervisor_log_path(&temp.path().join(".orch/orch.sock")), temp.path().join(".orch/serve.log"));

        let supervisor = Arc::new(Supervisor::new()?);
        let server = SocketServer::start(temp.path().join("orch.sock"), supervisor)?;
        let attached = ensure_supervisor_running(server.path())?;
        assert!(attached.is_none(), "an existing supervisor is attached to, not spawned twice");
        Ok(())
    }
    #[test]
    fn task_sidebar_has_narrow_expanded_hidden_modes_groups_and_scrolling() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = TuiApp::new();
        app.streams.push(tui_stream_view("dev")?);
        app.streams.push(tui_stream_view("qa")?);
        let tasks = vec![
            Task {
                id: "U234".to_owned(),
                title: "First task".to_owned(),
                status: TaskStatus::Queued,
                stream: Some("dev".to_owned()),
            },
            Task {
                id: "A1".to_owned(),
                title: "Active task".to_owned(),
                status: TaskStatus::Active,
                stream: Some("dev".to_owned()),
            },
            Task {
                id: "I32".to_owned(),
                title: "Second task".to_owned(),
                status: TaskStatus::Done,
                stream: Some("qa".to_owned()),
            },
            Task {
                id: "J3".to_owned(),
                title: "Third task".to_owned(),
                status: TaskStatus::Cancelled,
                stream: Some("dev".to_owned()),
            },
            Task { id: "ADR".to_owned(), title: "Fourth task".to_owned(), status: TaskStatus::Queued, stream: None },
        ];
        app.apply_response(RequestTag::ListTasks, Ok(orch_supervisor::protocol::tasks_to_json(&tasks)));
        assert_eq!(app.tasks.len(), 5);
        assert_eq!(app.palette.task_status_color(TaskStatus::Queued), app.palette.cyan);
        assert_eq!(app.palette.task_status_color(TaskStatus::Active), app.palette.yellow);
        assert_eq!(app.palette.task_status_color(TaskStatus::Done), app.palette.green);
        assert_eq!(app.palette.task_status_color(TaskStatus::Cancelled), app.palette.red);

        let narrow = snapshot(&app, 100, 24)?;
        assert!(
            narrow.contains("Tasks") && narrow.contains("U234") && narrow.contains("I32"),
            "narrow shows ids: {narrow}"
        );
        assert!(
            narrow.contains("✓ I32") && narrow.contains("▶ A1") && narrow.contains("× J3") && narrow.contains("○ U234"),
            "narrow shows status glyphs: {narrow}"
        );
        assert!(!narrow.contains("First task"), "narrow hides titles: {narrow}");

        assert_eq!(app.focus, Focus::Streams);
        let _ = press(&mut app, KeyCode::Tab);
        assert_eq!(app.focus, Focus::Log);
        let _ = press(&mut app, KeyCode::Tab);
        assert_eq!(app.focus, Focus::Tasks, "Tab reaches the task sidebar when it is shown");
        let focused = snapshot(&app, 100, 24)?;
        assert!(focused.contains("* Tasks"), "focused sidebar is marked: {focused}");

        let _ = press(&mut app, KeyCode::Char('T'));
        assert_eq!(app.tasks_panel, TasksPanel::Expanded);
        let expanded = snapshot(&app, 100, 24)?;
        assert!(expanded.contains("Tasks (5)"), "expanded title shows the count: {expanded}");
        assert!(
            expanded.contains("First task") && expanded.contains("Active task") && expanded.contains("Third task"),
            "expanded shows titles: {expanded}"
        );
        assert!(expanded.contains("dev (3)") && expanded.contains("qa (1)"), "stream groups show counts: {expanded}");
        let dev_group = expanded.find("dev (3)").ok_or("missing dev group")?;
        let qa_group = expanded.find("qa (1)").ok_or("missing qa group")?;
        let adr_task = expanded.find("ADR").ok_or("missing ADR task")?;
        assert!(dev_group < qa_group && qa_group < adr_task, "groups follow first task appearance: {expanded}");
        let first = expanded.find("First task").ok_or("missing first task")?;
        let third = expanded.find("Third task").ok_or("missing third task")?;
        assert!(first < third, "tasks keep their order inside a group: {expanded}");

        let _ = press(&mut app, KeyCode::Char('T'));
        assert_eq!(app.tasks_panel, TasksPanel::Hidden);
        assert_eq!(app.focus, Focus::Streams, "hiding the sidebar leaves a visible focus");
        let hidden = snapshot(&app, 100, 24)?;
        assert!(!hidden.contains("Tasks") && !hidden.contains("First task"), "hidden sidebar is gone: {hidden}");
        let _ = press(&mut app, KeyCode::Char('T'));
        assert_eq!(app.tasks_panel, TasksPanel::Narrow);
        let shown = snapshot(&app, 100, 24)?;
        assert!(shown.contains("Tasks") && shown.contains("U234"), "the sidebar comes back narrow: {shown}");

        let _ = press(&mut app, KeyCode::Char('i'));
        app.input.insert_text("/tasks expanded");
        assert!(press(&mut app, KeyCode::Enter).is_none());
        assert_eq!(app.tasks_panel, TasksPanel::Expanded, "/tasks expanded sets the mode");
        let _ = press(&mut app, KeyCode::Char('i'));
        app.input.insert_text("/tasks hidden");
        assert!(press(&mut app, KeyCode::Enter).is_none());
        assert_eq!(app.tasks_panel, TasksPanel::Hidden, "/tasks hidden hides the sidebar");
        let _ = press(&mut app, KeyCode::Char('i'));
        app.input.insert_text("/tasks");
        assert!(press(&mut app, KeyCode::Enter).is_none());
        assert_eq!(app.tasks_panel, TasksPanel::Narrow, "/tasks cycles hidden -> narrow");

        let mut long = Vec::new();
        for index in 0..60 {
            long.push(Task {
                id: format!("T{index:02}"),
                title: format!("Long task {index}"),
                status: TaskStatus::Queued,
                stream: Some((if index % 2 == 0 { "dev" } else { "qa" }).to_owned()),
            });
        }
        app.set_tasks(long);
        app.tasks_panel = TasksPanel::Expanded;
        let _ = snapshot(&app, 100, 16)?;
        let limit = app.tasks_scroll_limit.get();
        assert!(limit > 0, "a long task list scrolls in a short terminal");
        app.focus = Focus::Tasks;
        let _ = press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.tasks_scroll, 1, "j scrolls the task list down");
        let _ = press(&mut app, KeyCode::Char('G'));
        assert_eq!(app.tasks_scroll, limit, "G jumps to the bottom of the task list");
        let _ = press(&mut app, KeyCode::Char('g'));
        let _ = press(&mut app, KeyCode::Char('g'));
        assert_eq!(app.tasks_scroll, 0, "gg jumps to the top of the task list");
        let _ = press(&mut app, KeyCode::PageDown);
        assert_eq!(app.tasks_scroll, 10.min(limit), "PgDn pages through tasks");

        let event = Json::object(vec![
            ("type", Json::string("event")),
            ("kind", Json::string("tasks")),
            (
                "tasks",
                Json::array(vec![orch_supervisor::protocol::task_to_json(&Task {
                    id: "ONLY".to_owned(),
                    title: "From event".to_owned(),
                    status: TaskStatus::Done,
                    stream: Some("dev".to_owned()),
                })]),
            ),
        ]);
        app.apply_event(&event);
        assert_eq!(app.tasks.len(), 1);
        assert_eq!(app.tasks.first().map(|task| task.id.as_str()), Some("ONLY"));
        Ok(())
    }

    #[test]
    fn shift_plus_and_minus_resize_the_focused_side_pane_with_clamped_bounds() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut app = TuiApp::new();
        app.streams.push(tui_stream_view("dev")?);
        assert_eq!(app.streams_percent(), STREAMS_DEFAULT_PERCENT);
        let before = snapshot(&app, 100, 24)?;
        let before_edge = before
            .lines()
            .find(|line| line.contains("Streams"))
            .and_then(|line| line.find('┐'))
            .ok_or("streams pane top border")?;
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('+'), KeyModifiers::SHIFT));
        assert_eq!(app.streams_percent(), STREAMS_DEFAULT_PERCENT + STREAMS_WIDTH_STEP);
        let wider = snapshot(&app, 100, 24)?;
        let wider_edge = wider
            .lines()
            .find(|line| line.contains("Streams"))
            .and_then(|line| line.find('┐'))
            .ok_or("widened streams pane top border")?;
        assert!(wider_edge > before_edge, "Shift + widens the streams pane: {wider}");

        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('_'), KeyModifiers::SHIFT));
        assert_eq!(app.streams_percent(), STREAMS_DEFAULT_PERCENT, "Shift - narrows it back");
        let _ = press(&mut app, KeyCode::Char('-'));
        assert_eq!(app.streams_percent(), STREAMS_DEFAULT_PERCENT - STREAMS_WIDTH_STEP);

        for _ in 0..100 {
            let _ = press(&mut app, KeyCode::Char('-'));
        }
        assert_eq!(app.streams_percent(), STREAMS_MIN_PERCENT, "the streams pane keeps its minimum width");
        for _ in 0..100 {
            let _ = press(&mut app, KeyCode::Char('+'));
        }
        assert_eq!(app.streams_percent(), STREAMS_MAX_PERCENT, "the streams pane keeps its maximum width");
        for _ in 0..100 {
            let _ = press(&mut app, KeyCode::Char('='));
        }
        assert_eq!(app.streams_percent(), STREAMS_MAX_PERCENT, "clamped at the top");

        let mut with_tasks = TuiApp::new();
        with_tasks.streams.push(tui_stream_view("dev")?);
        with_tasks.set_tasks(vec![Task {
            id: "U234".to_owned(),
            title: "Task".to_owned(),
            status: TaskStatus::Active,
            stream: Some("dev".to_owned()),
        }]);
        assert_eq!(
            with_tasks.streams_percent(),
            STREAMS_DEFAULT_WITH_TASKS_PERCENT,
            "the default with the task sidebar visible stays as before"
        );
        with_tasks.tasks_panel = TasksPanel::Expanded;
        let _ = snapshot(&with_tasks, 100, 24)?;
        assert_eq!(with_tasks.tasks_width(), 33, "expanded default is a third of the terminal");
        with_tasks.focus = Focus::Tasks;
        let before_tasks = snapshot(&with_tasks, 100, 24)?;
        let before_tasks_x = before_tasks
            .lines()
            .find(|line| line.contains("* Tasks"))
            .and_then(|line| line.find("* Tasks"))
            .ok_or("task sidebar title")?;
        let streams_before_tasks = with_tasks.streams_percent();
        let _ = with_tasks.handle_key(KeyEvent::new(KeyCode::Char('+'), KeyModifiers::SHIFT));
        assert_eq!(with_tasks.tasks_width(), 35, "Shift + widens the focused task sidebar");
        assert_eq!(with_tasks.streams_percent(), streams_before_tasks, "the streams width stays untouched");
        let after_tasks = snapshot(&with_tasks, 100, 24)?;
        let after_tasks_x = after_tasks
            .lines()
            .find(|line| line.contains("* Tasks"))
            .and_then(|line| line.find("* Tasks"))
            .ok_or("widened task sidebar title")?;
        assert!(after_tasks_x < before_tasks_x, "the wider task sidebar starts further left: {after_tasks}");
        let _ = with_tasks.handle_key(KeyEvent::new(KeyCode::Char('_'), KeyModifiers::SHIFT));
        assert_eq!(with_tasks.tasks_width(), 33, "Shift - narrows the focused task sidebar back");
        for _ in 0..100 {
            let _ = press(&mut with_tasks, KeyCode::Char('-'));
        }
        assert_eq!(with_tasks.tasks_width(), TASKS_MIN_WIDTH, "the task sidebar keeps its minimum width");
        for _ in 0..100 {
            let _ = press(&mut with_tasks, KeyCode::Char('+'));
        }
        assert_eq!(with_tasks.tasks_width(), TASKS_MAX_WIDTH, "the task sidebar keeps its maximum width");
        let _ = snapshot(&with_tasks, 80, 24)?;
        let _ = press(&mut with_tasks, KeyCode::Char('+'));
        assert_eq!(with_tasks.tasks_width(), TASKS_MAX_WIDTH, "the stored width is clamped by the terminal");
        Ok(())
    }
}
