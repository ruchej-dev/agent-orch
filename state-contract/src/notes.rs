//! Per-task notes: `plan/notes/<ID>.md`.
//!
//! A note is the working memory of one task — what a session measured, which file and line it read,
//! which road it ruled out. It lives beside the entry so a task report can print the plan and the
//! research together, and so the next session finds it without a grep.
//!
//! The note is not a second plan: it carries no status, no `files:` hint and no commit. It survives
//! the task, because "what the research ruled out" stays useful after the work lands; the outcome
//! itself belongs in the backlog entry, where the reader looks first.
//!
//! One line of a note is the exception, and it is a marker rather than prose. A stream checkout may
//! not write `plan/BACKLOG.md` (AGENTS §6.2), so `task close` there records the close in the one file
//! it owns — the note — as `<!-- z3l-closed <hash> <date> -->`. The gate reads it, the primary's
//! `task close` folds it into the backlog and takes the line out, so the state has one home at rest
//! (ADR 0285).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::{RelatedNote, Task};

/// Longest accepted note, in lines: a note is a working memory, not a report.
///
/// The bound is a reading time, not a storage limit: one screen of the task report is about a
/// hundred lines, and a long task — a file format decoded over months — needs the room to say what
/// a session measured after the first draft was written. The tool only appends, so a full note
/// cannot be condensed by any verb; the budget is the room left for that.
pub const MAX_NOTE_LINES: usize = 250;

/// The file a note for `id` lives in.
pub fn note_path(root: &Path, id: &str) -> PathBuf {
    root.join("plan").join("notes").join(format!("{id}.md"))
}

/// The tag a stream's close leaves in a task's note until the primary folds it into the backlog.
pub const CLOSED_TAG: &str = "z3l-closed";

/// The line a stream's close appends to the note: the commit it landed at and the day it was closed.
///
/// It is an HTML comment, so a reader of the note sees the research and not the paperwork, and a
/// program finds it by its tag rather than by reading prose.
pub fn closed_line(hash: &str, date: &str) -> String {
    format!("<!-- {CLOSED_TAG} {hash} {date} -->")
}

/// The commit a note is closed at, when a stream closed the task and the primary has not folded it.
pub fn closed_at(note: &str) -> Option<&str> {
    note.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("<!-- ")?.strip_prefix(CLOSED_TAG)?.trim_end();
        let rest = rest.strip_suffix(" -->")?.trim();
        rest.split_whitespace().next()
    })
}

/// The note without its close lines, which is what the primary's fold leaves behind.
pub fn without_closed(note: &str) -> String {
    let kept: Vec<&str> = note.lines().filter(|line| closed_at(line).is_none()).collect();
    let mut text = kept.join("\n");
    text.push('\n');
    text
}

/// The tasks closed in their stream and not yet folded into the backlog: `id` → the commit.
///
/// The id is the note's own file name: a note belongs to the task it is named after, which is the
/// same rule [`note_path`] states from the other side.
pub fn closed(root: &Path) -> BTreeMap<String, String> {
    let directory = root.join("plan").join("notes");
    let Ok(entries) = std::fs::read_dir(&directory) else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(id) = name.strip_suffix(".md") else { continue };
        let Ok(text) = std::fs::read_to_string(entry.path()) else { continue };
        if let Some(hash) = closed_at(&text) {
            out.insert(id.to_owned(), hash.to_owned());
        }
    }
    out
}

/// The same question asked of notes a writer is about to write.
pub fn closed_in(notes: &[(String, String)]) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (name, text) in notes {
        let name = name.strip_prefix("plan/").unwrap_or(name);
        let name = name.strip_prefix("notes/").unwrap_or(name);
        let Some(id) = name.strip_suffix(".md") else { continue };
        if let Some(hash) = closed_at(text) {
            out.insert(id.to_owned(), hash.to_owned());
        }
    }
    out
}

/// The note for `id`, or `None` when the task has none.
///
/// A missing `plan/notes/` directory is not an error: notes are optional for every task.
pub fn note(root: &Path, id: &str) -> Result<Option<String>, Vec<String>> {
    match std::fs::read_to_string(note_path(root, id)) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(vec![format!("cannot read `plan/notes/{id}.md`: {error}")]),
    }
}

/// The notes of the *other* tasks whose text names one of `task`'s files, in id order.
///
/// This is the answer to "has anyone already looked at this?" — research that outlived its task is
/// still research, and a reader who starts an adjacent task should see it without grepping
/// `plan/notes/`.
pub(crate) fn related_notes(root: &Path, task: &Task) -> Vec<RelatedNote> {
    let directory = root.join("plan").join("notes");
    let Ok(entries) = std::fs::read_dir(&directory) else {
        return Vec::new();
    };
    let mut related: Vec<RelatedNote> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(id) = name.strip_suffix(".md") else { continue };
        if id == task.id {
            continue;
        }
        let text = std::fs::read_to_string(entry.path()).unwrap_or_default();
        if crate::touches(&text, task) {
            related.push(RelatedNote { id: id.to_owned(), title: title(&text, id) });
        }
    }
    related.sort_by(|left, right| left.id.cmp(&right.id));
    related
}

/// The first non-empty line of a note without its heading marker or its own id, so a report that
/// prints `id — title` does not say the id twice.
fn title(notes: &str, id: &str) -> String {
    let line = notes.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("");
    let heading = line.trim_start_matches('#').trim().to_owned();
    let rest = heading.strip_prefix(id).map(|rest| rest.trim_start_matches(['—', '-', ':', '.', ' ']).trim());
    match rest {
        Some(rest) if !rest.is_empty() => rest.to_owned(),
        _ => heading,
    }
}

