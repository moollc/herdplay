//! What the Tasks column asks the app to do: start or continue a task, ask its
//! owner about it, jump to the owner's pane, or change its status.
//!
//! The column only records a `TaskRequest`; the panes and the tasks file are
//! reached from here. A start request queues work for a pane, and a clean
//! completion releases the next requested task.
use super::{
    state::{Mode, ToastKind},
    terminal_targets::{TerminalTarget, TerminalTargetError},
    App,
};
use crate::{
    detect::AgentState,
    events::AppEvent,
    layout::PaneId,
    tasks::{Mark, QueueState, Row, TaskRef, TaskRequest},
};
use std::{path::PathBuf, time::Instant};

/// Why a task could not be acted on, in words fit for a toast.
type Trouble = String;

impl App {
    /// Capture a question only after the agent prompt was accepted for send.
    pub(crate) fn record_qa_prompt(&mut self, pane_id: PaneId, target: &str, prompt: &str) {
        if self
            .state
            .terminal_state_for_pane(pane_id)
            .is_some_and(|terminal| {
                terminal.overseer.is_space_overseer() || terminal.overseer.is_session_overlord()
            })
        {
            return;
        }
        let name = self
            .state
            .terminal_id_for_any_pane(pane_id)
            .and_then(|id| crate::pane_names::effective_name(&self.state.terminals, &id))
            .unwrap_or_else(|| target.to_string());
        if self
            .state
            .qa
            .record_prompt(pane_id, &name, prompt, crate::qa::now_epoch())
            .is_some()
        {
            self.state.qa.persist_default();
            self.render_dirty
                .store(true, std::sync::atomic::Ordering::Release);
            self.render_notify.notify_one();
        }
    }

    /// Carry out the request the Tasks column left behind, if there is one.
    pub(crate) fn process_task_request(&mut self) {
        let Some(request) = self.state.task_request.take() else {
            return;
        };
        match request {
            TaskRequest::Start(task) => self.start_task(&task),
            TaskRequest::Ask(task) => self.ask_task_owner(&task),
            TaskRequest::Focus(task) => self.focus_task_owner(&task),
            TaskRequest::SetMark(task, mark) => self.set_task_status(&task, mark),
        }
    }

    fn task_row(&self, task: &TaskRef) -> Result<Row, Trouble> {
        self.state
            .tasks
            .tasks
            .as_ref()
            .and_then(|tasks| task.find(&tasks.rows))
            .map(|(_, row)| row.clone())
            .ok_or_else(|| "The task is no longer in the tasks file".to_string())
    }

    fn task_toast(&mut self, kind: ToastKind, title: &str, context: String) {
        self.show_composer_toast(kind, title, context, None);
    }

    /// The live pane a row belongs to: its `pane`, else its owner's name.
    /// A name that matches several panes is reported, not guessed at.
    fn live_pane_for(&self, row: &Row) -> Result<TerminalTarget, Trouble> {
        let mut ambiguous = None;
        for name in row.pane_targets() {
            match self.resolve_terminal_target(name) {
                Ok(target) => return Ok(target),
                Err(TerminalTargetError::Ambiguous { target, .. }) => {
                    ambiguous = Some(format!("{target} matches more than one pane"));
                }
                Err(TerminalTargetError::NotFound { .. }) => {}
            }
        }
        Err(ambiguous.unwrap_or_else(|| {
            let owner = row.pane.as_deref().unwrap_or(&row.who).trim();
            if owner.is_empty() {
                "This task has no owner pane".to_string()
            } else {
                format!("No live pane named {owner}")
            }
        }))
    }

    /// Type a prompt into a pane, and press Enter, only if an agent is in it.
    /// Every pane has a name a task can match, and a prompt typed into a plain
    /// shell would run as a command.
    fn deliver_to_agent(
        &mut self,
        pane_id: crate::layout::PaneId,
        prompt: &str,
    ) -> Result<(), Trouble> {
        self.require_task_agent(pane_id)?;
        self.send_agent_task(pane_id, prompt)
            .map_err(|(_, why)| why)
    }

    fn show_pane(&mut self, target: &TerminalTarget) {
        self.state
            .focus_pane_in_workspace(target.ws_idx, target.pane_id);
        self.state.mode = Mode::Terminal;
    }

    fn require_task_agent(&self, pane_id: PaneId) -> Result<(), Trouble> {
        if self
            .state
            .terminal_state_for_pane(pane_id)
            .is_some_and(crate::terminal::TerminalState::is_agent_terminal)
        {
            Ok(())
        } else {
            Err("That pane is not running an agent, so nothing was typed into it".into())
        }
    }

    /// Start or queue a task on its assigned pane, or the focused agent when
    /// the row has neither a live assignment nor a command to run.
    pub(crate) fn start_task(&mut self, task: &TaskRef) {
        let row = match self.task_row(task) {
            Ok(row) => row,
            Err(why) => return self.task_toast(ToastKind::NeedsAttention, "task", why),
        };
        if !row.can_start() {
            return self.task_toast(
                ToastKind::NeedsAttention,
                "task is done",
                "Set its status to Ready or Running to work on it again".into(),
            );
        }
        let target = self.live_pane_for(&row);
        let (pane_id, target) = match target {
            Ok(target) => (target.pane_id, Some(target)),
            Err(_) if row.command_line().is_some() => {
                match self.start_task_command(&row) {
                    Ok(()) => {
                        let result = self.mark_task(task, Mark::Run);
                        let context = match result {
                            Ok(_) => format!("{}: started in a new terminal", row.title.trim()),
                            Err(why) => format!(
                                "{}: started in a new terminal, but {why}",
                                row.title.trim()
                            ),
                        };
                        self.task_toast(
                            ToastKind::Finished,
                            &format!("{} task", row.verb()),
                            context,
                        );
                    }
                    Err(why) => self.task_toast(
                        ToastKind::NeedsAttention,
                        &format!("could not {} task", row.verb()),
                        why,
                    ),
                }
                return;
            }
            Err(why) => {
                let focused = self
                    .state
                    .active
                    .and_then(|ws_idx| self.state.workspaces.get(ws_idx))
                    .and_then(crate::workspace::Workspace::focused_pane_id);
                let Some(pane_id) = focused else {
                    return self.task_toast(ToastKind::NeedsAttention, "could not start task", why);
                };
                (pane_id, None)
            }
        };
        if let Err(why) = self.require_task_agent(pane_id) {
            return self.task_toast(
                ToastKind::NeedsAttention,
                &format!("could not {} task", row.verb()),
                why,
            );
        }

        let state = self
            .state
            .terminal_state_for_pane(pane_id)
            .map(|terminal| terminal.state);
        let available = matches!(state, Some(AgentState::Idle | AgentState::Unknown));
        let rows = self
            .state
            .tasks
            .tasks
            .as_ref()
            .map_or(&[][..], |tasks| tasks.rows.as_slice());
        let queue = self.task_queues.entry(pane_id).or_default();
        if state == Some(AgentState::Idle) && queue.state != QueueState::Ready {
            // Retry the paused head explicitly, or skip rows that were
            // removed or marked Done while the queue was paused.
            if queue.active.as_ref().is_some_and(|task| {
                task.find(rows)
                    .is_none_or(|(_, row)| row.mark == Mark::Done)
            }) {
                queue.active = None;
            }
            while queue.pending.front().is_some_and(|task| {
                task.find(rows)
                    .is_none_or(|(_, row)| row.mark == Mark::Done)
            }) {
                queue.pending.pop_front();
            }
            if queue.head().is_none_or(|head| head.refers_to(task, rows)) {
                if let Some(active) = queue.active.take() {
                    queue.pending.push_front(active);
                }
                queue.state = QueueState::Ready;
            }
        }
        let added = queue.enqueue(task.clone(), rows);
        if !added && !(available && queue.state == QueueState::Ready && queue.active.is_none()) {
            return;
        }

        if state == Some(AgentState::Blocked) && queue.state == QueueState::Ready {
            self.task_queue_issue(
                pane_id,
                QueueState::Blocked,
                "the assigned pane is blocked",
                false,
            );
        } else if available && queue.state == QueueState::Ready && queue.active.is_none() {
            if self.dispatch_queued_task(pane_id, false) {
                if let Some(target) = &target {
                    self.show_pane(target);
                }
            }
        } else {
            self.task_toast(
                ToastKind::Finished,
                "queued task",
                row.title.trim().to_string(),
            );
        }
    }

