//! A plan gate for agent-driven projects.
//!
//! A project keeps its plan in three files: `plan/STATUS.md` with exactly one `STATE:` line,
//! `plan/BACKLOG.md` with `## Now`, `## Next` and `## Done` sections, and `plan/SESSION.md` while a
//! task is in progress; `plan/notes/<ID>.md` holds the research note of one task. A project whose
//! work runs in several checkouts declares them beside the state line ([`Streams`]), and each one
//! keeps its own note (`plan/SESSION.agent.md` and the like) beside the primary's. This crate parses
//! them, checks that they agree with each other and with the files they name, renders the block a
//! session starts from, and prints one task in full — its fields, map rows, notes, debt, questions
//! and the session fields — so a host need not grep the plan files. It changes nothing by itself:
//! [`edit`] splices the lines a command owns and [`check_text`] validates the result before a host
//! writes it.

#![forbid(unsafe_code)]
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unimplemented,
    clippy::todo,
    clippy::unreachable
)]
//!
//! It has no dependencies and no knowledge of any product: the inputs are text, the filesystem and
//! `git`. [`check`] does all of it, [`analyze`] is the pure part, and [`Git`] is the injection point
//! for tests or for a host that already knows the repository.
//!
//! ```no_run
//! # use std::path::Path;
//! match state_contract::check(Path::new(".")) {
//!     Ok(summary) => println!("{}", state_contract::render(&summary)),
//!     Err(violations) => {
//!         for violation in violations {
//!             eprintln!("error: {violation}");
//!         }
//!     }
//! }
//! ```

pub mod cli;
mod dashboard;
pub mod edit;
mod git;
mod notes;
mod parse;
mod section;
mod status;
pub mod streams;
mod task;
mod validate;

use std::path::Path;

pub use cli::{Command, Config, Global};
pub use dashboard::{DashboardOptions, dashboard, dashboard_with};
pub use git::{Git, ProcessGit};
pub use notes::{
    CLOSED_TAG, MAX_NOTE_LINES, closed, closed_at, closed_in, closed_line, note, note_path, without_closed,
};
pub use parse::parse_backlog;
pub use section::{Section, Style, sections, wrap};
pub use status::{render, render_with_detail};
pub use streams::{NOTE, PRIMARY, STREAMS_PREFIX, Stream, Streams};
pub use task::{
    Closed, RelatedNote, TaskOptions, TaskView, task, task_sections, task_view, task_view_with, task_with, touches,
};
pub use validate::{MAX_SESSION_LINES, MAX_STATUS_LINES, README_RULE, analyze, analyze_with};

/// What the plan files say right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Summary {
    /// The `STATE:` fields.
    pub state: State,
    /// Backlog tasks, in file order.
    pub tasks: Vec<Task>,
    /// Every declared stream, the primary first: one row per checkout the plan knows about.
    pub streams: Vec<StreamState>,
    /// The tasks a stream closed in its own checkout, `id` → the commit, which the primary's
    /// `task close` folds into the backlog (ADR 0285).
    pub closed: std::collections::BTreeMap<String, String>,
    /// The `HEAD` commit, filled in by whichever caller resolved it; `None` outside a checkout.
    pub head: Option<String>,
    /// The branch that commit is on, filled in like [`Summary::head`]; `None` when `HEAD` is detached.
    pub branch: Option<String>,
    /// Whether the session looks cut short: `doing`, a note with open steps, and commits past `base`.
    pub interrupted: bool,
}

impl Summary {
    /// The stream this checkout is, when its branch is `stream/<key>` of a stream the plan declares.
    ///
    /// The checkouts beside the primary are named that way, and a checkout that is not one of them —
    /// the primary on its own branch, a detached `HEAD`, a plan read outside a repository — answers
    /// `None`, which leaves every rule that asks about a stream exactly as it was.
    pub fn stream_checkout(&self) -> Option<&StreamState> {
        let key = self.branch.as_deref()?.trim().strip_prefix("stream/")?;
        self.streams.iter().find(|stream| !stream.primary && stream.key == key)
    }

