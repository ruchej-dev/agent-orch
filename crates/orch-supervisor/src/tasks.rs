//! The supervisor-owned ordered task list the chief agent maintains for the owner.
//!
//! The list is generic orchestrator state: the task id is whatever short label the chief chose
//! (a project task number, an ADR name or anything else), the list order is the priority order,
//! and an optional stream key groups tasks under one stream header in the console. Only the
//! supervisor writes the list; the console reads it and the chief mutates it through MCP tools.

use std::collections::HashSet;

/// The largest task list the supervisor accepts, so a runaway agent cannot grow the state forever.
pub const MAX_TASKS: usize = 500;
/// The largest task id in characters.
pub const MAX_TASK_ID_CHARS: usize = 64;
/// The largest task title in characters.
pub const MAX_TASK_TITLE_CHARS: usize = 200;
/// The largest stream group name in characters.
pub const MAX_TASK_STREAM_CHARS: usize = 64;

/// Where a task stands in the chief's plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskStatus {
    /// Queued for the future; a newly added task starts here.
    Queued,
    /// A stream is working on it now.
    Active,
    /// Finished.
    Done,
    /// Dropped without finishing.
    Cancelled,
}

impl TaskStatus {
    /// The lowercase word used in JSON records.
    pub fn word(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Active => "active",
            Self::Done => "done",
            Self::Cancelled => "cancelled",
        }
    }

    /// Parses one status word.
    pub fn from_word(word: &str) -> Option<Self> {
        match word {
            "queued" => Some(Self::Queued),
            "active" => Some(Self::Active),
            "done" => Some(Self::Done),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }
}

/// One task in the chief's ordered list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    /// The short task label chosen by the chief (for example `U234`, `I32` or `ADR`).
    pub id: String,
    /// A short description the owner reads in the sidebar.
    pub title: String,
    /// The current status.
    pub status: TaskStatus,
    /// The optional short stream name this task is grouped under in the sidebar.
    pub stream: Option<String>,
}

/// The fields a chief may change on an existing task; absent fields stay as they were.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskUpdate {
    /// A replacement short description.
    pub title: Option<String>,
    /// `Some(Some(name))` regroups the task, `Some(None)` removes its group, `None` leaves it.
    pub stream: Option<Option<String>>,
    /// A replacement status.
    pub status: Option<TaskStatus>,
    /// A zero-based final position in the ordered list.
    pub position: Option<usize>,
}

/// Trims and validates one single-line text field against its character limit.
pub(crate) fn validate_text(field: &str, value: &str, max_chars: usize) -> Result<String, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(format!("{field} must not be empty"));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(format!("{field} must be a single line without control characters"));
    }
    let count = trimmed.chars().count();
    if count > max_chars {
        return Err(format!("{field} is {count} characters; the limit is {max_chars}"));
    }
    Ok(trimmed.to_owned())
}

/// Validates and normalizes a whole task list loaded from disk or received from a peer.
pub(crate) fn validate_tasks(tasks: Vec<Task>) -> Result<Vec<Task>, String> {
    if tasks.len() > MAX_TASKS {
        return Err(format!("the task list has {} tasks; the limit is {MAX_TASKS}", tasks.len()));
    }
    let mut seen: HashSet<String> = HashSet::with_capacity(tasks.len());
    let mut out = Vec::with_capacity(tasks.len());
    for task in tasks {
        let id = validate_text("task id", &task.id, MAX_TASK_ID_CHARS)?;
        let title = validate_text("task title", &task.title, MAX_TASK_TITLE_CHARS)?;
        let stream = match task.stream {
            Some(raw) => Some(validate_text("task stream", &raw, MAX_TASK_STREAM_CHARS)?),
            None => None,
        };
        if !seen.insert(id.clone()) {
            return Err(format!("task `{id}` appears twice; task ids must be unique"));
        }
        out.push(Task { id, title, status: task.status, stream });
    }
    Ok(out)
}

/// Adds a task to a copy of the list at `position` (the end when omitted).
pub(crate) fn add_task(
    tasks: &[Task],
    id: &str,
    title: &str,
    stream: Option<&str>,
    status: TaskStatus,
    position: Option<usize>,
) -> Result<Vec<Task>, String> {
    let id = validate_text("task id", id, MAX_TASK_ID_CHARS)?;
    let title = validate_text("task title", title, MAX_TASK_TITLE_CHARS)?;
    let stream = match stream {
        Some(raw) => Some(validate_text("task stream", raw, MAX_TASK_STREAM_CHARS)?),
        None => None,
    };
    if tasks.iter().any(|task| task.id == id) {
        return Err(format!("task `{id}` already exists; update it or choose another id"));
    }
    if tasks.len() >= MAX_TASKS {
        return Err(format!(
            "the task list is full ({MAX_TASKS} tasks); remove finished or cancelled tasks before adding more"
        ));
    }
    let at = position.unwrap_or(tasks.len());
    if at > tasks.len() {
        return Err(format!(
            "position {at} is out of range for adding to a list of {} tasks (0..={})",
            tasks.len(),
            tasks.len()
        ));
    }
    let mut next = tasks.to_vec();
    next.insert(at, Task { id, title, status, stream });
    Ok(next)
}