    /// A prompt was handed to an agent through `agent prompt`. Show it in the
    /// Tasks list as Running, and let the pane's own state finish it: the row
    /// turns Done when the agent's turn ends, like a task started from the list.
    /// Does nothing when no tasks file is set up, for slash commands, or when
    /// the pane already has a task of its own in progress (that one keeps the pane).
    pub(crate) fn record_dispatched_task(&mut self, pane_id: PaneId, target: &str, prompt: &str) {
        // Reports sent back to a space overseer or overlord are replies, not tasks.
        if self
            .state
            .terminal_state_for_pane(pane_id)
            .is_some_and(|terminal| {
                terminal.overseer.is_space_overseer() || terminal.overseer.is_session_overlord()
            })
        {
            return;
        }
        let Some(path) = self.tasks_watcher.path().map(std::path::Path::to_path_buf) else {
            return;
        };
        let title = crate::tasks::dispatch_title(prompt);
        let who = target.trim();
        if title.is_empty() || who.is_empty() {
            return;
        }
        if crate::tasks::record_dispatch(&path, &title, who, prompt).is_err() {
            return;
        }
        self.tasks_watcher.refresh(&mut self.state.tasks);
        let Some(task) = self.state.tasks.tasks.as_ref().and_then(|tasks| {
            tasks
                .rows
                .iter()
                .enumerate()
                .rev()
                .find(|(_, row)| row.title == title && row.who == who && row.mark == Mark::Run)
                .map(|(index, row)| TaskRef::of(index, row))
        }) else {
            return;
        };
        let queue = self.task_queues.entry(pane_id).or_default();
        if queue.active.is_none() && queue.pending.is_empty() {
            queue.active = Some(task);
            queue.dispatched_at = Some(Instant::now());
            queue.saw_working = false;
            queue.state = QueueState::Ready;
        }
    }

    fn start_task_command(&mut self, row: &Row) -> Result<(), Trouble> {
        let command = row.command_line().ok_or("the task has no command")?;
        if !crate::tasks::command_is_safe(command) {
            return Err("The task's command has a line break or control character".into());
        }
        let cwd = self.task_command_cwd(row)?;
        let pane_id = self
            .start_hidden_terminal(cwd, command)
            .map_err(|err| self.agent_start_error_body(err).message)?;
        self.focus_composer_started_agent(pane_id, false);
        Ok(())
    }

    fn dispatch_queued_task(&mut self, pane_id: PaneId, automatic: bool) -> bool {
        while let Some(task) = self
            .task_queues
            .get(&pane_id)
            .and_then(|queue| queue.pending.front())
            .cloned()
        {
            let row = match self.task_row(&task) {
                Ok(row) => row,
                Err(why) => {
                    self.task_queue_issue(pane_id, QueueState::Paused, &why, false);
                    return false;
                }
            };
            if !row.can_start() {
                if let Some(queue) = self.task_queues.get_mut(&pane_id) {
                    queue.pending.pop_front();
                }
                continue;
            }
            if automatic && matches!(row.mark, Mark::Approve | Mark::Stuck) {
                let reason = format!("the task status is {}", row.mark.label());
                self.task_queue_issue(pane_id, QueueState::Paused, &reason, false);
                return false;
            }
            if self
                .live_pane_for(&row)
                .is_ok_and(|target| target.pane_id != pane_id)
            {
                self.task_queue_issue(
                    pane_id,
                    QueueState::Paused,
                    "the task is now assigned to another pane",
                    false,
                );
                if let Some(queue) = self.task_queues.get_mut(&pane_id) {
                    queue.pending.pop_front();
                }
                return false;
            }
            let dispatched_at = Instant::now();
            if let Err(why) = self.deliver_to_agent(pane_id, &row.dispatch_prompt()) {
                self.task_queue_issue(pane_id, QueueState::Paused, &why, true);
                return false;
            }
            if let Some(queue) = self.task_queues.get_mut(&pane_id) {
                queue.active = queue.pending.pop_front();
                queue.dispatched_at = Some(dispatched_at);
                queue.saw_working = false;
            }
            if let Err(why) = self.mark_task(&task, Mark::Run) {
                self.task_queue_issue(pane_id, QueueState::Paused, &why, false);
            } else {
                self.task_toast(
                    ToastKind::Finished,
                    &format!("{} task", row.verb()),
                    row.title.trim().to_string(),
                );
            }
            return true;
        }
        self.task_queues.remove(&pane_id);
        false
    }

    fn task_queue_issue(
        &mut self,
        pane_id: PaneId,
        state: QueueState,
        reason: &str,
        mark_stuck: bool,
    ) {
        let Some(queue) = self.task_queues.get_mut(&pane_id) else {
            return;
        };
        if queue.state == state || queue.state == QueueState::Paused {
            return;
        }
        queue.state = state;
        queue.marked_blocked_task = false;
        let Some(task) = queue.head().cloned() else {
            return;
        };
        let mut context = format!("{}: {reason}", task.title.trim());
        if mark_stuck {
            self.tasks_watcher.refresh(&mut self.state.tasks);
        }
        if mark_stuck
            && self
                .task_row(&task)
                .is_ok_and(|row| matches!(row.mark, Mark::Run | Mark::Ready | Mark::Wait))
        {
            match self.mark_task(&task, Mark::Stuck) {
                Ok(true) if state == QueueState::Blocked => {
                    if let Some(queue) = self.task_queues.get_mut(&pane_id) {
                        queue.marked_blocked_task = true;
                    }
                }
                Ok(_) => {}
                Err(why) => context.push_str(&format!(" ({why})")),
            }
        }
        self.task_toast(ToastKind::NeedsAttention, "task queue paused", context);
    }

    /// Capture the effective pane state before applying an event. Screen
    /// observations taken before the last dispatch cannot complete that task.
    pub(super) fn task_pane_observation(
        &self,
        event: &AppEvent,
    ) -> Option<(PaneId, AgentState, bool)> {
        let (pane_id, observed_at, exited) = match event {
            AppEvent::StateChanged {
                pane_id,
                observed_at,
                process_exited,
                ..
            } => (*pane_id, Some(*observed_at), *process_exited),
            AppEvent::HookStateReported { pane_id, .. }
            | AppEvent::TurnReported { pane_id, .. }
            | AppEvent::HookAuthorityCleared { pane_id, .. }
            | AppEvent::HookAgentReleased { pane_id, .. } => (*pane_id, None, false),
            _ => return None,
        };
        let queue = self.task_queues.get(&pane_id)?;
        if !exited
            && observed_at
                .zip(queue.dispatched_at)
                .is_some_and(|(observed, sent)| observed < sent)
        {
            return None;
        }
        Some((
            pane_id,
            self.state.terminal_state_for_pane(pane_id)?.state,
            exited,
        ))
    }