    /// The primary stream: the plan's own checkout, whose task `STATE:` names.
    pub fn primary(&self) -> Option<&StreamState> {
        self.streams.iter().find(|stream| stream.primary)
    }

    /// The stream that works `id`, by the live task each stream holds.
    pub fn stream_of(&self, id: &str) -> Option<&StreamState> {
        self.streams.iter().find(|stream| stream.live.as_deref() == Some(id))
    }

    /// The parsed note a task's own stream keeps, when that note is about the task.
    pub fn note_of(&self, id: &str) -> Option<&Session> {
        self.stream_of(id)?.session.as_ref()
    }

    /// The streams beside the primary that are working a task.
    pub fn others_working(&self) -> impl Iterator<Item = &StreamState> {
        self.streams.iter().filter(|stream| !stream.primary && stream.live.is_some())
    }
}

/// One stream as the plan holds it right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamState {
    /// The stream's key: `app`, `agent`, `catalog`, `prototypes`.
    pub key: String,
    /// Whether this is the primary stream, whose task `STATE: task=` schedules.
    pub primary: bool,
    /// The `[~]` task of this stream, when it is working one.
    pub live: Option<String>,
    /// The note this stream keeps: `plan/SESSION.md`, `plan/SESSION.agent.md`.
    pub note_path: String,
    /// The parsed note, when the file exists.
    pub session: Option<Session>,
}

/// The parts of a `plan/SESSION*.md` note a fresh session resumes from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Session {
    /// `task:` — the task the note is about.
    pub task: Option<String>,
    /// `goal:` — the user-visible result, in one sentence.
    pub goal: Option<String>,
    /// `now:` — the exact sub-step in progress.
    pub now: Option<String>,
    /// `blocked:` — what the session waits for, or `nothing`.
    pub blocked: Option<String>,
    /// `run:` — the command that reproduces the current state.
    pub run: Option<String>,
    /// `resume:` — the first action a fresh session takes.
    pub resume: Option<String>,
}

/// The parsed `STATE:` line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    /// Milestone, for example `M7`.
    pub milestone: String,
    /// The phase inside the milestone, when the project has one.
    pub phase: Option<String>,
    /// The task id that is current, for example `A3`, or [`NO_TASK`] when the order is empty.
    pub task: String,
    /// `idle` or `doing`.
    pub status: String,
    /// The commit the plan describes; `HEAD` while the plan edit itself is uncommitted.
    pub base: String,
    /// The last update date.
    pub updated: String,
}

/// The `task=` value of a plan whose work order is empty: no task is scheduled.
pub const NO_TASK: &str = "-";

/// What `## Next` must say while no task is scheduled, so a fresh session reads the empty order
/// instead of looking for a task id that is not there. The session-start block opens with the same
/// sentence ([`render`]), so the two cannot drift apart.
pub const NOTHING_SCHEDULED: &str = "Nothing is scheduled";

impl State {
    /// The task this line schedules, or `None` when the order is empty.
    pub fn current(&self) -> Option<&str> {
        (self.task != NO_TASK).then_some(self.task.as_str())
    }
}

/// One backlog line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    /// Stable id, for example `A3`.
    pub id: String,
    /// `open`, `doing` or `done`.
    pub status: TaskStatus,
    /// The `## ` section the line sits in, without the hashes: `Now`, `Next`, `Done`.
    pub section: String,
    /// The whole entry, continuation lines joined into one: what a reader quotes.
    pub text: String,
    /// The opening sentence, before the first labelled field — the line a dashboard shows.
    pub lead: String,
    /// The labelled parts of the entry, in file order: `Rules`, `Why`, `Shape`, `Done`, `Commits`.
    pub fields: Vec<Field>,
    /// The `files:` hint, when the line has one.
    pub files: Option<String>,
    /// The `files:` hint split into paths, in the order it names them.
    pub paths: Vec<String>,
}