/// Every violation the notes directory carries: a name that is not `<task id>.md`, a note whose task
/// is not in the backlog, an empty note or one over [`MAX_NOTE_LINES`].
pub(crate) fn note_violations(root: &Path, tasks: &[Task]) -> Vec<String> {
    let directory = root.join("plan").join("notes");
    let entries = match std::fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => return vec![format!("cannot read `plan/notes/`: {error}")],
    };
    let notes: Vec<(String, String)> = entries
        .flatten()
        .filter(|entry| entry.path().is_file())
        .map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let text = std::fs::read_to_string(entry.path()).unwrap_or_default();
            (name, text)
        })
        .collect();
    note_violations_in(&notes, tasks)
}

/// The same rules over notes that are still in memory: a writer validates the plan it is about to
/// write, before any of it reaches the disk.
pub(crate) fn note_violations_in(notes: &[(String, String)], tasks: &[Task]) -> Vec<String> {
    let mut violations = Vec::new();
    for (name, text) in notes {
        let Some(id) = name.strip_suffix(".md") else {
            violations.push(format!("`plan/notes/{name}` is not a note: a note is named `<task id>.md`"));
            continue;
        };
        if !tasks.iter().any(|task| task.id == id) {
            violations.push(format!("`plan/notes/{name}` is named after {id}, which `plan/BACKLOG.md` does not have"));
        }
        if text.trim().is_empty() {
            violations.push(format!(
                "`plan/notes/{name}` is empty; a note says what the research found, or it does not exist"
            ));
        } else if text.lines().count() > MAX_NOTE_LINES {
            violations.push(format!(
                "`plan/notes/{name}` has {} lines, over the {MAX_NOTE_LINES}-line budget",
                text.lines().count()
            ));
        }
    }
    // The directory order is the filesystem's; a report must not shuffle between runs.
    violations.sort();
    violations
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Field, Task, TaskStatus};

    fn task(id: &str, status: TaskStatus) -> Task {
        Task {
            id: id.to_owned(),
            status,
            section: "Now".to_owned(),
            text: "a task".to_owned(),
            lead: "a task".to_owned(),
            fields: vec![Field { label: "Why".to_owned(), body: "a reason".to_owned() }],
            files: Some("crates/ui/src/lib.rs".to_owned()),
            paths: vec!["crates/ui/src/lib.rs".to_owned()],
        }
    }

    /// A scratch project with the given notes, keyed by file name.
    fn project(name: &str, notes: &[(&str, &str)]) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("state-contract-notes-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("plan/notes")).expect("the scratch directory is writable");
        for (file, text) in notes {
            std::fs::write(root.join("plan/notes").join(file), text).expect("the note is writable");
        }
        root
    }

    #[test]
    fn a_note_is_found_by_its_task_id() {
        let root = project("read", &[("A3.md", "# A3\n\nmeasured `object_card.rs`\n")]);
        let text = note(&root, "A3").expect("the note reads");
        assert!(text.as_deref().is_some_and(|text| text.contains("measured")));
        assert_eq!(note(&root, "A4").expect("a missing note is not an error"), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_project_without_a_notes_directory_has_no_violations() {
        let root = std::env::temp_dir().join(format!("state-contract-notes-none-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("plan")).expect("the scratch directory is writable");
        assert!(note_violations(&root, &[]).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_note_for_a_live_task_passes() {
        let root = project("live", &[("A3.md", "a note\n")]);
        let violations = note_violations(&root, &[task("A3", TaskStatus::Doing)]);
        assert!(violations.is_empty(), "{violations:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_note_outlives_its_finished_task_but_not_a_removed_one() {
        let root = project("stale", &[("A3.md", "a note\n"), ("A9.md", "another\n")]);
        let violations = note_violations(&root, &[task("A3", TaskStatus::Done)]);
        assert!(violations.iter().any(|v| v.contains("does not have") && v.contains("A9")), "{violations:?}");
        assert!(!violations.iter().any(|v| v.contains("A3")), "a finished task keeps its research: {violations:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_empty_note_and_a_misnamed_file_are_reported() {
        let root = project("bad", &[("A3.md", "  \n\n"), ("notes.md.bak", "x\n")]);
        let empty = note_violations(&root, &[task("A3", TaskStatus::Open)]);
        assert!(empty.iter().any(|v| v.contains("is empty")), "{empty:?}");
        let _ = std::fs::remove_dir_all(&root);

        let root = project("named", &[("scratch.md", "x\n")]);
        let named = note_violations(&root, &[task("A3", TaskStatus::Open)]);
        assert!(named.iter().any(|v| v.contains("is named after scratch")), "{named:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn another_tasks_note_that_names_this_tasks_file_is_related() {
        let root = project(
            "related",
            &[
                ("A3.md", "# A3 — the same file\n\nthe card in `crates/ui` is 400 lines\n"),
                ("A7.md", "# A7 — elsewhere\n\nnothing about this task\n"),
                ("A9.md", "# A9 again\nthe card in `crates/ui` is 400 lines\n"),
            ],
        );
        let task = task("A5", TaskStatus::Open);
        let related = related_notes(&root, &task);
        assert_eq!(related.len(), 2, "own file is a normal note, not a neighbour: {related:?}");
        assert_eq!(related[0].id, "A3");
        assert_eq!(related[0].title, "the same file", "the id is not repeated");
        assert_eq!(related[1].id, "A9");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_over_long_note_is_reported() {
        let long = "line\n".repeat(MAX_NOTE_LINES + 1);
        let root = project("long", &[("A3.md", &long)]);
        let violations = note_violations(&root, &[task("A3", TaskStatus::Open)]);
        assert!(violations.iter().any(|v| v.contains("line budget")), "{violations:?}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