    /// Only Working -> Idle can release a queue slot. A blocked pane may
    /// briefly show an idle prompt as its dialog closes, before work resumes.
    pub(super) fn reconcile_task_pane(
        &mut self,
        pane_id: PaneId,
        previous: AgentState,
        exited: bool,
    ) {
        let Some(current) = self
            .state
            .terminal_state_for_pane(pane_id)
            .map(|terminal| terminal.state)
        else {
            return;
        };
        let Some(queue) = self.task_queues.get_mut(&pane_id) else {
            return;
        };
        let active = queue.active.is_some();
        if exited || (current == AgentState::Unknown && previous != AgentState::Unknown) {
            self.task_queue_issue(
                pane_id,
                QueueState::Paused,
                "the assigned agent exited",
                active,
            );
            return;
        }
        let can_finish = !active || queue.saw_working;
        if current == AgentState::Working {
            queue.saw_working = true;
        }
        match (queue.state, previous, current) {
            (QueueState::Ready, _, AgentState::Blocked) => {
                let reason = self
                    .state
                    .terminal_state_for_pane(pane_id)
                    .and_then(|terminal| terminal.blocked_reason)
                    .unwrap_or("the assigned pane is blocked");
                self.task_queue_issue(pane_id, QueueState::Blocked, reason, active);
            }
            (QueueState::Blocked, _, AgentState::Working) => {
                let task = queue.active.clone().filter(|_| queue.marked_blocked_task);
                queue.state = QueueState::Ready;
                if task.is_some() {
                    self.tasks_watcher.refresh(&mut self.state.tasks);
                }
                if let Some(task) =
                    task.filter(|task| self.task_row(task).is_ok_and(|row| row.mark == Mark::Stuck))
                {
                    if let Err(why) = self.mark_task(&task, Mark::Run) {
                        self.task_queue_issue(pane_id, QueueState::Paused, &why, false);
                    }
                }
            }
            (QueueState::Ready, AgentState::Working, AgentState::Idle) if can_finish => {
                let task = queue.active.clone();
                self.tasks_watcher.refresh(&mut self.state.tasks);
                if let Some(task) = task {
                    let result = self.task_row(&task).and_then(|row| match row.mark {
                        Mark::Run => self.mark_task(&task, Mark::Done).map(|_| ()),
                        Mark::Done => Ok(()),
                        mark => Err(format!("the task status is {}", mark.label())),
                    });
                    if let Err(why) = result {
                        self.task_queue_issue(pane_id, QueueState::Paused, &why, false);
                        return;
                    }
                    if let Some(queue) = self.task_queues.get_mut(&pane_id) {
                        queue.active = None;
                    }
                }
                self.dispatch_queued_task(pane_id, true);
            }
            _ => {}
        }
    }

    pub(super) fn task_pane_closed(&mut self, pane_id: PaneId) {
        self.task_queue_issue(
            pane_id,
            QueueState::Paused,
            "the assigned pane closed",
            true,
        );
        self.task_queues.remove(&pane_id);
    }

    pub(super) fn prune_closed_task_panes(&mut self) {
        let closed: Vec<_> = self
            .task_queues
            .keys()
            .copied()
            .filter(|&pane_id| self.state.terminal_state_for_pane(pane_id).is_none())
            .collect();
        for pane_id in closed {
            self.task_pane_closed(pane_id);
        }
    }

    /// The row's folder, else the active workspace's, else home.
    fn task_command_cwd(&self, row: &Row) -> Result<PathBuf, Trouble> {
        let home = std::env::var_os("HOME");
        if let Some(cwd) = row.command_cwd(home.as_deref()) {
            return if cwd.is_dir() {
                Ok(cwd)
            } else {
                Err(format!("Folder not found: {}", cwd.display()))
            };
        }
        let active = self
            .state
            .active
            .and_then(|ws_idx| self.state.workspaces.get(ws_idx))
            .and_then(|ws| {
                ws.resolved_identity_cwd_from(&self.state.terminals, &self.terminal_runtimes)
            });
        active
            .or_else(|| home.map(PathBuf::from))
            .ok_or_else(|| "No folder to start the command in".to_string())
    }

    /// Ask the owner where the task stands, or what there is to review.
    fn ask_task_owner(&mut self, task: &TaskRef) {
        let result = self.task_row(task).and_then(|row| {
            let target = self.live_pane_for(&row)?;
            self.deliver_to_agent(target.pane_id, &row.ask_prompt())?;
            Ok(row)
        });
        match result {
            Ok(row) => {
                let owner = row.pane.as_deref().unwrap_or(&row.who).trim().to_string();
                self.task_toast(
                    ToastKind::Finished,
                    "asked owner",
                    format!("{owner}: {}", row.title.trim()),
                );
            }
            Err(why) => self.task_toast(ToastKind::NeedsAttention, "could not ask owner", why),
        }
    }

    fn focus_task_owner(&mut self, task: &TaskRef) {
        let result = self
            .task_row(task)
            .and_then(|row| self.live_pane_for(&row))
            .map(|target| self.show_pane(&target));
        if let Err(why) = result {
            self.task_toast(ToastKind::NeedsAttention, "owner pane", why);
        }
    }

    fn set_task_status(&mut self, task: &TaskRef, mark: Mark) {
        if let Err(why) = self.mark_task(task, mark) {
            self.task_toast(ToastKind::NeedsAttention, "could not set status", why);
        }
    }