/// One labelled part of a backlog entry, for example `Why: …`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    /// The label as the entry spells it, in its canonical form: `Rules`, `Why`, `Shape`, `Done`,
    /// `Commits`.
    pub label: String,
    /// The text after the label, up to the next label.
    pub body: String,
}

impl Task {
    /// The body of the field with this label, if the entry carries one.
    pub fn field(&self, label: &str) -> Option<&str> {
        self.fields.iter().find(|field| field.label.eq_ignore_ascii_case(label)).map(|field| field.body.as_str())
    }
}

/// The state of one backlog task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskStatus {
    /// `[ ]`
    Open,
    /// `[~]`
    Doing,
    /// `[x]`
    Done,
}

impl TaskStatus {
    /// The marker as it appears in the file.
    pub const fn marker(self) -> &'static str {
        match self {
            Self::Open => "[ ]",
            Self::Doing => "[~]",
            Self::Done => "[x]",
        }
    }
}

/// Reads the plan files under `root`, checks them and returns what they say.
///
/// A single error vector holds every violation, so a caller can print all of them in one run; each
/// message is a complete sentence meant for the user.
pub fn check(root: &Path) -> Result<Summary, Vec<String>> {
    check_with(root, &ProcessGit::new(root))
}

/// The stream a checkout serves, when its branch is a declared one beside the plan's own.
///
/// The branch names the checkout — a worktree of `stream/<key>` — and the `STREAMS:` line of
/// `plan/STATUS.md` names the key. A branch that neither starts with `stream/` nor is declared — the
/// primary on `dev`, a detached `HEAD`, a plan read outside a repository — answers `None`, which
/// leaves every rule that asks about a stream exactly as it was. The tool's version of the rule is
/// AGENTS.md §6.2: `plan/`'s shared files have one writer, and a stream checkout owns its own session
/// note and research notes, and keeps its own task's state in them (P26, ADR 0285).
pub fn stream_checkout(root: &Path, git: &dyn Git) -> Option<String> {
    let branch = git.branch()?;
    let key = branch.trim().strip_prefix("stream/")?;
    let status = std::fs::read_to_string(root.join("plan/STATUS.md")).ok()?;
    let streams = Streams::parse(&status).ok()?;
    streams.iter().find(|stream| !stream.is_primary() && stream.key == key).map(|stream| stream.key.clone())
}

/// [`check`] with the git facts supplied by `git`, so tests need no repository.
pub fn check_with(root: &Path, git: &dyn Git) -> Result<Summary, Vec<String>> {
    let status = read(&root.join("plan/STATUS.md"), "plan/STATUS.md")?;
    let backlog = read(&root.join("plan/BACKLOG.md"), "plan/BACKLOG.md")?;
    // The declaration names the notes before they are read, so a plan's own text decides which files
    // belong to it; a note nothing declares is reported instead of ignored.
    let streams = Streams::parse(&status)?;
    let mut sessions: Vec<(String, String)> = Vec::new();
    for path in streams.notes() {
        match std::fs::read_to_string(root.join(&path)) {
            Ok(text) => sessions.push((path, text)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(vec![format!("cannot read `{path}`: {error}")]),
        }
    }
    let stray = stray_note_violations(root, &streams);
    if !stray.is_empty() {
        return Err(stray);
    }
    let plan = PlanText { status: &status, backlog: &backlog, sessions: &sessions, notes: None, references: None };
    check_text(root, &plan, git)
}

/// A plan as text, for a writer that has not written it yet.
///
/// Everything the gate needs from the filesystem — the README, the paths a `files:` hint names, the
/// commits and the base — still comes from `root`; only the plan files come from the caller.
pub struct PlanText<'a> {
    /// `plan/STATUS.md`.
    pub status: &'a str,
    /// `plan/BACKLOG.md`.
    pub backlog: &'a str,
    /// The session notes the plan has, as `(path, text)`; empty when no stream is working.
    pub sessions: &'a [(String, String)],
    /// `plan/notes/` as `(file name, text)`, when the caller changed it; `None` reads the disk.
    pub notes: Option<&'a [(String, String)]>,
    /// The reference files the change writes, as `(path, text)`; a path supplied here is checked as
    /// it will be, and only a path the change leaves alone is read from the disk (P27).
    pub references: Option<&'a [(String, String)]>,
}

