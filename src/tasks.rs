//! Generic, optional file-backed tasks. Runtime owns the watcher; rendering
//! only sees a snapshot. No knowledge of the file's producer lives here.
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

const POLL_INTERVAL: Duration = Duration::from_secs(2);
const MAX_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub(crate) struct Tasks {
    pub rows: Vec<Row>,
}

impl Tasks {
    /// Open work is shown above finished work. Each group keeps the file's order.
    pub(crate) fn open_first(mut self) -> Self {
        self.rows.sort_by_key(|row| row.mark == Mark::Done);
        self
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Mark {
    Run,
    Approve,
    Ready,
    Wait,
    Stuck,
    Done,
}

impl Mark {
    /// What the mark means, in words, so nobody has to remember the glyphs.
    pub(crate) fn label(self) -> &'static str {
        match self {
            Mark::Run => "Running",
            Mark::Approve => "Waiting for approval",
            Mark::Ready => "Ready to start",
            Mark::Wait => "Waiting",
            Mark::Stuck => "Stuck",
            Mark::Done => "Done",
        }
    }

    /// Done rows are history; everything else can be started or resumed.
    pub(crate) fn can_start(self) -> bool {
        self != Mark::Done
    }

    /// "resume" for work that was already underway, "start" for the rest.
    pub(crate) fn verb(self) -> &'static str {
        match self {
            Mark::Run | Mark::Stuck | Mark::Wait => "resume",
            Mark::Ready | Mark::Approve | Mark::Done => "start",
        }
    }

    /// Top line of a row's menu: the status in words, then the owner.
    pub(crate) fn header(self, who: &str) -> String {
        let owner = clean(who);
        if owner.is_empty() {
            self.label().to_string()
        } else {
            format!("{} · {owner}", self.label())
        }
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub(crate) struct Row {
    pub mark: Mark,
    pub title: String,
    pub who: String,
    /// Live pane or agent this task runs in (pane id or assigned name).
    #[serde(default)]
    pub pane: Option<String>,
    /// Text sent to the pane when the task is started or resumed.
    #[serde(default)]
    pub prompt: Option<String>,
    /// Shell command started in a new terminal when no live pane has the task.
    #[serde(default)]
    pub command: Option<String>,
    /// Folder the command starts in. `~/` is expanded.
    #[serde(default)]
    pub cwd: Option<String>,
    /// One or two plain-language lines saying what the task is. Sent with the
    /// title when no `prompt` is given, and shown in the task's detail popup.
    #[serde(default)]
    pub summary: Option<String>,
    /// Longer notes for the detail popup. Never sent to a pane.
    #[serde(default)]
    pub details: Option<String>,
}

fn non_empty(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|v| !v.is_empty())
}

impl Row {
    #[cfg(test)]
    pub(crate) fn new(mark: Mark, title: impl Into<String>, who: impl Into<String>) -> Self {
        Self {
            mark,
            title: title.into(),
            who: who.into(),
            pane: None,
            prompt: None,
            command: None,
            cwd: None,
            summary: None,
            details: None,
        }
    }

    pub(crate) fn can_start(&self) -> bool {
        self.mark.can_start()
    }

    pub(crate) fn verb(&self) -> &'static str {
        self.mark.verb()
    }

    /// A task marked Run only animates while its assigned pane is working.
    /// Finishing an agent turn leaves the task open for its owner to resume.
    pub(crate) fn live_mark(&self, app: &crate::app::AppState) -> Mark {
        if self.mark != Mark::Run {
            return self.mark;
        }
        for name in self.pane_targets() {
            if let [target] = app.terminal_target_matches(name).as_slice() {
                if app
                    .terminal_state_for_pane(target.pane_id)
                    .is_some_and(|terminal| terminal.state == crate::detect::AgentState::Working)
                {
                    return Mark::Run;
                }
                break;
            }
        }
        Mark::Wait
    }

    /// Panes this row may already live in, most specific first. `who` is only
    /// a name to look up, so a person's name simply finds nothing.
    pub(crate) fn pane_targets(&self) -> Vec<&str> {
        let mut targets = Vec::new();
        for value in [self.pane.as_deref(), Some(self.who.as_str())] {
            let Some(target) = value.map(str::trim).filter(|v| !v.is_empty()) else {
                continue;
            };
            // "you" names the person, never a pane: such a task goes to the focused agent.
            if target.eq_ignore_ascii_case("you") {
                continue;
            }
            if !targets.contains(&target) {
                targets.push(target);
            }
        }
        targets
    }

    /// What a pane is told: the row's own prompt when it has one, otherwise a
    /// plain instruction built from the title, followed by a blank line and the
    /// summary when the row has one.
    pub(crate) fn dispatch_prompt(&self) -> String {
        if let Some(prompt) = non_empty(&self.prompt) {
            return prompt.to_string();
        }
        let instruction = format!(
            "{} this task: {}",
            capitalize(self.verb()),
            self.title.trim()
        );
        match non_empty(&self.summary) {
            Some(summary) => format!("{instruction}\n\n{summary}"),
            None => instruction,
        }
    }

    /// A short message asking the owner where the task stands, or, for a task
    /// waiting on approval, what there is to review.
    pub(crate) fn ask_prompt(&self) -> String {
        let title = self.title.trim();
        if self.mark == Mark::Approve {
            format!(
                "Review request: \"{title}\". In two or three lines: what is ready for me to \
                 review, and what decision do you need from me?"
            )
        } else {
            format!(
                "Status request: \"{title}\". Reply in one or two lines: where it stands, \
                 what is blocking you, and what you need from me."
            )
        }
    }

    pub(crate) fn command_line(&self) -> Option<&str> {
        non_empty(&self.command)
    }