    /// Change a row's mark in the tasks file, then in the list on screen, so
    /// the column shows it at once instead of at the next poll. The list is
    /// left alone when the file could not be written.
    pub(crate) fn mark_task(&mut self, task: &TaskRef, mark: Mark) -> Result<bool, Trouble> {
        let path = self
            .tasks_watcher
            .path()
            .map(std::path::Path::to_path_buf)
            .ok_or_else(|| "the tasks file is not configured".to_string())?;
        let (index, row) = {
            let rows = &self
                .state
                .tasks
                .tasks
                .as_ref()
                .ok_or_else(|| "the tasks file is not loaded".to_string())?
                .rows;
            let (index, row) = task
                .find(rows)
                .ok_or_else(|| "the task is no longer in the tasks file".to_string())?;
            (index, row.clone())
        };
        let changed = crate::tasks::set_mark(&path, index, &row.title, &row.who, mark)?;
        if let Some(tasks) = self.state.tasks.tasks.as_mut() {
            if let Some((index, _)) = task.find(&tasks.rows) {
                tasks.rows[index].mark = mark;
            }
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        input::TerminalKey,
        tasks::{Tasks, TasksSnapshot},
        terminal::TerminalRuntime,
        workspace::Workspace,
    };
    use crossterm::event::{KeyCode, KeyModifiers};
    use ratatui::layout::{Direction, Rect};
    use tokio::sync::mpsc::Receiver;

    struct Fx {
        app: App,
        file: PathBuf,
        agent: crate::layout::PaneId,
        shell: crate::layout::PaneId,
        agent_rx: Receiver<bytes::Bytes>,
        shell_rx: Receiver<bytes::Bytes>,
    }

    impl Fx {
        fn new(rows: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "herdr-task-actions-{}-{}",
                std::process::id(),
                rand::random::<u64>()
            ));
            std::fs::create_dir_all(&dir).unwrap();
            let mut app = App::new(
                &crate::config::Config::default(),
                true,
                None,
                tokio::sync::mpsc::unbounded_channel().1,
                crate::api::EventHub::default(),
            );
            let mut ws = Workspace::test_new("w");
            let agent = ws.tabs[0].root_pane;
            let shell = ws.test_split(Direction::Horizontal);
            let (agent_rt, agent_rx) = TerminalRuntime::test_with_channel(80, 24);
            let (shell_rt, shell_rx) = TerminalRuntime::test_with_channel(80, 24);
            ws.tabs[0].runtimes.insert(agent, agent_rt);
            ws.tabs[0].runtimes.insert(shell, shell_rt);
            app.state.workspaces.push(ws);
            app.state.active = Some(0);
            app.state.ensure_test_terminals();
            let agent_terminal = app.state.workspaces[0].terminal_id(agent).unwrap().clone();
            app.state
                .terminals
                .get_mut(&agent_terminal)
                .unwrap()
                .set_agent_name("Sol".into());
            app.state.focus_pane_in_workspace(0, shell);
            app.state.mode = Mode::Terminal;
            app.state.view.tasks_rect = Rect::new(0, 0, 64, 14);
            let file = dir.join("tasks.json");
            app.tasks_watcher.set_path(Some(file.clone()));
            let mut fx = Self {
                app,
                file,
                agent,
                shell,
                agent_rx,
                shell_rx,
            };
            fx.set_rows(rows);
            fx
        }

        /// Write the tasks file and load it as the list on screen.
        fn set_rows(&mut self, json: &str) {
            std::fs::write(&self.file, json).unwrap();
            self.app.state.tasks = TasksSnapshot {
                configured: true,
                tasks: Some(serde_json::from_str::<Tasks>(json).unwrap()),
                error: None,
            };
        }

        fn task(&self, index: usize) -> TaskRef {
            TaskRef::of(
                index,
                &self.app.state.tasks.tasks.as_ref().unwrap().rows[index],
            )
        }

        fn task_titled(&self, title: &str) -> TaskRef {
            let rows = &self.app.state.tasks.tasks.as_ref().unwrap().rows;
            let (index, row) = rows
                .iter()
                .enumerate()
                .find(|(_, row)| row.title == title)
                .unwrap();
            TaskRef::of(index, row)
        }