/// Checks a plan given as text against the workspace under `root`: the same rules [`check_with`]
/// applies, with the plan files supplied instead of read.
pub fn check_text(root: &Path, plan: &PlanText<'_>, git: &dyn Git) -> Result<Summary, Vec<String>> {
    let mut violations = Vec::new();
    // A stream closes its task in the note it owns, because the backlog has one writer; the gate
    // reads those lines as the closes they are, so the stream's own tree is consistent before the
    // merge and the primary's `task close` is the only thing that touches the shared files.
    let closed = match plan.notes {
        Some(notes) => notes::closed_in(notes),
        None => notes::closed(root),
    };
    let mut summary = match analyze_with(plan.status, plan.backlog, plan.sessions, &closed) {
        Ok(summary) => Some(summary),
        Err(errors) => {
            violations.extend(errors);
            None
        }
    };
    if let Some(summary) = summary.as_mut() {
        // One git call answers both the `base` rule and the head line the block prints.
        summary.head = git.head();
        summary.branch = git.branch();
        let primary = summary.primary().map(|stream| stream.note_path.clone()).unwrap_or_else(|| NOTE.to_owned());
        let primary_note = note_text(plan, &primary);
        summary.interrupted = session_interrupted(&summary.state, primary_note, summary.head.as_deref(), git);
        violations.extend(workspace_violations(root, summary, git, plan.notes));
        // The reference files are the plan too: a stale map row or an undeclared debt tag rots it.
        // The text the change writes wins over the copy on disk, so a `file` write is checked
        // against the tree it produces rather than the one it replaces (P27).
        if let Some(map) = reference_text(plan, root, "plan/map.md") {
            violations.extend(validate::map_violations(&map, |path| root.join(path).exists()));
        }
        if let Some(debt) = reference_text(plan, root, "plan/debt.md") {
            violations.extend(validate::debt_violations(&debt));
            violations.extend(validate::reference_violations("plan/debt.md", &debt));
        }
        if let Some(questions) = reference_text(plan, root, "plan/questions.md") {
            violations.extend(validate::reference_violations("plan/questions.md", &questions));
        }
    }
    match std::fs::read_to_string(root.join("README.md")) {
        Ok(readme) => violations.extend(validate::readme_violations(&readme)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => violations.push(format!("cannot read `README.md`: {error}")),
    }
    match summary {
        Some(summary) if violations.is_empty() => Ok(summary),
        _ => Err(violations),
    }
}

/// The session-start block for `root`, or the violations that prevent one.
pub fn status(root: &Path) -> Result<String, Vec<String>> {
    status_with(root, &ProcessGit::new(root))
}

/// [`status`] with the git facts supplied by `git`.
pub fn status_with(root: &Path, git: &dyn Git) -> Result<String, Vec<String>> {
    status_with_detail(root, git, None)
}

/// [`status_with`] plus the command a host points at for the full task, for example
/// `cargo xtask task`: the block names it once, under the current task, instead of printing the
/// whole entry. `None` prints no hint, for a project without a task command.
pub fn status_with_detail(root: &Path, git: &dyn Git, detail: Option<&str>) -> Result<String, Vec<String>> {
    check_with(root, git).map(|summary| status::render_with_detail(&summary, detail))
}

fn read(path: &Path, name: &str) -> Result<String, Vec<String>> {
    std::fs::read_to_string(path).map_err(|error| vec![format!("cannot read `{name}`: {error}")])
}

/// The text of one stream's note as the plan being checked holds it.
fn note_text<'a>(plan: &'a PlanText<'_>, path: &str) -> Option<&'a str> {
    plan.sessions.iter().find(|(note, _)| note == path).map(|(_, text)| text.as_str())
}

/// One reference file as the plan being checked holds it: the text the change supplies, or the disk's.
fn reference_text(plan: &PlanText<'_>, root: &Path, path: &str) -> Option<String> {
    if let Some((_, text)) = plan.references.and_then(|files| files.iter().find(|(candidate, _)| candidate == path)) {
        return Some(text.clone());
    }
    std::fs::read_to_string(root.join(path)).ok()
}

/// A note file in `plan/` that no stream declares: a renamed stream leaves one behind, and a plan
/// that ignores it keeps a second, stale record of work nobody is doing.
fn stray_note_violations(root: &Path, streams: &Streams) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(root.join("plan")) else { return Vec::new() };
    let declared = streams.notes();
    let mut stray: Vec<String> = entries
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.starts_with("SESSION.") && name.ends_with(".md") && name != "SESSION.template.md")
        .map(|name| format!("plan/{name}"))
        .filter(|path| !declared.contains(path))
        .collect();
    stray.sort();
    stray
        .into_iter()
        .map(|path| {
            format!(
                "`{path}` is a session note no stream declares; the notes are {} — name the stream in \
                 `{STREAMS_PREFIX}` or delete the file",
                declared.join(", ")
            )
        })
        .collect()
}