/// Applies an update to a copy of the list, moving the task to its new final position when asked.
pub(crate) fn update_task(tasks: &[Task], id: &str, update: TaskUpdate) -> Result<Vec<Task>, String> {
    let id = validate_text("task id", id, MAX_TASK_ID_CHARS)?;
    let index =
        tasks.iter().position(|task| task.id == id).ok_or_else(|| format!("task `{id}` does not exist in the list"))?;
    if update.title.is_none() && update.stream.is_none() && update.status.is_none() && update.position.is_none() {
        return Err("an update needs at least one of `title`, `stream`, `status` or `position`".to_owned());
    }
    let mut next = tasks.to_vec();
    if let Some(title) = update.title {
        let title = validate_text("task title", &title, MAX_TASK_TITLE_CHARS)?;
        if let Some(task) = next.get_mut(index) {
            task.title = title;
        }
    }
    if let Some(stream) = update.stream {
        let stream = match stream {
            Some(raw) => Some(validate_text("task stream", &raw, MAX_TASK_STREAM_CHARS)?),
            None => None,
        };
        if let Some(task) = next.get_mut(index) {
            task.stream = stream;
        }
    }
    if let Some(status) = update.status
        && let Some(task) = next.get_mut(index)
    {
        task.status = status;
    }
    if let Some(position) = update.position {
        let len = next.len();
        if position >= len {
            return Err(format!(
                "position {position} is out of range for a list of {len} tasks (0..={})",
                len.saturating_sub(1)
            ));
        }
        let task = next.remove(index);
        next.insert(position, task);
    }
    Ok(next)
}

/// Removes one task from a copy of the list and returns the removed task too.
pub(crate) fn remove_task(tasks: &[Task], id: &str) -> Result<(Vec<Task>, Task), String> {
    let id = validate_text("task id", id, MAX_TASK_ID_CHARS)?;
    let index =
        tasks.iter().position(|task| task.id == id).ok_or_else(|| format!("task `{id}` does not exist in the list"))?;
    let mut next = tasks.to_vec();
    let removed = next.remove(index);
    Ok((next, removed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<Task> {
        vec![
            Task {
                id: "U234".to_owned(),
                title: "first".to_owned(),
                status: TaskStatus::Queued,
                stream: Some("dev".to_owned()),
            },
            Task { id: "I32".to_owned(), title: "second".to_owned(), status: TaskStatus::Done, stream: None },
        ]
    }

    #[test]
    fn adds_updates_moves_and_removes_tasks_in_order() -> Result<(), String> {
        let tasks = sample();
        let added = add_task(&tasks, "J3", "third", Some("qa"), TaskStatus::Queued, Some(1))?;
        assert_eq!(added.iter().map(|task| task.id.as_str()).collect::<Vec<_>>(), vec!["U234", "J3", "I32"]);
        let moved = update_task(
            &added,
            "I32",
            TaskUpdate { status: Some(TaskStatus::Cancelled), position: Some(0), ..TaskUpdate::default() },
        )?;
        assert_eq!(moved.iter().map(|task| task.id.as_str()).collect::<Vec<_>>(), vec!["I32", "U234", "J3"]);
        assert_eq!(moved.first().map(|task| task.status), Some(TaskStatus::Cancelled));
        let cleared = update_task(&moved, "U234", TaskUpdate { stream: Some(None), ..TaskUpdate::default() })?;
        assert_eq!(cleared.get(1).and_then(|task| task.stream.clone()), None);
        let (removed_list, removed) = remove_task(&cleared, "J3")?;
        assert_eq!(removed.id, "J3");
        assert_eq!(removed_list.len(), 2);
        Ok(())
    }

    #[test]
    fn refuses_invalid_ids_titles_duplicates_and_positions() {
        let tasks = sample();
        assert!(add_task(&tasks, "", "x", None, TaskStatus::Queued, None).is_err());
        assert!(add_task(&tasks, "U234", "duplicate", None, TaskStatus::Queued, None).is_err());
        assert!(add_task(&tasks, "X1", "line\nbreak", None, TaskStatus::Queued, None).is_err());
        assert!(add_task(&tasks, "X1", "x", Some("  "), TaskStatus::Queued, None).is_err());
        assert!(add_task(&tasks, "X1", "x", None, TaskStatus::Queued, Some(9)).is_err());
        assert!(
            update_task(&tasks, "missing", TaskUpdate { status: Some(TaskStatus::Done), ..TaskUpdate::default() })
                .is_err()
        );
        assert!(update_task(&tasks, "U234", TaskUpdate::default()).is_err());
        assert!(update_task(&tasks, "U234", TaskUpdate { position: Some(2), ..TaskUpdate::default() }).is_err());
    }
}