        fn file_marks(&self) -> Vec<String> {
            let doc: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&self.file).unwrap()).unwrap();
            doc["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["mark"].as_str().unwrap().to_string())
                .collect()
        }

        fn screen_mark(&self, index: usize) -> Mark {
            self.app.state.tasks.tasks.as_ref().unwrap().rows[index].mark
        }

        fn focused(&self) -> Option<crate::layout::PaneId> {
            self.app.state.workspaces[0].focused_pane_id()
        }

        fn toast_kind(&self) -> Option<ToastKind> {
            self.app.state.toast.as_ref().map(|toast| toast.kind)
        }

        fn pane_state(&mut self, state: AgentState) {
            self.pane_observation(state, Instant::now());
        }

        fn pane_observation(&mut self, state: AgentState, observed_at: Instant) {
            self.app.handle_internal_event(AppEvent::StateChanged {
                pane_id: self.agent,
                agent: Some(crate::detect::Agent::Codex),
                state,
                blocked_reason: (state == AgentState::Blocked).then_some("approval required"),
                visible_blocker: state == AgentState::Blocked,
                visible_idle: state == AgentState::Idle,
                visible_working: state == AgentState::Working,
                process_exited: false,
                observed_at,
            });
        }

        async fn expect_prompt(&mut self, expected: &str) {
            let text = tokio::time::timeout(std::time::Duration::from_secs(2), async {
                let mut text = String::new();
                while !text.ends_with('\r') {
                    let bytes = self.agent_rx.recv().await.expect("pane input stays open");
                    text.push_str(&String::from_utf8_lossy(&bytes));
                }
                text
            })
            .await
            .expect("task prompt and Enter delivered");
            assert!(text.contains(expected), "{text:?}");
        }
    }

    fn drain(rx: &mut Receiver<bytes::Bytes>) -> String {
        let mut out = String::new();
        while let Ok(chunk) = rx.try_recv() {
            out.push_str(&String::from_utf8_lossy(&chunk));
        }
        out
    }

    const TWO_ROWS: &str = r#"{"rows":[
        {"mark":"ready","title":"Port the fixes","who":"Sol","prompt":"Please port the fixes now","note":"keep"},
        {"mark":"ready","title":"Run the bench","who":"nobody"}],"extension":{"a":1}}"#;

    const QUEUE_ROWS: &str = r#"{"rows":[
        {"mark":"ready","title":"first","who":"Sol","prompt":"first prompt"},
        {"mark":"ready","title":"second","who":"Sol","prompt":"second prompt"},
        {"mark":"ready","title":"third","who":"Sol","prompt":"third prompt"}]}"#;

    #[tokio::test]
    async fn stacks_tasks_in_request_order_and_releases_one_per_clean_completion() {
        let mut fx = Fx::new(QUEUE_ROWS);
        let before_dispatch = Instant::now();
        for index in [0, 2, 1, 2] {
            fx.app.start_task(&fx.task(index));
        }
        fx.expect_prompt("first prompt").await;
        assert_eq!(fx.file_marks(), ["run", "ready", "ready"]);
        assert_eq!(fx.app.task_queues[&fx.agent].pending.len(), 2);

        // Neither an idle repaint nor a buffered pre-dispatch work observation
        // can finish a task that has yet to show that it started.
        fx.pane_state(AgentState::Idle);
        fx.pane_observation(AgentState::Working, before_dispatch);
        fx.pane_state(AgentState::Idle);
        assert!(drain(&mut fx.agent_rx).is_empty());
        assert_eq!(fx.file_marks(), ["run", "ready", "ready"]);

        fx.app.state.focus_pane_in_workspace(0, fx.shell);
        for (prompt, marks) in [
            ("third prompt", ["done", "ready", "run"]),
            ("second prompt", ["done", "run", "done"]),
        ] {
            fx.pane_state(AgentState::Working);
            assert!(drain(&mut fx.agent_rx).is_empty());
            fx.pane_state(AgentState::Idle);
            fx.expect_prompt(prompt).await;
            assert_eq!(fx.file_marks(), marks);
            assert_eq!(fx.focused(), Some(fx.shell));
        }
        fx.pane_state(AgentState::Working);
        fx.pane_state(AgentState::Idle);
        assert_eq!(fx.file_marks(), ["done", "done", "done"]);
        assert!(!fx.app.task_queues.contains_key(&fx.agent));
    }

    #[tokio::test]
    async fn first_queued_task_waits_for_work_that_was_already_running() {
        let mut fx = Fx::new(QUEUE_ROWS);
        fx.pane_state(AgentState::Working);
        fx.app.start_task(&fx.task(0));
        assert!(drain(&mut fx.agent_rx).is_empty());
        assert_eq!(fx.file_marks(), ["ready", "ready", "ready"]);
        fx.pane_state(AgentState::Idle);
        fx.expect_prompt("first prompt").await;
        assert_eq!(fx.file_marks(), ["run", "ready", "ready"]);
    }

    #[tokio::test]
    async fn blocked_queue_escalates_and_waits_for_a_clean_turn_after_recovery() {
        let mut fx = Fx::new(QUEUE_ROWS);
        fx.app.start_task(&fx.task(0));
        fx.app.start_task(&fx.task(1));
        fx.expect_prompt("first prompt").await;
        fx.pane_state(AgentState::Working);
        fx.pane_state(AgentState::Blocked);
        assert_eq!(fx.toast_kind(), Some(ToastKind::NeedsAttention));
        assert!(fx
            .app
            .state
            .toast
            .as_ref()
            .unwrap()
            .context
            .contains("approval required"));
        assert_eq!(fx.file_marks(), ["stuck", "ready", "ready"]);
        fx.pane_state(AgentState::Idle);
        assert!(drain(&mut fx.agent_rx).is_empty());
        assert_eq!(fx.app.task_queues[&fx.agent].state, QueueState::Blocked);
        fx.pane_state(AgentState::Working);
        assert_eq!(fx.file_marks(), ["run", "ready", "ready"]);
        fx.pane_state(AgentState::Idle);
        fx.expect_prompt("second prompt").await;
        assert_eq!(fx.file_marks(), ["done", "run", "ready"]);
    }

    #[tokio::test]
    async fn dispatch_error_escalates_and_keeps_the_rest_of_the_queue_pending() {
        let mut fx = Fx::new(QUEUE_ROWS);
        for index in 0..3 {
            fx.app.start_task(&fx.task(index));
        }
        fx.expect_prompt("first prompt").await;
        fx.pane_state(AgentState::Working);
        fx.app.state.workspaces[0].tabs[0]
            .runtimes
            .remove(&fx.agent);
        fx.pane_state(AgentState::Idle);
        assert_eq!(fx.file_marks(), ["done", "stuck", "ready"]);
        assert_eq!(fx.toast_kind(), Some(ToastKind::NeedsAttention));
        let queue = &fx.app.task_queues[&fx.agent];
        assert_eq!(queue.state, QueueState::Paused);
        assert_eq!(queue.pending.len(), 2);
        fx.pane_state(AgentState::Working);
        fx.pane_state(AgentState::Idle);
        assert_eq!(fx.file_marks(), ["done", "stuck", "ready"]);

        let (runtime, input) = TerminalRuntime::test_with_channel(80, 24);
        fx.app.state.workspaces[0].tabs[0]
            .runtimes
            .insert(fx.agent, runtime);
        fx.agent_rx = input;
        let second = fx.task_titled("second");
        fx.app.start_task(&second);
        fx.expect_prompt("second prompt").await;
        fx.pane_state(AgentState::Working);
        fx.pane_state(AgentState::Idle);
        fx.expect_prompt("third prompt").await;
        assert_eq!(fx.file_marks(), ["done", "done", "run"]);
    }

    #[tokio::test]
    async fn an_external_approval_mark_pauses_completion_before_advancing() {
        let mut fx = Fx::new(QUEUE_ROWS);
        fx.app.start_task(&fx.task(0));
        fx.app.start_task(&fx.task(1));
        fx.expect_prompt("first prompt").await;
        fx.pane_state(AgentState::Working);
        crate::tasks::set_mark(&fx.file, 0, "first", "Sol", Mark::Approve).unwrap();
        fx.pane_state(AgentState::Idle);
        assert!(drain(&mut fx.agent_rx).is_empty());
        assert_eq!(fx.file_marks(), ["approve", "ready", "ready"]);
        assert_eq!(fx.app.task_queues[&fx.agent].state, QueueState::Paused);
        assert_eq!(fx.toast_kind(), Some(ToastKind::NeedsAttention));
    }

    #[tokio::test]
    async fn start_sends_the_prompt_to_the_owner_focuses_it_and_marks_the_task_running() {
        let mut fx = Fx::new(TWO_ROWS);
        let task = fx.task(0);
        fx.app.start_task(&task);
        let typed = drain(&mut fx.agent_rx);
        assert!(typed.contains("Please port the fixes now"), "{typed:?}");
        assert!(
            drain(&mut fx.shell_rx).is_empty(),
            "nothing goes to the shell"
        );
        assert_eq!(
            fx.focused(),
            Some(fx.agent),
            "the owner's pane has the keyboard"
        );
        assert_eq!(fx.app.state.mode, Mode::Terminal);
        assert_eq!(fx.file_marks(), ["run", "ready"], "only that row changed");
        assert_eq!(fx.screen_mark(0), Mark::Run, "the column shows it at once");
        assert_eq!(fx.screen_mark(1), Mark::Ready);
        assert_eq!(fx.toast_kind(), Some(ToastKind::Finished));
        let doc: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&fx.file).unwrap()).unwrap();
        assert_eq!(doc["rows"][0]["note"], "keep");
        assert_eq!(doc["extension"]["a"], 1);
    }

    fn prompt_agent(fx: &mut Fx, text: &str) -> String {
        fx.app.handle_agent_prompt(
            "1".into(),
            crate::api::schema::AgentPromptParams {
                target: "Sol".into(),
                text: text.into(),
            },
        )
    }

    fn file_doc(fx: &Fx) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(&fx.file).unwrap()).unwrap()
    }

    #[tokio::test]
    async fn a_prompt_sent_with_agent_prompt_shows_in_the_list_as_running() {
        let mut fx = Fx::new(r#"{"rows":[],"extension":{"keep":1}}"#);
        let reply = prompt_agent(&mut fx, "Port the fixes\nstart with the parser");
        assert!(reply.contains("\"ok\""), "{reply}");
        let typed = drain(&mut fx.agent_rx);
        assert!(typed.contains("start with the parser"), "{typed:?}");
        let doc = file_doc(&fx);
        assert_eq!(doc["rows"].as_array().unwrap().len(), 1);
        assert_eq!(doc["rows"][0]["mark"], "run");
        assert_eq!(doc["rows"][0]["title"], "Port the fixes");
        assert_eq!(doc["rows"][0]["who"], "Sol");
        assert_eq!(doc["rows"][0]["pane"], "Sol");
        assert!(doc["rows"][0]["summary"]
            .as_str()
            .unwrap()
            .contains("start with the parser"));
        assert_eq!(doc["extension"]["keep"], 1, "the rest of the file is kept");
        assert_eq!(fx.screen_mark(0), Mark::Run, "the column shows it at once");
    }

    #[tokio::test]
    async fn a_dispatched_row_finishes_when_the_agent_turn_ends() {
        let mut fx = Fx::new(r#"{"rows":[]}"#);
        prompt_agent(&mut fx, "Port the fixes");
        assert_eq!(fx.file_marks(), ["run"]);
        fx.pane_state(AgentState::Working);
        fx.pane_state(AgentState::Idle);
        assert_eq!(fx.file_marks(), ["done"], "a clean turn marks it Done");
        assert_eq!(fx.screen_mark(0), Mark::Done);
        assert!(
            !fx.app.task_queues.contains_key(&fx.agent),
            "nothing is left queued"
        );
    }

    #[tokio::test]
    async fn sending_the_same_prompt_again_does_not_add_a_second_row() {
        let mut fx = Fx::new(
            r#"{"rows":[{"mark":"ready","title":"Port the fixes","who":"Sol","note":"keep"}]}"#,
        );
        prompt_agent(&mut fx, "Port the fixes");
        prompt_agent(&mut fx, "Port the fixes");
        let doc = file_doc(&fx);
        assert_eq!(doc["rows"].as_array().unwrap().len(), 1);
        assert_eq!(
            doc["rows"][0]["mark"], "run",
            "the open row now shows Running"
        );
        assert_eq!(doc["rows"][0]["note"], "keep");
    }

    #[tokio::test]
    async fn slash_commands_and_a_missing_tasks_file_add_no_row() {
        let mut fx = Fx::new(r#"{"rows":[]}"#);
        prompt_agent(&mut fx, "/who");
        assert!(file_doc(&fx)["rows"].as_array().unwrap().is_empty());
        fx.app.tasks_watcher.set_path(None);
        let reply = prompt_agent(&mut fx, "Port the fixes");
        assert!(
            reply.contains("\"ok\""),
            "the prompt is still delivered: {reply}"
        );
        assert!(file_doc(&fx)["rows"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_dispatch_never_takes_over_a_pane_that_already_has_a_task() {
        let mut fx = Fx::new(TWO_ROWS);
        let task = fx.task(0);
        fx.app.start_task(&task);
        let before = fx.app.task_queues[&fx.agent].active.clone();
        prompt_agent(&mut fx, "Something else entirely");
        assert_eq!(
            fx.app.task_queues[&fx.agent].active, before,
            "the started task keeps the pane"
        );
        assert_eq!(file_doc(&fx)["rows"].as_array().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn a_prompt_to_an_overseer_or_overlord_pane_adds_no_row() {
        for space in [true, false] {
            let mut fx = Fx::new(r#"{"rows":[]}"#);
            let id = fx.app.state.workspaces[0]
                .terminal_id(fx.agent)
                .unwrap()
                .clone();
            let terminal = fx.app.state.terminals.get_mut(&id).unwrap();
            let kind = if space {
                crate::overseer::Kind::Space
            } else {
                crate::overseer::Kind::Chief
            };
            terminal.overseer.set_membership(kind, true);
            prompt_agent(&mut fx, "Report: all done");
            assert_eq!(
                file_doc(&fx)["rows"].as_array().unwrap().len(),
                0,
                "space={space}"
            );
            assert!(fx
                .app
                .task_queues
                .get(&fx.agent)
                .is_none_or(|q| q.active.is_none()));
        }
    }

    #[tokio::test]
    async fn resume_without_a_prompt_builds_one_from_the_title_and_pane_beats_owner() {
        let mut fx = Fx::new(
            r#"{"rows":[{"mark":"run","title":"Port the fixes","who":"you","pane":"Sol"}]}"#,
        );
        let task = fx.task(0);
        fx.app.start_task(&task);
        let typed = drain(&mut fx.agent_rx);
        assert!(
            typed.contains("Resume this task: Port the fixes"),
            "{typed:?}"
        );
        assert_eq!(fx.file_marks(), ["run"]);
        assert_eq!(fx.focused(), Some(fx.agent));
    }

    #[tokio::test]
    async fn nothing_is_ever_typed_into_a_pane_without_an_agent() {
        let mut fx = Fx::new(TWO_ROWS);
        let shell_terminal = fx.app.state.workspaces[0]
            .terminal_id(fx.shell)
            .unwrap()
            .clone();
        let shell_name = crate::pane_names::assigned_names(&fx.app.state.terminals)
            .remove(&shell_terminal)
            .unwrap();
        fx.set_rows(&format!(
            r#"{{"rows":[{{"mark":"ready","title":"t","who":"x","pane":"{shell_name}"}}]}}"#
        ));
        let task = fx.task(0);
        fx.app.start_task(&task);
        assert!(drain(&mut fx.shell_rx).is_empty());
        assert!(drain(&mut fx.agent_rx).is_empty());
        assert_eq!(fx.toast_kind(), Some(ToastKind::NeedsAttention));
        assert_eq!(
            fx.file_marks(),
            ["ready"],
            "a task nothing took stays as it was"
        );
        assert_eq!(fx.screen_mark(0), Mark::Ready);
        assert_eq!(fx.focused(), Some(fx.shell), "focus did not move");
        // The same goes for asking the owner.
        fx.app.ask_task_owner(&task);
        assert!(drain(&mut fx.shell_rx).is_empty());
        assert_eq!(fx.toast_kind(), Some(ToastKind::NeedsAttention));
    }

    #[tokio::test]
    async fn without_a_live_pane_or_command_the_prompt_goes_to_a_focused_agent_only() {
        let mut fx = Fx::new(TWO_ROWS);
        let task = fx.task(1);
        // The focused pane is a plain shell: refused, mark unchanged.
        fx.app.start_task(&task);
        assert!(drain(&mut fx.shell_rx).is_empty());
        assert_eq!(fx.toast_kind(), Some(ToastKind::NeedsAttention));
        assert_eq!(fx.file_marks(), ["ready", "ready"]);
        // Focus the agent and it is the target.
        fx.app.state.focus_pane_in_workspace(0, fx.agent);
        fx.app.start_task(&task);
        let typed = drain(&mut fx.agent_rx);
        assert!(
            typed.contains("Start this task: Run the bench"),
            "{typed:?}"
        );
        assert_eq!(fx.file_marks(), ["ready", "run"]);
        assert_eq!(fx.toast_kind(), Some(ToastKind::Finished));
    }

    #[tokio::test]
    async fn a_command_with_a_line_break_or_a_missing_folder_is_refused_before_anything_starts() {
        let mut fx = Fx::new(
            r#"{"rows":[
            {"mark":"ready","title":"a","who":"n","command":"echo hi\nrm -rf /tmp/x"},
            {"mark":"ready","title":"b","who":"n","command":"echo hi","cwd":"/definitely/not/here"}]}"#,
        );
        let detached = fx.app.state.detached_agents.len();
        for index in 0..2 {
            let task = fx.task(index);
            fx.app.start_task(&task);
            assert_eq!(
                fx.toast_kind(),
                Some(ToastKind::NeedsAttention),
                "row {index}"
            );
            assert_eq!(fx.file_marks(), ["ready", "ready"], "row {index}");
        }
        let context = fx.app.state.toast.as_ref().unwrap().context.clone();
        assert!(context.contains("Folder not found"), "{context}");
        assert_eq!(
            fx.app.state.detached_agents.len(),
            detached,
            "no terminal was started"
        );
        assert!(drain(&mut fx.agent_rx).is_empty() && drain(&mut fx.shell_rx).is_empty());
    }

    #[tokio::test]
    async fn done_tasks_are_not_started_and_missing_tasks_are_reported() {
        let mut fx = Fx::new(r#"{"rows":[{"mark":"done","title":"old","who":"Sol"}]}"#);
        let task = fx.task(0);
        fx.app.start_task(&task);
        assert!(drain(&mut fx.agent_rx).is_empty());
        assert_eq!(fx.file_marks(), ["done"]);
        assert_eq!(fx.toast_kind(), Some(ToastKind::NeedsAttention));
        fx.app.state.toast = None;
        let gone = TaskRef {
            index: 0,
            title: "gone".into(),
            who: "Sol".into(),
        };
        fx.app.start_task(&gone);
        fx.app.ask_task_owner(&gone);
        fx.app.focus_task_owner(&gone);
        assert!(drain(&mut fx.agent_rx).is_empty());
        assert_eq!(fx.toast_kind(), Some(ToastKind::NeedsAttention));
        assert_eq!(fx.file_marks(), ["done"]);
    }

    #[tokio::test]
    async fn you_and_an_approval_row_without_a_pane_go_to_the_focused_agent_with_its_summary() {
        let mut fx = Fx::new(
            r#"{"rows":[
            {"mark":"ready","title":"Run it","who":"you","summary":"Two fixes, then stop."},
            {"mark":"approve","title":"Ship it","who":"reviewer","summary":"Check the diff."}]}"#,
        );
        fx.app.state.focus_pane_in_workspace(0, fx.agent);
        fx.app.start_task(&fx.task(0));
        let typed = drain(&mut fx.agent_rx);
        assert!(typed.contains("Start this task: Run it"), "{typed:?}");
        assert!(typed.contains("Two fixes, then stop."), "{typed:?}");
        assert_eq!(
            fx.file_marks(),
            ["run", "approve"],
            "only the first row moved"
        );
        assert_eq!(fx.toast_kind(), Some(ToastKind::Finished));
    }

    #[tokio::test]
    async fn an_approval_row_without_a_pane_goes_to_the_focused_agent() {
        let mut fx = Fx::new(
            r#"{"rows":[{"mark":"approve","title":"Ship it","who":"reviewer","summary":"Check the diff."}]}"#,
        );
        fx.app.state.focus_pane_in_workspace(0, fx.agent);
        fx.app.start_task(&fx.task(0));
        let typed = drain(&mut fx.agent_rx);
        assert!(typed.contains("Start this task: Ship it"), "{typed:?}");
        assert!(typed.contains("Check the diff."), "{typed:?}");
        assert_eq!(fx.file_marks(), ["run"]);
        assert!(drain(&mut fx.shell_rx).is_empty());
    }

    #[tokio::test]
    async fn with_no_focused_agent_the_task_is_kept_and_a_toast_says_so() {
        let mut fx = Fx::new(
            r#"{"rows":[{"mark":"ready","title":"Run it","who":"you","summary":"Keep me."}]}"#,
        );
        fx.app.state.active = None;
        assert!(fx.focused().is_some(), "the pane still exists");
        fx.app.start_task(&fx.task(0));
        assert_eq!(fx.toast_kind(), Some(ToastKind::NeedsAttention));
        assert!(drain(&mut fx.agent_rx).is_empty());
        assert!(drain(&mut fx.shell_rx).is_empty());
        assert_eq!(
            fx.file_marks(),
            ["ready"],
            "the task was not lost or changed"
        );
        assert_eq!(fx.screen_mark(0), Mark::Ready);
        assert!(fx.app.task_queues.is_empty(), "nothing was queued");
    }

    #[tokio::test]
    async fn ask_owner_sends_a_status_or_review_request_and_changes_nothing_else() {
        let mut fx = Fx::new(
            r#"{"rows":[{"mark":"wait","title":"Port the fixes","who":"Sol"},
            {"mark":"wait","title":"Orphan","who":"nobody"}]}"#,
        );
        let (status, orphan) = (fx.task(0), fx.task(1));
        fx.app.ask_task_owner(&status);
        let typed = drain(&mut fx.agent_rx);
        assert!(
            typed.contains("Status request: \"Port the fixes\""),
            "{typed:?}"
        );
        assert_eq!(fx.file_marks(), ["wait", "wait"]);
        assert_eq!(
            fx.focused(),
            Some(fx.shell),
            "asking does not take the keyboard"
        );
        assert_eq!(fx.toast_kind(), Some(ToastKind::Finished));
        fx.app.ask_task_owner(&orphan);
        assert!(drain(&mut fx.agent_rx).is_empty());
        assert_eq!(fx.toast_kind(), Some(ToastKind::NeedsAttention));
        let context = fx.app.state.toast.as_ref().unwrap().context.clone();
        assert!(context.contains("No live pane named nobody"), "{context}");

        // A task waiting on approval asks what there is to review. A second
        // prompt to one pane queues behind the first, so it gets its own app.
        let mut fx = Fx::new(r#"{"rows":[{"mark":"approve","title":"Sign off","who":"Sol"}]}"#);
        let review = fx.task(0);
        fx.app.ask_task_owner(&review);
        let typed = drain(&mut fx.agent_rx);
        assert!(typed.contains("Review request: \"Sign off\""), "{typed:?}");
        assert_eq!(fx.file_marks(), ["approve"]);
    }

    #[tokio::test]
    async fn focus_owner_jumps_to_the_pane_or_says_there_is_none() {
        let mut fx = Fx::new(TWO_ROWS);
        let (owned, orphan) = (fx.task(0), fx.task(1));
        fx.app.focus_task_owner(&orphan);
        assert_eq!(fx.focused(), Some(fx.shell));
        assert_eq!(fx.toast_kind(), Some(ToastKind::NeedsAttention));
        fx.app.focus_task_owner(&owned);
        assert_eq!(fx.focused(), Some(fx.agent));
        assert!(drain(&mut fx.agent_rx).is_empty(), "focusing sends nothing");
        assert_eq!(fx.file_marks(), ["ready", "ready"]);
    }

    #[tokio::test]
    async fn set_status_updates_the_file_and_the_list_at_once() {
        let mut fx = Fx::new(TWO_ROWS);
        let task = fx.task(1);
        for mark in [Mark::Stuck, Mark::Done, Mark::Ready, Mark::Run] {
            fx.app.state.task_request = Some(TaskRequest::SetMark(task.clone(), mark));
            fx.app.process_task_request();
            assert!(
                fx.app.state.task_request.is_none(),
                "the request is consumed"
            );
            assert_eq!(fx.screen_mark(1), mark);
            assert_eq!(fx.file_marks()[1], serde_json::to_value(mark).unwrap());
            assert_eq!(fx.screen_mark(0), Mark::Ready);
        }
        // Setting what it already is succeeds quietly.
        fx.app.state.toast = None;
        fx.app.state.task_request = Some(TaskRequest::SetMark(task.clone(), Mark::Run));
        fx.app.process_task_request();
        assert!(fx.app.state.toast.is_none());
        // Without a request nothing happens.
        fx.app.process_task_request();
    }

    #[tokio::test]
    async fn a_failed_write_leaves_the_list_alone_and_says_so() {
        let mut fx = Fx::new(TWO_ROWS);
        let task = fx.task(0);
        std::fs::remove_file(&fx.file).unwrap();
        fx.app.state.task_request = Some(TaskRequest::SetMark(task, Mark::Done));
        fx.app.process_task_request();
        assert_eq!(fx.screen_mark(0), Mark::Ready);
        assert_eq!(fx.toast_kind(), Some(ToastKind::NeedsAttention));
        assert!(!fx.file.exists(), "nothing was recreated");
        // No tasks file configured at all.
        let mut fx = Fx::new(TWO_ROWS);
        let task = fx.task(0);
        fx.app.tasks_watcher.set_path(None);
        assert!(fx.app.mark_task(&task, Mark::Done).is_err());
        assert_eq!(fx.screen_mark(0), Mark::Ready);
    }

    #[tokio::test]
    async fn the_right_row_changes_when_the_file_was_reordered_after_the_menu_opened() {
        let mut fx = Fx::new(TWO_ROWS);
        let task = fx.task(0);
        // The producer swaps the rows on disk; the list still shows the old order.
        let swapped = r#"{"rows":[{"mark":"ready","title":"Run the bench","who":"nobody"},
            {"mark":"ready","title":"Port the fixes","who":"Sol"}]}"#;
        std::fs::write(&fx.file, swapped).unwrap();
        assert_eq!(fx.app.mark_task(&task, Mark::Stuck), Ok(true));
        assert_eq!(fx.file_marks(), ["ready", "stuck"]);
        assert_eq!(
            fx.screen_mark(0),
            Mark::Stuck,
            "the list still has it first"
        );
        assert_eq!(fx.screen_mark(1), Mark::Ready);
    }

    #[tokio::test]
    async fn keyboard_focus_moves_over_open_rows_and_enter_starts_the_selected_one() {
        let mut fx = Fx::new(
            r#"{"rows":[{"mark":"done","title":"old","who":"Sol"},
            {"mark":"ready","title":"first","who":"nobody"},
            {"mark":"ready","title":"Port the fixes","who":"Sol"}]}"#,
        );
        let key = |code| TerminalKey::new(code, KeyModifiers::NONE);
        // Prefix y begins on the first open row.
        fx.app.handle_prefix_key(key(KeyCode::Char('y')));
        assert!(fx.app.state.tasks_ui.keyboard_focus);
        let rows = fx.app.state.tasks.tasks.as_ref().unwrap().rows.clone();
        assert_eq!(fx.app.state.tasks_ui.selected_index(&rows), Some(1));
        fx.app.handle_terminal_key_headless(key(KeyCode::Down));
        assert_eq!(fx.app.state.tasks_ui.selected_index(&rows), Some(2));
        fx.app.handle_terminal_key_headless(key(KeyCode::Down));
        assert_eq!(
            fx.app.state.tasks_ui.selected_index(&rows),
            Some(2),
            "clamped"
        );
        fx.app.handle_terminal_key_headless(key(KeyCode::Up));
        assert_eq!(fx.app.state.tasks_ui.selected_index(&rows), Some(1));
        fx.app.handle_terminal_key_headless(key(KeyCode::Down));
        // Arrows and Enter did not reach the shell pane.
        assert!(drain(&mut fx.shell_rx).is_empty());
        fx.app.handle_terminal_key_headless(key(KeyCode::Enter));
        let typed = drain(&mut fx.agent_rx);
        assert!(
            typed.contains("Start this task: Port the fixes"),
            "{typed:?}"
        );
        assert!(drain(&mut fx.shell_rx).is_empty());
        assert_eq!(fx.file_marks(), ["done", "ready", "run"]);
        assert_eq!(fx.focused(), Some(fx.agent));
        // Esc lets go and is not forwarded.
        fx.app.state.focus_pane_in_workspace(0, fx.shell);
        fx.app.handle_prefix_key(key(KeyCode::Char('y')));
        fx.app.handle_terminal_key_headless(key(KeyCode::Esc));
        assert!(!fx.app.state.tasks_ui.keyboard_focus);
        assert!(drain(&mut fx.shell_rx).is_empty());
        // Any other key lets go and goes on to the pane.
        fx.app.handle_prefix_key(key(KeyCode::Char('y')));
        fx.app.handle_terminal_key_headless(key(KeyCode::Char('x')));
        assert!(!fx.app.state.tasks_ui.keyboard_focus);
        assert_eq!(drain(&mut fx.shell_rx), "x");
    }

    #[tokio::test]
    async fn prefix_y_needs_open_rows_on_screen_and_yields_to_prefix_f() {
        let mut fx = Fx::new(r#"{"rows":[{"mark":"done","title":"old","who":"Sol"}]}"#);
        let key = |c| TerminalKey::new(KeyCode::Char(c), KeyModifiers::NONE);
        fx.app.handle_prefix_key(key('y'));
        assert!(
            !fx.app.state.tasks_ui.keyboard_focus,
            "nothing open to select"
        );
        fx.set_rows(TWO_ROWS);
        fx.app.state.view.tasks_rect = Rect::default();
        fx.app.handle_prefix_key(key('y'));
        assert!(!fx.app.state.tasks_ui.keyboard_focus, "column not shown");
        fx.app.state.view.tasks_rect = Rect::new(0, 0, 64, 14);
        fx.app.handle_prefix_key(key('y'));
        assert!(fx.app.state.tasks_ui.keyboard_focus);
        // Prefix f gives the keyboard to the files list instead, never both.
        fx.app.state.mode = Mode::Prefix;
        fx.app.handle_prefix_key(key('f'));
        assert!(!fx.app.state.tasks_ui.keyboard_focus);
    }

    fn click(
        button: crossterm::event::MouseButton,
        column: u16,
        row: u16,
    ) -> crossterm::event::MouseEvent {
        crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(button),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    #[tokio::test]
    async fn right_click_then_a_menu_line_changes_the_file_through_the_real_mouse_path() {
        use crossterm::event::MouseButton::{Left, Right};
        let mut fx = Fx::new(TWO_ROWS);
        fx.app.state.view.terminal_area = Rect::new(0, 0, 160, 40);
        // Open the menu on the second task, then pick "Set status: Stuck".
        fx.app.handle_mouse(click(Right, 3, 2));
        assert_eq!(fx.app.state.mode, Mode::ContextMenu);
        let rect = fx.app.state.context_menu_rect().unwrap();
        let line = fx
            .app
            .state
            .context_menu
            .as_ref()
            .unwrap()
            .items()
            .iter()
            .position(|item| item == "Set status: Stuck")
            .unwrap();
        fx.app
            .handle_mouse(click(Left, rect.x + 2, rect.y + 1 + line as u16));
        assert_eq!(fx.file_marks(), ["ready", "stuck"]);
        assert_eq!(fx.screen_mark(1), Mark::Stuck);
        assert!(fx.app.state.task_request.is_none());
        assert_ne!(fx.app.state.mode, Mode::ContextMenu);
        // "Start task" on the first task reaches its owner's pane.
        fx.app.handle_mouse(click(Right, 3, 1));
        let rect = fx.app.state.context_menu_rect().unwrap();
        fx.app.handle_mouse(click(Left, rect.x + 2, rect.y + 2));
        let typed = drain(&mut fx.agent_rx);
        assert!(typed.contains("Please port the fixes now"), "{typed:?}");
        assert_eq!(fx.file_marks(), ["run", "stuck"]);
        assert_eq!(fx.focused(), Some(fx.agent));
    }

    #[tokio::test]
    async fn clicking_the_selected_rows_button_starts_it_through_the_real_mouse_path() {
        use crossterm::event::MouseButton::Left;
        let mut fx = Fx::new(TWO_ROWS);
        let right_edge = fx.app.state.view.tasks_rect.right() - 1;
        // The first click only selects; the button on the selected row starts it.
        fx.app.handle_mouse(click(Left, 6, 1));
        assert!(drain(&mut fx.agent_rx).is_empty());
        assert_eq!(fx.file_marks(), ["ready", "ready"]);
        fx.app.handle_mouse(click(Left, right_edge, 1));
        let typed = drain(&mut fx.agent_rx);
        assert!(typed.contains("Please port the fixes now"), "{typed:?}");
        assert_eq!(fx.file_marks(), ["run", "ready"]);
    }
}