/// Whether the session looks cut short: work was running, the plan edit rides on commits past the
/// `base`, and the note still has an open step. One definition, two readers — the status block and
/// the dashboard flag.
pub(crate) fn session_interrupted(state: &State, session: Option<&str>, head: Option<&str>, git: &dyn Git) -> bool {
    if state.status != "doing" {
        return false;
    }
    let (Some(session), Some(head)) = (session, head) else { return false };
    if state.base == head || !git.is_ancestor(&state.base, head) {
        return false;
    }
    has_open_steps(session)
}

/// Whether the `steps:` block of a session note still lists `[ ]` items.
fn has_open_steps(session: &str) -> bool {
    let mut in_steps = false;
    for line in session.lines() {
        let trimmed = line.trim();
        if trimmed.ends_with("steps:") {
            in_steps = true;
            continue;
        }
        if in_steps {
            if trimmed.is_empty() {
                break;
            }
            if !line.starts_with([' ', '\t']) && !trimmed.starts_with("[ ]") && !trimmed.starts_with("[x]") {
                break;
            }
            if trimmed.starts_with("[ ]") {
                return true;
            }
        }
    }
    false
}

/// Checks what only the filesystem and git can answer: the hinted paths and the `base` commit.
///
/// `notes` is the notes directory as it would be after a writer's change; `None` reads the disk.
fn workspace_violations(
    root: &Path,
    summary: &Summary,
    git: &dyn Git,
    notes: Option<&[(String, String)]>,
) -> Vec<String> {
    let mut violations = match notes {
        Some(notes) => notes::note_violations_in(notes, &summary.tasks),
        None => notes::note_violations(root, &summary.tasks),
    };

    // Every hint, the closed ones included: a later move deletes the file the entry names, and a
    // plan whose history points nowhere sends the reader to a dead end.
    for task in &summary.tasks {
        let Some(hint) = &task.files else { continue };
        for path in parse::missing_paths(hint, |path| root.join(path).exists()) {
            violations
                .push(format!("backlog task {} hints at `{path}` in `files:`, but that path does not exist", task.id));
        }
    }

    // A close a stream recorded in its note names the commit it landed at: a line whose hash is not
    // in the repository is a note about a tree this checkout does not have.
    for (id, hash) in &summary.closed {
        if !hash.chars().all(|c| c.is_ascii_hexdigit()) {
            violations.push(format!("`plan/notes/{id}.md` closes task {id} at `{hash}`, which is not a hash"));
        } else if !git.commit_exists(hash) {
            violations.push(format!(
                "`plan/notes/{id}.md` closes task {id} at `{hash}`, which is not a commit in this repository"
            ));
        }
    }

    for task in summary.tasks.iter().filter(|task| task.status == TaskStatus::Done) {
        let Some(hash) = task.text.rsplit('`').nth(1) else {
            violations.push(format!("backlog task {} is done without a commit hash", task.id));
            continue;
        };
        if !hash.chars().all(|c| c.is_ascii_hexdigit()) {
            violations.push(format!("backlog task {} names `{hash}` as its commit, which is not a hash", task.id));
        } else if !git.commit_exists(hash) {
            violations.push(format!("backlog task {} names commit `{hash}`, which is not in this repository", task.id));
        }
    }

    let head = summary.head.as_deref();
    let base = summary.state.base.as_str();
    let exists = git.commit_exists(base);
    let ancestor = head.is_some_and(|head| git.is_ancestor(base, head));
    if let Some(violation) = validate::base_violation(base, head, exists, ancestor) {
        violations.push(violation);
    } else {
        if let Some(violation) =
            validate::updated_base_violation(&summary.state.updated, base, git.commit_date(base).as_deref())
        {
            // Only a base that resolves can have a date; an unknown base already has its own error.
            violations.push(violation);
        }
        violations.extend(base_freshness(summary, git));
    }

    if let Some(decisions) = decision_numbers(&root.join(DECISIONS)) {
        violations.extend(validate::adr_cite_violations(&summary.tasks, &decisions));
    }

    violations
}