    pub(crate) fn command_cwd(&self, home: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
        resolve_path(non_empty(&self.cwd), home.map(Into::into))
    }
}

/// Text for one menu line: control characters become spaces.
fn clean(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_string()
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// A command is typed into a shell followed by Enter, so a line break would
/// run a second command the user never saw in the toast.
pub(crate) fn command_is_safe(command: &str) -> bool {
    !command.chars().any(char::is_control)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TasksSnapshot {
    pub configured: bool,
    pub tasks: Option<Tasks>,
    pub error: Option<String>,
}

pub(crate) fn configured_path(config: Option<&str>) -> Option<PathBuf> {
    let env = std::env::var("HERDR_TASKS_FILE").ok();
    resolve_path(env.as_deref().or(config), std::env::var_os("HOME"))
}

fn resolve_path(value: Option<&str>, home: Option<std::ffi::OsString>) -> Option<PathBuf> {
    let value = value.filter(|value| !value.trim().is_empty())?;
    if value == "~" || value.starts_with("~/") {
        let home = home?;
        Some(PathBuf::from(home).join(value.strip_prefix("~/").unwrap_or("")))
    } else {
        Some(PathBuf::from(value))
    }
}

pub(crate) struct TasksWatcher {
    path: Option<PathBuf>,
    next_poll: Option<Instant>,
    stamp: Option<(SystemTime, u64)>,
    loaded: bool,
}

impl TasksWatcher {
    pub fn new(path: Option<PathBuf>) -> Self {
        Self {
            path,
            next_poll: None,
            stamp: None,
            loaded: false,
        }
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn set_path(&mut self, path: Option<PathBuf>) {
        if self.path != path {
            *self = Self::new(path);
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.path
            .as_ref()
            .map(|_| self.next_poll.unwrap_or_else(Instant::now))
    }

    /// Read the current file at a queue boundary, before acting on pending work.
    pub(crate) fn refresh(&mut self, snapshot: &mut TasksSnapshot) {
        self.next_poll = None;
        self.loaded = false;
        self.poll(Instant::now(), snapshot);
    }

    pub fn poll(&mut self, now: Instant, snapshot: &mut TasksSnapshot) -> bool {
        let Some(path) = self.path.as_ref() else {
            let changed = *snapshot != TasksSnapshot::default();
            *snapshot = TasksSnapshot::default();
            return changed;
        };
        if self.next_poll.is_some_and(|deadline| now < deadline) {
            return false;
        }
        self.next_poll = Some(now + POLL_INTERVAL);
        let metadata = std::fs::metadata(path);
        let stamp = metadata
            .as_ref()
            .ok()
            .and_then(|m| m.modified().ok().map(|t| (t, m.len())));
        // Failed reads retry at the next poll, even if permissions changed but
        // mtime did not. Successful unchanged files are never read again.
        if self.loaded && snapshot.error.is_none() && stamp == self.stamp {
            return false;
        }
        self.stamp = stamp;
        self.loaded = true;
        let missing = metadata
            .as_ref()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
        let result = (|| {
            let metadata = metadata.map_err(|_| "Tasks file missing or unreadable")?;
            if !metadata.is_file() || metadata.len() > MAX_BYTES {
                return Err("Tasks file is not a regular JSON file (maximum 1 MiB)");
            }
            let file = std::fs::File::open(path).map_err(|_| "Tasks file missing or unreadable")?;
            let mut bytes = Vec::new();
            file.take(MAX_BYTES + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| "Tasks file unreadable")?;
            if bytes.len() as u64 > MAX_BYTES {
                return Err("Tasks file exceeds 1 MiB");
            }
            serde_json::from_slice::<Tasks>(&bytes)
                .map(Tasks::open_first)
                .map_err(|_| "Tasks file contains invalid JSON or format")
        })();
        let next = match result {
            Ok(tasks) => TasksSnapshot {
                configured: true,
                tasks: Some(tasks),
                error: None,
            },
            Err(_) if missing => TasksSnapshot::default(),
            Err(error) => TasksSnapshot {
                configured: true,
                tasks: None,
                error: Some(error.to_string()),
            },
        };
        let changed = *snapshot != next;
        *snapshot = next;
        changed
    }
}

/// A row named the way a menu names it: where it was in the list and what it
/// was called and who owned it. The file may be rewritten between the click
/// and the action, so the row is looked up again when the action runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TaskRef {
    pub index: usize,
    pub title: String,
    pub who: String,
}

impl TaskRef {
    pub(crate) fn of(index: usize, row: &Row) -> Self {
        Self {
            index,
            title: row.title.clone(),
            who: row.who.clone(),
        }
    }

    pub(crate) fn find<'a>(&self, rows: &'a [Row]) -> Option<(usize, &'a Row)> {
        let same = |row: &Row| row.title == self.title && row.who == self.who;
        rows.get(self.index)
            .filter(|row| same(row))
            .map(|row| (self.index, row))
            .or_else(|| rows.iter().enumerate().find(|(_, row)| same(row)))
    }

    pub(crate) fn refers_to(&self, other: &Self, rows: &[Row]) -> bool {
        self == other
            || matches!((self.find(rows), other.find(rows)), (Some((left, _)), Some((right, _))) if left == right)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum QueueState {
    #[default]
    Ready,
    Blocked,
    Paused,
}

/// Pending tasks stay in request order. The active task owns the pane until
/// a clean turn completes, even before the pane has reported Working.
#[derive(Debug, Default)]
pub(crate) struct PaneTaskQueue {
    pub pending: VecDeque<TaskRef>,
    pub active: Option<TaskRef>,
    pub state: QueueState,
    pub dispatched_at: Option<Instant>,
    pub saw_working: bool,
    pub marked_blocked_task: bool,
}

impl PaneTaskQueue {
    pub fn head(&self) -> Option<&TaskRef> {
        self.active.as_ref().or_else(|| self.pending.front())
    }

    pub fn enqueue(&mut self, task: TaskRef, rows: &[Row]) -> bool {
        if self
            .active
            .iter()
            .chain(&self.pending)
            .any(|queued| queued.refers_to(&task, rows))
        {
            return false;
        }
        self.pending.push_back(task);
        true
    }
}

/// What a row's menu or key asks the app to do. The list code only records
/// the request; the app, which owns the panes, carries it out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TaskRequest {
    Start(TaskRef),
    Ask(TaskRef),
    Focus(TaskRef),
    SetMark(TaskRef, Mark),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MenuAction {
    Start,
    Ask,
    Inspect,
    Focus,
    SetMark(Mark),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MenuEntry {
    pub label: String,
    /// `None` for the status header, which is text and not a choice.
    pub action: Option<MenuAction>,
    pub enabled: bool,
}

/// The lines of a row's context menu, in order. The menu draws its lines, grays
/// the disabled ones and runs the action of the one picked from this one list.
pub(crate) fn menu_entries(mark: Mark, who: &str) -> Vec<MenuEntry> {
    let open = mark.can_start();
    let entry = |label: &str, action, enabled| MenuEntry {
        label: label.to_string(),
        action: Some(action),
        enabled,
    };
    let mut entries = vec![MenuEntry {
        label: mark.header(who),
        action: None,
        enabled: false,
    }];
    entries.push(entry(
        if mark.verb() == "resume" {
            "Continue task"
        } else {
            "Start task"
        },
        MenuAction::Start,
        open,
    ));
    entries.push(entry(
        if mark == Mark::Approve {
            "Ask owner for review"
        } else {
            "Ask owner for status"
        },
        MenuAction::Ask,
        open,
    ));
    entries.push(entry("Inspect task", MenuAction::Inspect, true));
    entries.push(entry("Focus owner pane", MenuAction::Focus, true));
    for (name, target) in [
        ("Ready", Mark::Ready),
        ("Running", Mark::Run),
        ("Stuck", Mark::Stuck),
        ("Done", Mark::Done),
    ] {
        entries.push(entry(
            &format!("Set status: {name}"),
            MenuAction::SetMark(target),
            mark != target,
        ));
    }
    entries
}

/// Row of the first line a person can act on, below the status header.
pub(crate) const MENU_FIRST_ACTION: usize = 1;

/// A task the user picked. The title travels with the index so the choice
/// survives the file being rewritten by its producer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SelectedTask {
    pub index: usize,
    pub title: String,
}

/// Selection state for the Tasks list. Kept apart from `TasksSnapshot`, which
/// is compared to detect file changes and must hold nothing but file content.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TasksUi {
    pub selected: Option<SelectedTask>,
    pub keyboard_focus: bool,
}

impl TasksUi {
    pub(crate) fn clear(&mut self) {
        self.selected = None;
        self.keyboard_focus = false;
    }

    /// The selected row's index in `rows`, if it is still there and open.
    pub(crate) fn selected_index(&self, rows: &[Row]) -> Option<usize> {
        let selected = self.selected.as_ref()?;
        let usable = |i: &usize| rows.get(*i).is_some_and(Row::can_start);
        Some(selected.index)
            .filter(|i| rows.get(*i).is_some_and(|r| r.title == selected.title))
            .filter(usable)
            .or_else(|| {
                rows.iter()
                    .position(|r| r.title == selected.title)
                    .filter(usable)
            })
    }

    /// Select a row by its index in `rows`. Done rows cannot be selected.
    pub(crate) fn select(&mut self, rows: &[Row], index: usize) -> bool {
        match rows.get(index).filter(|row| row.can_start()) {
            Some(row) => {
                self.selected = Some(SelectedTask {
                    index,
                    title: row.title.clone(),
                });
                true
            }
            None => false,
        }
    }

    /// Start keyboard control on the first open row.
    pub(crate) fn begin_keyboard_focus(&mut self, rows: &[Row], visible: usize) -> bool {
        let first = open_indices(rows).into_iter().take(visible).next();
        match first {
            Some(index) => {
                self.select(rows, index);
                self.keyboard_focus = true;
                true
            }
            None => {
                self.clear();
                false
            }
        }
    }

    /// Move through the open rows that fit in `visible` lines.
    pub(crate) fn move_selection(&mut self, rows: &[Row], down: bool, visible: usize) {
        let open: Vec<usize> = open_indices(rows).into_iter().take(visible).collect();
        if open.is_empty() {
            return;
        }
        let current = match self.selected_index(rows) {
            // Nothing valid is selected: begin at the top.
            None => 0,
            Some(index) => match open.iter().position(|i| *i == index) {
                Some(position) => position,
                // The selected row is below what fits on screen: come back to
                // the nearest line that is shown.
                None => {
                    self.select(rows, open[open.len() - 1]);
                    return;
                }
            },
        };
        let next = if down {
            (current + 1).min(open.len() - 1)
        } else {
            current.saturating_sub(1)
        };
        self.select(rows, open[next]);
    }
}

/// Indices in `rows` of the rows the list shows above the done history.
pub(crate) fn open_indices(rows: &[Row]) -> Vec<usize> {
    rows.iter()
        .enumerate()
        .filter(|(_, row)| row.can_start())
        .map(|(index, _)| index)
        .collect()
}

fn file_stamp(metadata: &std::fs::Metadata) -> Option<(SystemTime, u64)> {
    metadata.modified().ok().map(|time| (time, metadata.len()))
}

/// Rewrite one row's `mark` in the tasks file without losing anything else in
/// it: other rows and unknown fields are carried through untouched. The new
/// content goes to a temporary file beside the original and is renamed over
/// it, so a reader sees either the old file or the new one, never half of
/// either. Returns whether the file changed.
///
/// The row is found by index and checked by title and owner, then by title
/// and owner alone, because the producer may have reordered the file since the
/// list was drawn. If the file changes between reading it and replacing it,
/// the update is redone from the new content rather than overwriting it.
pub(crate) fn set_mark(
    path: &Path,
    index: usize,
    title: &str,
    who: &str,
    mark: Mark,
) -> Result<bool, String> {
    edit_document(path, &mut |doc| {
        let rows = doc
            .get_mut("rows")
            .and_then(serde_json::Value::as_array_mut)
            .ok_or("Tasks file contains invalid JSON or format")?;
        let matches = |row: &serde_json::Value| {
            row.get("title").and_then(serde_json::Value::as_str) == Some(title)
                && row.get("who").and_then(serde_json::Value::as_str) == Some(who)
        };
        let position = rows
            .get(index)
            .filter(|row| matches(row))
            .map(|_| index)
            .or_else(|| rows.iter().position(matches))
            .ok_or("Task is no longer in the tasks file")?;
        let entry = rows[position]
            .as_object_mut()
            .ok_or("Tasks file contains invalid JSON or format")?;
        let wanted = serde_json::to_value(mark).map_err(|e| e.to_string())?;
        if entry.get("mark") == Some(&wanted) {
            return Ok(false);
        }
        entry.insert("mark".into(), wanted);
        Ok(true)
    })
}

/// The row title for a prompt that was typed into a pane: its first line,
/// shortened. Empty when the prompt is a slash command or has no text.
pub(crate) fn dispatch_title(prompt: &str) -> String {
    const LIMIT: usize = 80;
    let line = prompt
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    if line.starts_with('/') {
        return String::new();
    }
    if line.chars().count() <= LIMIT {
        return line.to_string();
    }
    let cut: String = line.chars().take(LIMIT - 1).collect();
    format!("{}…", cut.trim_end())
}

/// Record a task that was handed to a pane (`agent prompt`) so it shows in the
/// Tasks list as Running. An open row with the same title and owner is set to
/// Running instead of being added twice; a Done row of the same name stays as
/// history and the new work gets its own row. Everything else in the file is
/// carried through untouched. Returns whether the file changed.
pub(crate) fn record_dispatch(
    path: &Path,
    title: &str,
    who: &str,
    prompt: &str,
) -> Result<bool, String> {
    edit_document(path, &mut |doc| {
        let rows = doc
            .get_mut("rows")
            .and_then(serde_json::Value::as_array_mut)
            .ok_or("Tasks file contains invalid JSON or format")?;
        let open = rows.iter_mut().find(|row| {
            row.get("title").and_then(serde_json::Value::as_str) == Some(title)
                && row.get("who").and_then(serde_json::Value::as_str) == Some(who)
                && row.get("mark").and_then(serde_json::Value::as_str) != Some("done")
        });
        if let Some(row) = open {
            let entry = row
                .as_object_mut()
                .ok_or("Tasks file contains invalid JSON or format")?;
            if entry.get("mark").and_then(serde_json::Value::as_str) == Some("run") {
                return Ok(false);
            }
            entry.insert("mark".into(), "run".into());
            return Ok(true);
        }
        let mut row = serde_json::json!({
            "mark": "run",
            "title": title,
            "who": who,
            "pane": who,
        });
        if prompt.trim() != title {
            row["summary"] = prompt.trim().into();
        }
        rows.push(row);
        Ok(true)
    })
}

/// Read the tasks file, let `edit` change its document, and replace the file
/// with the result. `edit` returns whether it changed anything; if not, the
/// file is left alone.
fn edit_document(
    path: &Path,
    edit: &mut dyn FnMut(&mut serde_json::Value) -> Result<bool, String>,
) -> Result<bool, String> {
    const ATTEMPTS: usize = 3;
    for _ in 0..ATTEMPTS {
        // A symlinked tasks file is updated in place, not replaced by a copy.
        let real = std::fs::canonicalize(path).map_err(|_| "Tasks file missing or unreadable")?;
        let metadata =
            std::fs::metadata(&real).map_err(|_| "Tasks file missing or unreadable".to_string())?;
        if !metadata.is_file() || metadata.len() > MAX_BYTES {
            return Err("Tasks file is not a regular JSON file (maximum 1 MiB)".into());
        }
        let mut bytes = Vec::new();
        std::fs::File::open(&real)
            .and_then(|file| file.take(MAX_BYTES + 1).read_to_end(&mut bytes))
            .map_err(|_| "Tasks file unreadable".to_string())?;
        let mut doc: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|_| "Tasks file contains invalid JSON or format".to_string())?;
        if !edit(&mut doc)? {
            return Ok(false);
        }
        let mut out = serde_json::to_vec_pretty(&doc).map_err(|e| e.to_string())?;
        if bytes.ends_with(b"\n") {
            out.push(b'\n');
        }

        let name = real
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let temp = real.with_file_name(format!(
            ".{name}.herdr-{}-{}.tmp",
            std::process::id(),
            rand::random::<u64>()
        ));
        let written = (|| -> std::io::Result<()> {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp)?;
            file.write_all(&out)?;
            file.sync_all()?;
            std::fs::set_permissions(&temp, metadata.permissions())
        })();
        if let Err(error) = written {
            let _ = std::fs::remove_file(&temp);
            return Err(format!("Could not update tasks file: {}", error.kind()));
        }
        let unchanged = std::fs::metadata(&real)
            .ok()
            .is_some_and(|now| file_stamp(&now) == file_stamp(&metadata));
        if !unchanged {
            let _ = std::fs::remove_file(&temp);
            continue;
        }
        return match std::fs::rename(&temp, &real) {
            Ok(()) => Ok(true),
            Err(error) => {
                let _ = std::fs::remove_file(&temp);
                Err(format!("Could not update tasks file: {}", error.kind()))
            }
        };
    }
    Err("Tasks file kept changing; try again".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn open_rows_float_above_done_rows_keeping_each_groups_order() {
        let rows = |marks: &[(Mark, &str)]| Tasks {
            rows: marks.iter().map(|(m, t)| Row::new(*m, *t, "x")).collect(),
        };
        let sorted = rows(&[
            (Mark::Done, "d1"),
            (Mark::Run, "r1"),
            (Mark::Done, "d2"),
            (Mark::Stuck, "s1"),
            (Mark::Approve, "a1"),
            (Mark::Ready, "new"),
        ])
        .open_first();
        let titles: Vec<&str> = sorted.rows.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(titles, ["r1", "s1", "a1", "new", "d1", "d2"]);
    }

    #[test]
    fn the_polled_snapshot_lists_a_new_ready_row_above_done_rows() {
        let dir = std::env::temp_dir().join(format!(
            "herdr-open-first-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tasks.json");
        std::fs::write(
            &path,
            r#"{"rows":[{"mark":"done","title":"old","who":"a"},{"mark":"ready","title":"fresh","who":"b"}]}"#,
        )
        .unwrap();
        let mut watcher = TasksWatcher::new(Some(path.clone()));
        let mut snapshot = TasksSnapshot::default();
        watcher.poll(Instant::now(), &mut snapshot);
        let rows = snapshot.tasks.unwrap().rows;
        assert_eq!(rows[0].title, "fresh");
        assert_eq!(rows[1].title, "old");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dispatch_title_is_the_first_line_shortened_and_never_a_slash_command() {
        assert_eq!(dispatch_title("  Port the fixes\nmore"), "Port the fixes");
        assert_eq!(
            dispatch_title("\n\nSecond line first\n"),
            "Second line first"
        );
        assert_eq!(dispatch_title("/who"), "");
        assert_eq!(dispatch_title("   \n "), "");
        let long = "x".repeat(200);
        let title = dispatch_title(&long);
        assert_eq!(title.chars().count(), 80);
        assert!(title.ends_with('…'));
    }

    #[test]
    fn record_dispatch_adds_or_reopens_a_row_and_keeps_the_rest_of_the_file() {
        let dir = std::env::temp_dir().join(format!(
            "herdr-record-dispatch-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tasks.json");
        std::fs::write(
            &path,
            r#"{"rows":[{"mark":"done","title":"A","who":"Sol","note":"old"},{"mark":"wait","title":"B","who":"Sol"}],"extension":[1]}"#,
        )
        .unwrap();
        // a finished row of the same name is history: the new work is a new row
        assert!(record_dispatch(&path, "A", "Sol", "A").unwrap());
        // an open row is reopened as Running instead of being repeated
        assert!(record_dispatch(&path, "B", "Sol", "B").unwrap());
        // already Running: nothing to change
        assert!(!record_dispatch(&path, "B", "Sol", "B").unwrap());
        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let rows = doc["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0]["mark"], "done");
        assert_eq!(rows[0]["note"], "old");
        assert_eq!(rows[1]["mark"], "run");
        assert_eq!(rows[2]["mark"], "run");
        assert_eq!(rows[2]["title"], "A");
        assert!(
            rows[2].get("summary").is_none(),
            "the title already says it all"
        );
        assert_eq!(doc["extension"], serde_json::json!([1]));
        assert!(record_dispatch(&dir.join("missing.json"), "A", "Sol", "A").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tasks_format_all_marks_and_validation() {
        let tasks:Tasks=serde_json::from_str(r#"{"rows":[{"mark":"run","title":"one","who":"owner"},{"mark":"approve","title":"two","who":"you"},{"mark":"ready","title":"three","who":""},{"mark":"wait","title":"four","who":""},{"mark":"stuck","title":"five","who":""},{"mark":"done","title":"six","who":""}],"extension":true}"#).unwrap();
        assert_eq!(tasks.rows.len(), 6);
        for invalid in [
            r#"{}"#,
            r#"{"rows":[{"mark":"other","title":"x","who":""}]}"#,
            r#"{"rows":[{"mark":"ready","title":"x"}]}"#,
        ] {
            assert!(serde_json::from_str::<Tasks>(invalid).is_err());
        }
        let config: crate::config::Config = toml::from_str("tasks_file = '~/tasks.json'").unwrap();
        assert_eq!(config.tasks_file.as_deref(), Some("~/tasks.json"));
        assert_eq!(
            resolve_path(Some("~/tasks.json"), Some("/synthetic".into())),
            Some(PathBuf::from("/synthetic/tasks.json"))
        );
        assert!(resolve_path(Some("~/tasks.json"), None).is_none());
        assert!(resolve_path(Some(""), None).is_none());
    }
    #[test]
    fn tasks_missing_broken_recovery_throttle_and_removal() {
        let path = std::env::temp_dir().join(format!(
            "tasks-column-{}-{}.json",
            std::process::id(),
            rand::random::<u64>()
        ));
        let mut watcher = TasksWatcher::new(Some(path.clone()));
        let mut snapshot = TasksSnapshot::default();
        let now = Instant::now();
        assert!(!watcher.poll(now, &mut snapshot));
        assert!(!snapshot.configured);
        std::fs::write(&path, "broken").unwrap();
        assert!(!watcher.poll(now + Duration::from_secs(1), &mut snapshot));
        assert!(watcher.poll(now + POLL_INTERVAL, &mut snapshot));
        assert!(snapshot.configured && snapshot.error.is_some());
        std::fs::write(&path, r#"{"rows":[]}"#).unwrap();
        assert!(watcher.poll(now + POLL_INTERVAL * 2, &mut snapshot));
        assert!(snapshot.tasks.is_some() && snapshot.error.is_none());
        assert!(!watcher.poll(now + POLL_INTERVAL * 3, &mut snapshot));
        std::fs::write(
            &path,
            r#"{"rows":[{"mark":"run","title":"changed","who":"owner"}]}"#,
        )
        .unwrap();
        assert!(watcher.poll(now + POLL_INTERVAL * 4, &mut snapshot));
        assert_eq!(snapshot.tasks.as_ref().unwrap().rows[0].title, "changed");
        watcher.set_path(Some(path.with_extension("absent")));
        assert!(watcher.poll(now + POLL_INTERVAL * 4, &mut snapshot));
        assert!(!snapshot.configured);
        watcher.set_path(None);
        assert!(!watcher.poll(now + POLL_INTERVAL * 4, &mut snapshot));
        assert!(watcher.deadline().is_none());
    }

    fn temp_file(label: &str, content: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "tasks-{label}-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tasks.json");
        std::fs::write(&path, content).unwrap();
        path
    }

    fn rows_of(json: &str) -> Vec<Row> {
        serde_json::from_str::<Tasks>(json).unwrap().rows
    }

    #[test]
    fn rows_without_the_new_fields_still_load_and_new_fields_are_optional() {
        let old = rows_of(r#"{"rows":[{"mark":"ready","title":"old","who":"Sol"}]}"#);
        assert_eq!(old[0], Row::new(Mark::Ready, "old", "Sol"));
        assert!(old[0].pane.is_none() && old[0].prompt.is_none());
        assert!(old[0].command.is_none() && old[0].cwd.is_none());

        let full = rows_of(
            r#"{"rows":[{"mark":"run","title":"t","who":"Sol","pane":"Sol-2","prompt":"go",
            "command":"make test","cwd":"~/code","future":1}]}"#,
        );
        assert_eq!(full[0].pane.as_deref(), Some("Sol-2"));
        assert_eq!(full[0].prompt.as_deref(), Some("go"));
        assert_eq!(full[0].command.as_deref(), Some("make test"));
        assert_eq!(full[0].cwd.as_deref(), Some("~/code"));
        // Still strict about what was already required, and about types.
        for invalid in [
            r#"{"rows":[{"mark":"ready","title":"x"}]}"#,
            r#"{"rows":[{"mark":"ready","title":"x","who":"","pane":3}]}"#,
        ] {
            assert!(serde_json::from_str::<Tasks>(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn status_labels_are_plain_english_for_every_mark() {
        let all = [
            (Mark::Run, "Running"),
            (Mark::Approve, "Waiting for approval"),
            (Mark::Ready, "Ready to start"),
            (Mark::Wait, "Waiting"),
            (Mark::Stuck, "Stuck"),
            (Mark::Done, "Done"),
        ];
        for (mark, label) in all {
            assert_eq!(mark.label(), label);
            assert_eq!(mark.header("Sol"), format!("{label} · Sol"));
            assert_eq!(mark.header("  "), label, "no owner, no separator");
        }
        assert_eq!(Mark::Run.header("a\nb"), "Running · a b");
    }

    #[test]
    fn menu_entries_header_labels_actions_and_enabled_state() {
        let labels = |mark, who| {
            menu_entries(mark, who)
                .into_iter()
                .map(|e| e.label)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            labels(Mark::Ready, "Sol"),
            [
                "Ready to start · Sol",
                "Start task",
                "Ask owner for status",
                "Inspect task",
                "Focus owner pane",
                "Set status: Ready",
                "Set status: Running",
                "Set status: Stuck",
                "Set status: Done",
            ]
        );
        assert_eq!(labels(Mark::Run, "Sol")[1], "Continue task");
        assert_eq!(labels(Mark::Stuck, "Sol")[1], "Continue task");
        assert_eq!(labels(Mark::Approve, "you")[2], "Ask owner for review");

        let ready = menu_entries(Mark::Ready, "Sol");
        assert_eq!(ready[0].action, None);
        assert!(!ready[0].enabled, "the header is text, not a choice");
        assert_eq!(ready[1].action, Some(MenuAction::Start));
        assert_eq!(ready[3].action, Some(MenuAction::Inspect));
        assert_eq!(ready[8].action, Some(MenuAction::SetMark(Mark::Done)));
        // The status a row already has is not offered as a change.
        let enabled = |entries: &[MenuEntry]| entries.iter().map(|e| e.enabled).collect::<Vec<_>>();
        assert_eq!(
            enabled(&ready),
            [false, true, true, true, true, false, true, true, true]
        );
        let run = menu_entries(Mark::Run, "Sol");
        assert_eq!(
            enabled(&run),
            [false, true, true, true, true, true, false, true, true]
        );
        // Done work cannot be started or asked about, but can be read and reopened.
        let done = menu_entries(Mark::Done, "Sol");
        assert_eq!(
            enabled(&done),
            [false, false, false, true, true, true, true, true, false]
        );
        assert_eq!(MENU_FIRST_ACTION, 1);
        assert!(ready[MENU_FIRST_ACTION].enabled);
    }

    #[test]
    fn dispatch_and_ask_prompts_targets_and_command_safety() {
        let mut row = Row::new(Mark::Ready, "  Port the fixes  ", "Sol");
        assert_eq!(row.dispatch_prompt(), "Start this task: Port the fixes");
        row.mark = Mark::Run;
        assert_eq!(row.dispatch_prompt(), "Resume this task: Port the fixes");
        row.prompt = Some("  do the thing\nthen stop ".into());
        assert_eq!(row.dispatch_prompt(), "do the thing\nthen stop");
        row.prompt = Some("   ".into());
        assert_eq!(row.dispatch_prompt(), "Resume this task: Port the fixes");

        assert_eq!(row.pane_targets(), ["Sol"]);
        row.pane = Some(" Sol-2 ".into());
        assert_eq!(row.pane_targets(), ["Sol-2", "Sol"]);
        row.pane = Some("Sol".into());
        assert_eq!(row.pane_targets(), ["Sol"], "no duplicates");
        row.who = String::new();
        row.pane = None;
        assert!(row.pane_targets().is_empty());

        let ask = Row::new(Mark::Wait, "Ship it", "Sol").ask_prompt();
        assert!(ask.starts_with("Status request: \"Ship it\""), "{ask}");
        let review = Row::new(Mark::Approve, "Ship it", "Sol").ask_prompt();
        assert!(
            review.starts_with("Review request: \"Ship it\""),
            "{review}"
        );

        assert!(command_is_safe("cargo test -p herdr"));
        assert!(!command_is_safe("ls\nrm -rf x"));
        assert!(!command_is_safe("ls\r"));
        assert!(!command_is_safe("a\u{1b}[31m"));
        let mut cmd = Row::new(Mark::Ready, "t", "");
        cmd.command = Some("  make  ".into());
        cmd.cwd = Some("~/work".into());
        assert_eq!(cmd.command_line(), Some("make"));
        assert_eq!(
            cmd.command_cwd(Some("/home/x".as_ref())),
            Some(PathBuf::from("/home/x/work"))
        );
        assert_eq!(cmd.command_cwd(None), None);
    }

    #[test]
    fn summary_and_details_parse_and_unknown_fields_survive_a_mark_change() {
        let json = r#"{"rows":[{"mark":"ready","title":"Port","who":"Sol",
            "summary":"Port the two fixes.","details":"Long notes.\nSecond line.",
            "note":"keep me"}],"extension":{"a":1}}"#;
        let rows = rows_of(json);
        assert_eq!(rows[0].summary.as_deref(), Some("Port the two fixes."));
        assert_eq!(
            rows[0].details.as_deref(),
            Some("Long notes.\nSecond line.")
        );
        let plain = rows_of(r#"{"rows":[{"mark":"ready","title":"x","who":""}]}"#);
        assert!(plain[0].summary.is_none() && plain[0].details.is_none());

        let path = temp_file("summary-roundtrip", json);
        assert_eq!(set_mark(&path, 0, "Port", "Sol", Mark::Run), Ok(true));
        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(doc["rows"][0]["mark"], "run");
        assert_eq!(doc["rows"][0]["summary"], "Port the two fixes.");
        assert_eq!(doc["rows"][0]["details"], "Long notes.\nSecond line.");
        assert_eq!(doc["rows"][0]["note"], "keep me");
        assert_eq!(doc["extension"]["a"], 1);
    }

    #[test]
    fn dispatch_prompt_is_title_then_blank_line_then_summary() {
        let mut row = Row::new(Mark::Ready, "  Port the fixes  ", "Sol");
        // No summary: the instruction alone, as before.
        assert_eq!(row.dispatch_prompt(), "Start this task: Port the fixes");
        // A blank or spaces-only summary is no summary.
        row.summary = Some("   ".into());
        assert_eq!(row.dispatch_prompt(), "Start this task: Port the fixes");
        row.summary = Some("  Two fixes, then stop. ".into());
        assert_eq!(
            row.dispatch_prompt(),
            "Start this task: Port the fixes\n\nTwo fixes, then stop."
        );
        row.mark = Mark::Run;
        assert!(row
            .dispatch_prompt()
            .starts_with("Resume this task: Port the fixes\n\n"));
        // An explicit prompt is what the owner wrote, so it is sent as it is.
        row.prompt = Some("exact words".into());
        assert_eq!(row.dispatch_prompt(), "exact words");
    }

    #[test]
    fn the_word_you_names_the_person_not_a_pane() {
        let mut row = Row::new(Mark::Approve, "Ship it", "you");
        assert!(
            row.pane_targets().is_empty(),
            "\"you\" is never a pane name"
        );
        row.who = "You".into();
        assert!(row.pane_targets().is_empty(), "case does not matter");
        row.pane = Some("Sol".into());
        assert_eq!(row.pane_targets(), ["Sol"], "an assigned pane still counts");
        assert_eq!(
            Row::new(Mark::Ready, "t", "Sol").pane_targets(),
            ["Sol"],
            "a real owner name still counts"
        );
    }

    #[test]
    fn selection_skips_done_rows_clamps_and_follows_the_row_not_the_slot() {
        let mut rows = rows_of(
            r#"{"rows":[{"mark":"done","title":"d0","who":""},{"mark":"ready","title":"a","who":""},
            {"mark":"run","title":"b","who":""},{"mark":"done","title":"d1","who":""},
            {"mark":"stuck","title":"c","who":""}]}"#,
        );
        assert_eq!(open_indices(&rows), [1, 2, 4]);
        let mut ui = TasksUi::default();
        assert!(!ui.select(&rows, 0), "done rows are history");
        assert!(!ui.select(&rows, 99));
        assert!(ui.selected.is_none());

        assert!(ui.begin_keyboard_focus(&rows, 10));
        assert!(ui.keyboard_focus);
        assert_eq!(ui.selected_index(&rows), Some(1));
        ui.move_selection(&rows, true, 10);
        assert_eq!(ui.selected_index(&rows), Some(2));
        ui.move_selection(&rows, true, 10);
        assert_eq!(ui.selected_index(&rows), Some(4), "skips the done row");
        ui.move_selection(&rows, true, 10);
        assert_eq!(ui.selected_index(&rows), Some(4), "clamped at the end");
        ui.move_selection(&rows, false, 2);
        assert_eq!(ui.selected_index(&rows), Some(2));
        // Only the lines on screen can be reached.
        ui.move_selection(&rows, true, 2);
        assert_eq!(ui.selected_index(&rows), Some(2));

        // The producer reorders the file: the same task stays selected.
        rows.swap(1, 2);
        assert_eq!(ui.selected_index(&rows), Some(1));
        // It finishes: nothing is selected any more.
        rows[1].mark = Mark::Done;
        assert_eq!(ui.selected_index(&rows), None);
        // It disappears: same.
        rows.remove(1);
        assert_eq!(ui.selected_index(&rows), None);

        assert!(!ui.begin_keyboard_focus(&[], 5));
        assert!(!ui.keyboard_focus && ui.selected.is_none());
        assert!(
            !ui.begin_keyboard_focus(&rows, 0),
            "nothing visible, nothing to focus"
        );
    }

    #[test]
    fn task_ref_finds_a_row_after_the_file_is_reordered() {
        let rows = rows_of(
            r#"{"rows":[{"mark":"ready","title":"a","who":"x"},{"mark":"ready","title":"b","who":"y"},
            {"mark":"ready","title":"b","who":"z"}]}"#,
        );
        let by_index = TaskRef::of(1, &rows[1]);
        assert_eq!(by_index.find(&rows).map(|(i, _)| i), Some(1));
        let stale = TaskRef {
            index: 0,
            ..by_index.clone()
        };
        assert_eq!(stale.find(&rows).map(|(i, _)| i), Some(1));
        let owner_matters = TaskRef::of(2, &rows[2]);
        assert_eq!(owner_matters.find(&rows).map(|(i, _)| i), Some(2));
        let gone = TaskRef {
            index: 0,
            title: "zz".into(),
            who: "x".into(),
        };
        assert!(gone.find(&rows).is_none());
    }

    #[test]
    fn set_mark_changes_one_row_and_keeps_everything_else() {
        let original = "{\n  \"rows\": [\n    {\"mark\": \"ready\", \"title\": \"one\", \"who\": \"Sol\", \"note\": \"keep me\"},\n    {\"mark\": \"wait\", \"title\": \"two\", \"who\": \"you\", \"prompt\": \"p\"}\n  ],\n  \"extension\": {\"a\": [1, 2]}\n}\n";
        let path = temp_file("setmark", original);
        assert_eq!(set_mark(&path, 1, "two", "you", Mark::Run), Ok(true));
        let after: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let before: serde_json::Value = serde_json::from_str(original).unwrap();
        assert_eq!(after["rows"][1]["mark"], "run");
        assert_eq!(after["rows"][0], before["rows"][0], "other rows untouched");
        assert_eq!(after["rows"][0]["note"], "keep me");
        assert_eq!(after["rows"][1]["prompt"], "p");
        assert_eq!(
            after["extension"], before["extension"],
            "unknown fields kept"
        );
        assert!(std::fs::read_to_string(&path).unwrap().ends_with('\n'));
        // The result still loads as tasks.
        assert!(serde_json::from_slice::<Tasks>(&std::fs::read(&path).unwrap()).is_ok());
        // Same mark again changes nothing and says so.
        let stamp = std::fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(set_mark(&path, 1, "two", "you", Mark::Run), Ok(false));
        assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), stamp);
    }

    #[test]
    fn set_mark_finds_a_moved_row_and_refuses_a_missing_or_wrong_one() {
        let path = temp_file(
            "moved",
            r#"{"rows":[{"mark":"ready","title":"b","who":"y"},{"mark":"ready","title":"a","who":"x"}]}"#,
        );
        // The list was drawn when "a" was first.
        assert_eq!(set_mark(&path, 0, "a", "x", Mark::Stuck), Ok(true));
        let rows = rows_of(&std::fs::read_to_string(&path).unwrap());
        assert_eq!(rows[0].mark, Mark::Ready);
        assert_eq!(rows[1].mark, Mark::Stuck);
        assert!(set_mark(&path, 0, "a", "someone else", Mark::Done).is_err());
        assert!(set_mark(&path, 5, "nope", "x", Mark::Done).is_err());
        assert_eq!(
            rows_of(&std::fs::read_to_string(&path).unwrap())[1].mark,
            Mark::Stuck,
            "a refused update writes nothing"
        );
        std::fs::write(&path, "broken").unwrap();
        assert!(set_mark(&path, 0, "a", "x", Mark::Done).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "broken");
        assert!(set_mark(&path.with_extension("absent"), 0, "a", "x", Mark::Done).is_err());
    }

    #[test]
    fn set_mark_replaces_atomically_and_leaves_no_temporary_file() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let path = temp_file(
            "atomic",
            r#"{"rows":[{"mark":"ready","title":"a","who":"x"}]}"#,
        );
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        let inode = std::fs::metadata(&path).unwrap().ino();
        assert_eq!(set_mark(&path, 0, "a", "x", Mark::Run), Ok(true));
        // A new file was renamed over the old one, not written into it.
        assert_ne!(std::fs::metadata(&path).unwrap().ino(), inode);
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o640
        );
        let names: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["tasks.json"], "temporary files are cleaned up");
    }

    #[test]
    fn set_mark_updates_the_target_of_a_symlink_instead_of_replacing_the_link() {
        let real = temp_file(
            "link",
            r#"{"rows":[{"mark":"ready","title":"a","who":"x"}]}"#,
        );
        let link = real.with_file_name("link.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(set_mark(&link, 0, "a", "x", Mark::Done), Ok(true));
        assert!(std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            rows_of(&std::fs::read_to_string(&real).unwrap())[0].mark,
            Mark::Done
        );
    }
}