/// Where the architecture decisions live, when the project does not rename them.
const DECISIONS: &str = "docs/decisions";

/// The decision numbers a directory holds, or `None` when there is no such directory.
fn decision_numbers(directory: &Path) -> Option<Vec<String>> {
    let entries = std::fs::read_dir(directory).ok()?;
    let mut numbers: Vec<String> = entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str().and_then(|name| name.split('-').next().map(str::to_owned)))
        .filter(|number| number.len() == 4 && number.chars().all(|ch| ch.is_ascii_digit()))
        .collect();
    numbers.sort();
    Some(numbers)
}

/// `state=idle` means the plan describes the checkout: `base` may lag `HEAD` only by commits that
/// touched `plan/` and nothing else, which is how a plan edit rides on top of the tree it describes.
///
/// A plan whose `base` sits a hundred commits back is green and useless: its prose describes a tree
/// nobody can check out, and the reader has no way to tell. While a task runs (`state=doing`) the
/// code moves ahead of the plan on purpose, so the rule stays out of the way.
fn base_freshness(summary: &Summary, git: &dyn Git) -> Vec<String> {
    let (Some(head), "idle") = (summary.head.as_deref(), summary.state.status.as_str()) else {
        return Vec::new();
    };
    let base = summary.state.base.as_str();
    if base == head {
        return Vec::new();
    }
    // The rule is the primary checkout's: it says an idle plan describes the tree that checkout has.
    // A stream worktree holds that stream's own commits and is forbidden to write `plan/`, so its lag
    // is the design and not a defect; the primary judges it after the merge, and until then this
    // checkout could only be told to write a file it must not touch (P23).
    if summary.stream_checkout().is_some() {
        return Vec::new();
    }
    let Some(paths) = git.changed(base, head) else { return Vec::new() };
    match paths.iter().find(|path| !path.starts_with("plan/")) {
        None => Vec::new(),
        Some(path) => vec![format!(
            "`STATE: base={base}` is not the tree this plan describes: `{path}` changed since, and \
             `state=idle` means the plan is written; rewrite `## Where we are` and set `base={head}`"
        )],
    }
}
