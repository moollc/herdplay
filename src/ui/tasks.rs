//! The optional right column, with the same chrome and width as Spaces.
use crate::{
    app::{
        state::{ContextMenuKind, ContextMenuState, MenuListState, Mode},
        AppState,
    },
    tasks::{Mark, Row, TaskRef, TaskRequest, MENU_FIRST_ACTION},
};
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Paragraph, Wrap},
    Frame,
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Narrowest a pane may get before the open column folds itself. Twenty cells
/// still fits a prompt line and a short status, anything less is unusable.
const MIN_PANE_WIDTH: u16 = 20;

/// Open count, whether any row is running, and rows waiting on the user.
fn summary(app: &AppState) -> (usize, bool, usize) {
    app.tasks.tasks.as_ref().map_or((0, false, 0), |tasks| {
        tasks
            .rows
            .iter()
            .fold((0, false, 0), |(count, running, waiting), row| {
                (
                    count + usize::from(row.mark != Mark::Done),
                    running || row.live_mark(app) == Mark::Run,
                    waiting + usize::from(row.mark == Mark::Approve),
                )
            })
    })
}

/// Match the one-cell folded Spaces sidebar, independent of task counts.
fn folded_width(available: u16) -> u16 {
    1.min(available.saturating_sub(MIN_PANE_WIDTH))
}

/// Counts read downward when they need more than one digit. The waiting mark
/// and its count share the accent, while the open count stays muted.
fn folded_lines(
    app: &AppState,
    (count, running, waiting): (usize, bool, usize),
) -> Vec<Line<'static>> {
    let accent = Style::default().fg(app.palette.accent);
    let mut lines = vec![Line::from(Span::styled(
        "‹",
        accent.add_modifier(Modifier::BOLD),
    ))];
    for digit in count.to_string().chars() {
        lines.push(Line::from(Span::styled(
            digit.to_string(),
            Style::default().fg(app.palette.overlay0),
        )));
    }
    if waiting > 0 {
        lines.push(Line::from(Span::styled("◆", accent)));
        for digit in waiting.to_string().chars() {
            lines.push(Line::from(Span::styled(digit.to_string(), accent)));
        }
    }
    if running {
        lines.push(Line::from(Span::styled(
            super::spinner_frame(app.spinner_tick),
            Style::default().fg(app.palette.green),
        )));
    }
    lines
}

fn desired_width(app: &AppState) -> u16 {
    app.sidebar_width
        .clamp(app.sidebar_min_width, app.sidebar_max_width)
}

pub(super) fn column_width(app: &AppState, available: u16) -> u16 {
    if !app.tasks.configured || available <= MIN_PANE_WIDTH {
        return 0;
    }
    if app.tasks_collapsed {
        return folded_width(available);
    }
    // An open column keeps its full width, the panes shrink to make room.
    let desired = desired_width(app);
    let remaining = available.saturating_sub(desired);
    let panes_fit = app
        .active
        .and_then(|i| app.workspaces.get(i))
        .is_none_or(|ws| {
            ws.zoomed
                || app.agent_peek.is_some()
                || ws
                    .layout
                    .panes(Rect::new(0, 0, remaining, 40))
                    .iter()
                    .all(|pane| pane.rect.width >= MIN_PANE_WIDTH)
        });
    if remaining >= MIN_PANE_WIDTH && panes_fit {
        desired
    } else {
        folded_width(available)
    }
}

fn folded(app: &AppState, area: Rect) -> bool {
    app.tasks_collapsed || area.width < desired_width(app)
}

pub(crate) fn has_animation(app: &AppState) -> bool {
    let area = app.view.tasks_rect;
    if area.is_empty() {
        return false;
    }
    if folded(app, area) {
        let summary = summary(app);
        return summary.1 && area.height as usize >= folded_lines(app, summary).len();
    }
    app.tasks.tasks.as_ref().is_some_and(|tasks| {
        tasks
            .rows
            .iter()
            .filter(|r| r.mark != Mark::Done)
            .take(area.height.saturating_sub(1) as usize)
            .any(|r| r.live_mark(app) == Mark::Run)
    })
}

pub(crate) fn mouse(app: &mut AppState, event: MouseEvent) -> bool {
    if !matches!(
        app.mode,
        crate::app::Mode::Terminal
            | crate::app::Mode::Navigate
            | crate::app::Mode::Resize
            | crate::app::Mode::Composer
            | crate::app::Mode::PlayerInput
    ) {
        return false;
    }
    let area = app.view.tasks_rect;
    if area.is_empty() || !area.contains((event.column, event.row).into()) {
        return false;
    }
    if let Some(index) = task_row_at(app, event.column, event.row) {
        let rows = app.tasks.tasks.as_ref().map(|t| t.rows.as_slice());
        let Some(row) = rows.and_then(|rows| rows.get(index)).cloned() else {
            return true;
        };
        let task = TaskRef::of(index, &row);
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                let in_action = in_action_zone(app, index, &row, event.column);
                select_task(app, index, true);
                if in_action {
                    app.task_request = Some(TaskRequest::Start(task));
                }
            }
            MouseEventKind::Down(MouseButton::Right) => {
                select_task(app, index, false);
                app.context_menu = Some(ContextMenuState {
                    kind: ContextMenuKind::Task {
                        task,
                        mark: row.mark,
                    },
                    x: event.column,
                    y: event.row,
                    list: MenuListState::new(MENU_FIRST_ACTION),
                });
                app.mode = Mode::ContextMenu;
            }
            _ => {}
        }
        return true;
    }
    if (event.row == area.y || folded(app, area))
        && matches!(event.kind, MouseEventKind::Down(MouseButton::Left))
    {
        app.toggle_shown(&crate::app::view::Fold::Tasks);
    }
    true
}

/// Make a row the selected one. The keyboard takes the list over only when
/// asked, so a right click can open its menu without stealing Enter.
fn select_task(app: &mut AppState, index: usize, keyboard: bool) {
    let selected = app
        .tasks
        .tasks
        .as_ref()
        .is_some_and(|tasks| app.tasks_ui.select(&tasks.rows, index));
    if selected {
        app.recent_files.keyboard_focus = false;
        app.tasks_ui.keyboard_focus = keyboard;
    }
}

/// The screen line of each open task and its index in the file, top to bottom,
/// for the lines the column has room to draw.
fn open_task_lines(app: &AppState) -> Vec<(u16, usize)> {
    let area = app.view.tasks_rect;
    if area.is_empty() || folded(app, area) {
        return Vec::new();
    }
    let Some(tasks) = &app.tasks.tasks else {
        return Vec::new();
    };
    let first = area.y.saturating_add(1);
    crate::tasks::open_indices(&tasks.rows)
        .into_iter()
        .zip(first..area.bottom())
        .map(|(index, y)| (y, index))
        .collect()
}

/// How many open tasks are on screen, which is how far a key can move.
pub(crate) fn visible_open_tasks(app: &AppState) -> usize {
    open_task_lines(app).len()
}

/// The screen line of each done row the column draws under its divider, which
/// is the last three, and each one's index in the file.
fn done_task_lines(app: &AppState) -> Vec<(u16, usize)> {
    let area = app.view.tasks_rect;
    let Some(tasks) = &app.tasks.tasks else {
        return Vec::new();
    };
    let done: Vec<usize> = tasks
        .rows
        .iter()
        .enumerate()
        .filter(|(_, row)| !row.can_start())
        .map(|(index, _)| index)
        .collect();
    // The divider sits on the line after the last open task.
    let divider = open_task_lines(app)
        .last()
        .map_or(area.y.saturating_add(1), |(y, _)| y.saturating_add(1));
    if done.is_empty() || divider >= area.bottom() {
        return Vec::new();
    }
    done[done.len().saturating_sub(3)..]
        .iter()
        .copied()
        .zip(divider + 1..area.bottom())
        .map(|(index, y)| (y, index))
        .collect()
}

/// The row of the file drawn at this cell. Open and done rows both count: any
/// row can be asked about, only open ones can be started.
pub(crate) fn task_row_at(app: &AppState, column: u16, row: u16) -> Option<usize> {
    let area = app.view.tasks_rect;
    if area.is_empty() || folded(app, area) || column <= area.x || column >= area.right() {
        return None;
    }
    open_task_lines(app)
        .into_iter()
        .chain(done_task_lines(app))
        .find_map(|(y, index)| (y == row).then_some(index))
}

/// The start or resume button drawn at the right end of the selected row, or
/// nothing when the column is too narrow to spare the room. It may take up to
/// half the row, which is as much of the title as it can cost.
fn action_label(row: &Row, content_width: usize) -> Option<String> {
    let label = format!("▶ {}", row.verb());
    (content_width.saturating_sub(3) / 2 >= label.width()).then_some(label)
}

/// Whether a click at `column` lands on the button of row `index`. Only the
/// selected, open row draws one.
fn in_action_zone(app: &AppState, index: usize, row: &Row, column: u16) -> bool {
    let area = app.view.tasks_rect;
    let selected = app
        .tasks
        .tasks
        .as_ref()
        .and_then(|tasks| app.tasks_ui.selected_index(&tasks.rows));
    let content_width = area.width.saturating_sub(1) as usize;
    selected == Some(index)
        && row.can_start()
        && action_label(row, content_width).is_some_and(|label| {
            let width = label.width() as u16;
            column >= area.right().saturating_sub(width) && column < area.right()
        })
}

/// Return the actual file row represented by this cell after the current task
/// rows and completion history have been laid out.
pub(crate) fn recent_file_viewport(app: &AppState) -> Option<(u16, usize)> {
    let area = app.view.tasks_rect;
    if area.is_empty() || folded(app, area) {
        return None;
    }
    let mut y = area.y.saturating_add(1);
    if let Some(tasks) = &app.tasks.tasks {
        for _task in tasks.rows.iter().filter(|task| task.mark != Mark::Done) {
            if y >= area.bottom() {
                break;
            }
            y += 1;
        }
        let done_count = tasks
            .rows
            .iter()
            .filter(|task| task.mark == Mark::Done)
            .count();
        if done_count > 0 && y < area.bottom() {
            y += 1;
            for _ in tasks
                .rows
                .iter()
                .filter(|task| task.mark == Mark::Done)
                .skip(done_count.saturating_sub(3))
            {
                if y >= area.bottom() {
                    break;
                }
                y += 1;
            }
        }
    } else if app.tasks.error.is_some() && y < area.bottom() {
        y += 1;
    }
    if y > area.y + 1 && y < area.bottom() {
        y += 1;
    }
    if let Some((header, rows)) = qa_header_and_rows(app, area) {
        y = header.saturating_add(1 + rows.len() as u16);
        if y < area.bottom() {
            y += 1;
        }
    }
    if let Some(error) = &app.recent_files.error {
        y += error
            .lines()
            .count()
            .min(area.bottom().saturating_sub(y) as usize) as u16;
    }
    let first_file_row = y.saturating_add(1);
    (first_file_row < area.bottom())
        .then(|| (first_file_row, (area.bottom() - first_file_row) as usize))
}

pub(crate) fn recent_file_at(app: &AppState, column: u16, row: u16) -> Option<usize> {
    let area = app.view.tasks_rect;
    if column <= area.x || column >= area.right() || app.recent_files.files.is_empty() {
        return None;
    }
    let (first_file_row, visible) = recent_file_viewport(app)?;
    if row < first_file_row || usize::from(row - first_file_row) >= visible {
        return None;
    }
    let index = app.recent_files.scroll_offset + usize::from(row - first_file_row);
    (index < app.recent_files.files.len()).then_some(index)
}

fn qa_items(app: &AppState) -> Vec<&crate::qa::QaItem> {
    app.qa.ordered()
}

fn qa_header_and_rows(app: &AppState, area: Rect) -> Option<(u16, Vec<(u16, u64)>)> {
    if area.is_empty() || folded(app, area) {
        return None;
    }
    let mut y = area.y.saturating_add(1);
    if let Some(tasks) = &app.tasks.tasks {
        y = y.saturating_add(
            tasks
                .rows
                .iter()
                .filter(|task| task.mark != Mark::Done)
                .count()
                .min(area.bottom().saturating_sub(y) as usize) as u16,
        );
        let done = tasks
            .rows
            .iter()
            .filter(|task| task.mark == Mark::Done)
            .count();
        if done > 0 && y < area.bottom() {
            y += 1;
            y = y.saturating_add(done.min(3).min(area.bottom().saturating_sub(y) as usize) as u16);
        }
    } else if app.tasks.error.is_some() && y < area.bottom() {
        y += 1;
    }
    if y > area.y + 1 && y < area.bottom() {
        y += 1;
    }
    if y >= area.bottom() {
        return None;
    }
    let header = y;
    y += 1;
    let room = area.bottom().saturating_sub(y).saturating_sub(2) as usize;
    let items = if app.qa_collapsed {
        Vec::new()
    } else {
        qa_items(app)
            .into_iter()
            .take(room.min(3))
            .enumerate()
            .map(|(index, item)| (y + index as u16, item.id))
            .collect()
    };
    Some((header, items))
}

pub(crate) fn qa_row_at(app: &AppState, column: u16, row: u16) -> Option<u64> {
    if column <= app.view.tasks_rect.x || column >= app.view.tasks_rect.right() {
        return None;
    }
    qa_header_and_rows(app, app.view.tasks_rect)?
        .1
        .into_iter()
        .find_map(|(line, id)| (line == row).then_some(id))
}

pub(crate) fn qa_header_at(app: &AppState, column: u16, row: u16) -> bool {
    column > app.view.tasks_rect.x
        && column < app.view.tasks_rect.right()
        && qa_header_and_rows(app, app.view.tasks_rect).is_some_and(|(header, _)| row == header)
}

pub(crate) fn qa_detail_action_at(app: &AppState, column: u16, row: u16) -> Option<char> {
    let area = qa_detail_rect(app, view_bounds(app));
    if !area.contains((column, row).into()) {
        return None;
    }
    if row == area.bottom().saturating_sub(2) {
        return Some(if column < area.x + area.width / 2 {
            'j'
        } else {
            'd'
        });
    }
    None
}

/// Text for the overlay: control characters other than line breaks become
/// spaces, so a task file cannot draw over the screen.
fn plain(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() && c != '\n' { ' ' } else { c })
        .collect()
}

/// Everything a task row holds, untruncated, for the Inspect overlay.
fn detail_lines(app: &AppState, row: &Row) -> Vec<Line<'static>> {
    let label = Style::default().fg(app.palette.overlay0);
    let value = Style::default().fg(app.palette.text);
    let field = |name: &str, text: &str| {
        Line::from(vec![
            Span::styled(format!(" {name:<8}"), label),
            Span::styled(plain(text), value),
        ])
    };
    let mut lines = vec![
        Line::from(Span::styled(
            format!(" {}", plain(row.title.trim())),
            Style::default()
                .fg(app.palette.text)
                .add_modifier(Modifier::BOLD),
        )),
        Line::raw(""),
        field("Status", row.live_mark(app).label()),
        field(
            "Owner",
            if row.who.trim().is_empty() {
                "(none)"
            } else {
                &row.who
            },
        ),
    ];
    for (name, text) in [
        ("Pane", &row.pane),
        ("Folder", &row.cwd),
        ("Command", &row.command),
    ] {
        if let Some(text) = text.as_deref().filter(|t| !t.trim().is_empty()) {
            lines.push(field(name, text));
        }
    }
    for (name, text) in [
        ("Summary", &row.summary),
        ("Details", &row.details),
        ("Prompt", &row.prompt),
    ] {
        if let Some(text) = text.as_deref().filter(|t| !t.trim().is_empty()) {
            lines.push(Line::raw(""));
            lines.push(Line::from(Span::styled(format!(" {name}"), label)));
            lines.extend(
                plain(text.trim())
                    .lines()
                    .map(|line| Line::from(Span::styled(format!(" {line}"), value))),
            );
        }
    }
    lines
}

/// The Inspect overlay: one task in full, read only.
pub(super) fn render_detail(app: &AppState, frame: &mut Frame) {
    super::dim_background(frame, frame.area());
    let row = app.task_detail.as_ref().and_then(|task| {
        let rows = &app.tasks.tasks.as_ref()?.rows;
        task.find(rows).map(|(_, row)| row)
    });
    let lines = match row {
        Some(row) => detail_lines(app, row),
        None => vec![Line::from(Span::styled(
            " The task is no longer in the tasks file",
            Style::default().fg(app.palette.overlay0),
        ))],
    };
    // Tall enough for every wrapped line, as far as the screen allows: the
    // point of the overlay is that nothing is cut off.
    let area = frame.area();
    let popup_w = 76u16.min(area.width.saturating_sub(4));
    let text_w = usize::from(popup_w.saturating_sub(2)).max(1);
    let wrapped: usize = lines
        .iter()
        .map(|line| line.width().max(1).div_ceil(text_w))
        .sum();
    // Border, two header lines and the gap under them.
    let popup_h = u16::try_from(wrapped + 5)
        .unwrap_or(u16::MAX)
        .max(8)
        .min(area.height.saturating_sub(2));
    let Some(inner) =
        super::widgets::render_modal_shell(frame, area, popup_w, popup_h, &app.palette)
    else {
        return;
    };
    if inner.height < 4 || inner.width < 16 {
        return;
    }
    let stack = super::widgets::modal_stack_areas(inner, 2, 0, 0, 1);
    let header =
        Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).areas::<2>(stack.header);
    super::widgets::render_modal_header(frame, header[0], "task", &app.palette);
    let hint = if row.is_some_and(Row::can_start) {
        " s start task · Esc or click to close"
    } else {
        " Esc or click to close"
    };
    frame.render_widget(
        Paragraph::new(hint).style(Style::default().fg(app.palette.overlay1)),
        header[1],
    );
    frame.render_widget(
        Paragraph::new(lines).wrap(Wrap { trim: false }),
        stack.content,
    );
}

fn qa_detail_lines(app: &AppState) -> Vec<Line<'static>> {
    let label = Style::default().fg(app.palette.overlay0);
    let value = Style::default().fg(app.palette.text);
    let Some(item) = app
        .qa_detail
        .and_then(|id| app.qa.items.iter().find(|item| item.id == id))
    else {
        return vec![Line::from(Span::styled(
            " Q&A item is no longer available",
            label,
        ))];
    };
    let mut lines = vec![
        Line::from(Span::styled(
            format!(" {}", plain(&item.title)),
            Style::default()
                .fg(app.palette.text)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(vec![
            Span::styled(" Pane    ", label),
            Span::styled(plain(&item.pane_name), value),
        ]),
        Line::raw(""),
        Line::from(Span::styled(" Question", label)),
    ];
    lines.extend(
        plain(&item.question)
            .lines()
            .map(|line| Line::from(Span::styled(line.to_string(), value))),
    );
    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled(" Answer", label)));
    lines.extend(
        plain(
            item.answer
                .as_deref()
                .unwrap_or("Waiting for this pane to finish…"),
        )
        .lines()
        .map(|line| Line::from(Span::styled(line.to_string(), value))),
    );
    lines
}

fn view_bounds(app: &AppState) -> Rect {
    let rects = [
        app.view.sidebar_rect,
        app.view.tasks_rect,
        app.view.terminal_area,
    ];
    let left = rects.iter().map(|rect| rect.x).min().unwrap_or(0);
    let top = rects.iter().map(|rect| rect.y).min().unwrap_or(0);
    let right = rects.iter().map(|rect| rect.right()).max().unwrap_or(0);
    let bottom = rects.iter().map(|rect| rect.bottom()).max().unwrap_or(0);
    Rect::new(
        left,
        top,
        right.saturating_sub(left),
        bottom.saturating_sub(top),
    )
}

fn qa_detail_rect(app: &AppState, area: Rect) -> Rect {
    let lines = qa_detail_lines(app);
    let width = 76u16.min(area.width.saturating_sub(4));
    let text_width = usize::from(width.saturating_sub(2)).max(1);
    let wrapped: usize = lines
        .iter()
        .map(|line| line.width().max(1).div_ceil(text_width))
        .sum();
    let height = u16::try_from(wrapped + 7)
        .unwrap_or(u16::MAX)
        .max(9)
        .min(area.height.saturating_sub(2));
    Rect::new(
        area.x + area.width.saturating_sub(width) / 2,
        area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    )
}

pub(super) fn render_qa_detail(app: &AppState, frame: &mut Frame) {
    super::dim_background(frame, frame.area());
    let lines = qa_detail_lines(app);
    let rect = qa_detail_rect(app, frame.area());
    let Some(inner) = super::widgets::render_modal_shell(
        frame,
        frame.area(),
        rect.width,
        rect.height,
        &app.palette,
    ) else {
        return;
    };
    if inner.height < 4 || inner.width < 16 {
        return;
    }
    let stack = super::widgets::modal_stack_areas(inner, 2, 0, 0, 1);
    let header =
        Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).areas::<2>(stack.header);
    super::widgets::render_modal_header(frame, header[0], "Q&A", &app.palette);
    frame.render_widget(
        Paragraph::new(" j Jump to pane · d Dismiss / Mark read · Esc close")
            .style(Style::default().fg(app.palette.overlay1)),
        header[1],
    );
    let content_height = stack.content.height.saturating_sub(1);
    let content = Rect::new(
        stack.content.x,
        stack.content.y,
        stack.content.width,
        content_height,
    );
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), content);
    frame.render_widget(
        Paragraph::new("[j] Jump to pane                         [d] Dismiss / Mark read")
            .style(Style::default().fg(app.palette.accent)),
        Rect::new(
            stack.content.x,
            stack.content.bottom().saturating_sub(1),
            stack.content.width,
            1,
        ),
    );
}

fn fit(text: &str, width: usize) -> String {
    let clean: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if clean.width() <= width {
        return clean;
    }
    if width == 0 {
        return String::new();
    }
    let mut used = 0;
    clean
        .chars()
        .take_while(|c| {
            used += c.width().unwrap_or(0);
            used < width
        })
        .chain(std::iter::once('…'))
        .collect()
}

fn row_line(app: &AppState, row: &Row, width: usize) -> Line<'static> {
    row_line_with(app, row, width, false)
}

/// A selected row swaps its owner for the start or resume button and takes
/// the highlight.
fn row_line_with(app: &AppState, row: &Row, width: usize, selected: bool) -> Line<'static> {
    let dim = Style::default().fg(app.palette.overlay0);
    let normal = Style::default().fg(app.palette.text);
    let live_mark = row.live_mark(app);
    let (mark, color) = match live_mark {
        // A single animation source keeps task and agent working marks in sync.
        Mark::Run => (super::spinner_frame(app.spinner_tick), app.palette.green),
        Mark::Approve => ("◆", app.palette.accent),
        Mark::Ready => ("○", app.palette.text),
        Mark::Wait => ("·", app.palette.overlay0),
        Mark::Stuck => ("!", app.palette.red),
        Mark::Done => ("✓", app.palette.overlay0),
    };
    let style = match live_mark {
        Mark::Done | Mark::Wait => dim,
        Mark::Approve => Style::default().fg(color),
        _ => normal,
    };
    let room = width.saturating_sub(3);
    // Long owners cannot consume the title. Both fields measure terminal cells.
    let action = selected.then(|| action_label(row, width)).flatten();
    let who = match action.as_deref() {
        Some(label) => fit(label, room / 2),
        None => fit(&row.who, room / 3),
    };
    let who_gap = usize::from(!who.is_empty());
    let title = fit(&row.title, room.saturating_sub(who.width() + who_gap));
    let gap = room.saturating_sub(title.width() + who.width());
    let who_style = if action.is_some() {
        Style::default()
            .fg(app.palette.accent)
            .add_modifier(Modifier::BOLD)
    } else {
        dim
    };
    let line = Line::from(vec![
        Span::raw(" "),
        Span::styled(mark, Style::default().fg(color)),
        Span::raw(" "),
        Span::styled(title, style),
        Span::raw(" ".repeat(gap)),
        Span::styled(who, who_style),
    ]);
    if selected {
        line.style(Style::default().bg(app.palette.surface0))
    } else {
        line
    }
}

pub(super) fn render(app: &AppState, frame: &mut Frame, area: Rect) {
    if area.is_empty() {
        return;
    }
    let dim = Style::default().fg(app.palette.overlay0);
    let divider = Style::default().fg(app.palette.surface_dim);
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            let cell = &mut frame.buffer_mut()[(x, y)];
            cell.set_symbol(" ").set_style(Style::default());
        }
        if area.width > 1 {
            frame.buffer_mut()[(area.x, y)]
                .set_symbol("│")
                .set_style(divider);
        }
    }
    if folded(app, area) {
        frame.render_widget(Paragraph::new(folded_lines(app, summary(app))), area);
        return;
    }
    let content = Rect::new(area.x + 1, area.y, area.width - 1, area.height);
    let headings: &[&str] = if app.tasks_ui.keyboard_focus {
        &[
            " tasks ▾ · ↑↓ Enter start · Esc",
            " tasks ▾ · ↑↓ Enter · Esc",
            " tasks ▾",
        ]
    } else {
        &[" tasks ▾"]
    };
    let heading = headings
        .iter()
        .find(|heading| heading.width() <= content.width as usize)
        .copied()
        .unwrap_or(headings[headings.len() - 1]);
    frame.render_widget(
        Paragraph::new(heading).style(dim),
        Rect::new(content.x, content.y, content.width, 1),
    );
    let mut y = area.y + 1;
    if let Some(tasks) = &app.tasks.tasks {
        let selected = app.tasks_ui.selected_index(&tasks.rows);
        for (index, row) in tasks
            .rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.mark != Mark::Done)
        {
            if y >= area.bottom() {
                break;
            }
            frame.render_widget(
                Paragraph::new(row_line_with(
                    app,
                    row,
                    content.width as usize,
                    selected == Some(index),
                )),
                Rect::new(content.x, y, content.width, 1),
            );
            y += 1;
        }
        let done_count = tasks.rows.iter().filter(|r| r.mark == Mark::Done).count();
        if done_count > 0 && y < area.bottom() {
            frame.render_widget(
                Paragraph::new("─".repeat(content.width as usize)).style(divider),
                Rect::new(content.x, y, content.width, 1),
            );
            y += 1;
            for row in tasks
                .rows
                .iter()
                .filter(|r| r.mark == Mark::Done)
                .skip(done_count.saturating_sub(3))
            {
                if y >= area.bottom() {
                    break;
                }
                frame.render_widget(
                    Paragraph::new(row_line(app, row, content.width as usize)),
                    Rect::new(content.x, y, content.width, 1),
                );
                y += 1;
            }
        }
    } else if let Some(error) = &app.tasks.error {
        if y < area.bottom() {
            frame.render_widget(
                Paragraph::new(fit(error, content.width as usize)).style(dim),
                Rect::new(content.x, y, content.width, 1),
            );
            y += 1;
        }
    }
    if y < area.bottom() && y > area.y + 1 {
        frame.render_widget(
            Paragraph::new("─".repeat(content.width as usize)).style(divider),
            Rect::new(content.x, y, content.width, 1),
        );
        y += 1;
    }
    if let Some((header_y, rows)) = qa_header_and_rows(app, area) {
        let unread = app
            .qa
            .items
            .iter()
            .filter(|item| item.status == crate::qa::QaStatus::Answered)
            .count();
        let marker = if app.qa_collapsed { "▸" } else { "▾" };
        let headings: Vec<String> = if unread > 0 {
            vec![
                format!(" Q&A {marker} · {unread} new · prefix+q"),
                format!(" Q&A {marker} · {unread} new"),
                format!(" Q&A {marker}"),
            ]
        } else {
            vec![
                format!(" Q&A {marker} · prefix+q"),
                format!(" Q&A {marker}"),
            ]
        };
        if header_y < area.bottom() {
            let heading = headings
                .iter()
                .find(|heading| heading.width() <= content.width as usize)
                .unwrap_or(&headings[headings.len() - 1]);
            frame.render_widget(
                Paragraph::new(heading.clone()).style(dim),
                Rect::new(content.x, header_y, content.width, 1),
            );
        }
        let no_rows = rows.is_empty();
        for (line_y, id) in rows.iter().copied() {
            let Some(item) = app.qa.items.iter().find(|item| item.id == id) else {
                continue;
            };
            let unread_marker = match item.status {
                crate::qa::QaStatus::Answered => "●",
                crate::qa::QaStatus::Pending => "◷",
                crate::qa::QaStatus::Read | crate::qa::QaStatus::Dismissed => "·",
            };
            let selected = app.qa_keyboard_focus && app.qa_selected == Some(item.id);
            let marker = if selected { "›" } else { unread_marker };
            let line = format!(
                " {marker} {} — {} · {}",
                item.title,
                item.pane_name,
                crate::qa::age(item.timestamp, app.usage_now)
            );
            let style = if item.status == crate::qa::QaStatus::Answered {
                Style::default()
                    .fg(app.palette.accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(app.palette.text)
            };
            frame.render_widget(
                Paragraph::new(fit(&line, content.width as usize)).style(style),
                Rect::new(content.x, line_y, content.width, 1),
            );
            y = line_y.saturating_add(1);
        }
        if no_rows {
            y = header_y.saturating_add(1);
        }
    }
    if y < area.bottom() {
        if y > area.y + 1 {
            frame.render_widget(
                Paragraph::new("─".repeat(content.width as usize)).style(divider),
                Rect::new(content.x, y, content.width, 1),
            );
            y += 1;
        }
        if y < area.bottom() {
            let headings: &[&str] = if app.recent_files.keyboard_focus {
                if app.recent_files.truncated {
                    &[
                        " agent files · partial · ↑↓ Enter · Esc",
                        " partial · ↑↓ Enter · Esc",
                        "partial · Enter/Esc",
                        "partial ↵ Esc",
                        "! ↵ Esc",
                    ]
                } else {
                    &[" agent files · ↑↓ Enter · Esc", " ↑↓ Enter · Esc", "↵ Esc"]
                }
            } else if app.recent_files.truncated {
                &[" agent files · partial"]
            } else {
                &[" agent files · prefix+f"]
            };
            // Shorten the label before dropping keyboard controls or coverage.
            let heading = headings
                .iter()
                .find(|heading| heading.width() <= content.width as usize)
                .copied()
                .unwrap_or(headings[headings.len() - 1]);
            frame.render_widget(
                Paragraph::new(fit(heading, content.width as usize)).style(dim),
                Rect::new(content.x, y, content.width, 1),
            );
            y += 1;
            if y < area.bottom() {
                if let Some(error) = &app.recent_files.open_error {
                    frame.render_widget(
                        Paragraph::new(fit(error, content.width as usize))
                            .style(Style::default().fg(app.palette.red)),
                        Rect::new(content.x, y, content.width, 1),
                    );
                } else if app.recent_files.loading {
                    frame.render_widget(
                        Paragraph::new(" reading agent activity…").style(dim),
                        Rect::new(content.x, y, content.width, 1),
                    );
                } else {
                    if let Some(error) = &app.recent_files.error {
                        for line in error.lines().take(area.bottom().saturating_sub(y) as usize) {
                            frame.render_widget(
                                Paragraph::new(fit(line, content.width as usize)).style(dim),
                                Rect::new(content.x, y, content.width, 1),
                            );
                            y += 1;
                        }
                    }
                    if app.recent_files.files.is_empty() {
                        if app.recent_files.error.is_none() {
                            frame.render_widget(
                                Paragraph::new(" no captured agent files").style(dim),
                                Rect::new(content.x, y, content.width, 1),
                            );
                        }
                    } else if y < area.bottom() {
                        let visible = area.bottom().saturating_sub(y) as usize;
                        let start = app
                            .recent_files
                            .scroll_offset
                            .min(app.recent_files.files.len().saturating_sub(1));
                        for (offset, file) in app
                            .recent_files
                            .files
                            .iter()
                            .skip(start)
                            .take(visible)
                            .enumerate()
                        {
                            let line_y = y + offset as u16;
                            let selected = app.recent_files.keyboard_focus
                                && app.recent_files.selected == Some(start + offset);
                            let prefix = if selected { "› " } else { "  " };
                            let now = std::time::UNIX_EPOCH
                                + std::time::Duration::from_secs(app.usage_now);
                            let age = crate::recent_files::age(file.modified, now);
                            let width = content.width as usize;
                            // Keep the path readable in a narrow sidebar. The
                            // provider label appears when there is room for it.
                            let suffix = if width >= 32 {
                                format!(" {age} {}", file.agent)
                            } else {
                                format!(" {age}")
                            };
                            let available = width.saturating_sub(prefix.width() + suffix.width());
                            let filename = crate::recent_files::display_name(&file.path, available);
                            let root = app
                                .recent_files
                                .root
                                .as_deref()
                                .unwrap_or(std::path::Path::new(""));
                            let relative = file.path.strip_prefix(root).unwrap_or(&file.path);
                            let parent = relative
                                .parent()
                                .filter(|path| !path.as_os_str().is_empty())
                                .map(|path| format!(" {}", path.display()))
                                .unwrap_or_default();
                            let parent = fit(&parent, available.saturating_sub(filename.width()));
                            let name_style = if selected {
                                Style::default()
                                    .fg(app.palette.accent)
                                    .add_modifier(Modifier::BOLD)
                            } else {
                                Style::default().fg(app.palette.text)
                            };
                            let mut spans = vec![
                                Span::raw(prefix),
                                Span::styled(filename, name_style),
                                Span::styled(parent, dim),
                                Span::styled(suffix, dim),
                            ];
                            if app.recent_files.truncated && offset + 1 == visible {
                                spans.push(Span::styled(" …", dim));
                            }
                            frame.render_widget(
                                Paragraph::new(Line::from(spans)),
                                Rect::new(content.x, line_y, content.width, 1),
                            );
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::state::{ContextMenuKind, Mode};
    use crate::{
        detect::{Agent, AgentState},
        tasks::{Tasks, TasksSnapshot},
        workspace::Workspace,
    };
    use ratatui::style::Modifier;
    fn state() -> AppState {
        let mut app = AppState::test_new();
        app.workspaces.push(Workspace::test_new("example"));
        app.active = Some(0);
        app.ensure_test_terminals();
        let terminal = app.terminals.values_mut().next().unwrap();
        terminal.set_agent_name("owner".into());
        terminal.set_detected_state(Some(Agent::Codex), AgentState::Working);
        app.tasks = TasksSnapshot {
            configured: true,
            tasks: Some(Tasks {
                rows: [
                    Mark::Run,
                    Mark::Approve,
                    Mark::Ready,
                    Mark::Wait,
                    Mark::Stuck,
                    Mark::Done,
                    Mark::Done,
                    Mark::Done,
                    Mark::Done,
                ]
                .into_iter()
                .enumerate()
                .map(|(i, mark)| Row::new(mark, format!("Task {i}"), "owner"))
                .collect(),
            }),
            error: None,
        };
        app
    }
    fn draw(app: &mut AppState, width: u16, height: u16) -> ratatui::buffer::Buffer {
        let area = Rect::new(0, 0, width, height);
        crate::ui::compute_view(app, area);
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        terminal.draw(|f| crate::ui::render(app, f)).unwrap();
        terminal.backend().buffer().clone()
    }
    fn text(buf: &ratatui::buffer::Buffer) -> String {
        buf.content.iter().map(|c| c.symbol()).collect()
    }
    fn strip_text(buf: &ratatui::buffer::Buffer, area: Rect) -> String {
        (area.y..area.bottom())
            .map(|y| buf[(area.x, y)].symbol())
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    #[test]
    fn task_spinner_tracks_the_assigned_pane_in_open_and_folded_views() {
        let mut app = state();
        let pane_id = app.workspaces[0].tabs[0].root_pane;
        let row = app.tasks.tasks.as_ref().unwrap().rows[0].clone();
        for state in [
            AgentState::Working,
            AgentState::Idle,
            AgentState::Blocked,
            AgentState::Unknown,
            AgentState::Working,
        ] {
            app.handle_app_event(crate::events::AppEvent::StateChanged {
                pane_id,
                agent: (state != AgentState::Unknown).then_some(Agent::Codex),
                state,
                blocked_reason: None,
                visible_blocker: state == AgentState::Blocked,
                visible_idle: state == AgentState::Idle,
                visible_working: state == AgentState::Working,
                process_exited: false,
                observed_at: std::time::Instant::now(),
            });
            let working = state == AgentState::Working;
            if state == AgentState::Idle {
                assert!(app.workspaces[0].pane_state(pane_id).unwrap().completed);
            }
            app.tasks_collapsed = false;
            let buf = draw(&mut app, 160, 40);
            let area = app.view.tasks_rect;
            assert_eq!(
                buf[(area.x + 2, area.y + 1)].symbol(),
                if working { "◐" } else { "·" }
            );
            assert_eq!(has_animation(&app), working);
            assert_eq!(
                row.live_mark(&app),
                if working { Mark::Run } else { Mark::Wait }
            );

            app.tasks_collapsed = true;
            let buf = draw(&mut app, 160, 40);
            assert_eq!(
                strip_text(&buf, app.view.tasks_rect),
                if working { "‹5◆1◐" } else { "‹5◆1" }
            );
            assert_eq!(has_animation(&app), working);
            assert_eq!(app.tasks.tasks.as_ref().unwrap().rows[0].mark, Mark::Run);
        }
    }

    #[test]
    fn qa_panel_rows_open_a_preview_with_question_answer_and_actions() {
        let mut app = state();
        let pane_id = app.workspaces[0].tabs[0].root_pane;
        app.qa.items.push(crate::qa::QaItem {
            id: 77,
            pane_id,
            pane_name: "Sonnet-high".into(),
            timestamp: 1_700_000_000,
            title: "Why?".into(),
            question: "Please inspect it. Why is the check failing?".into(),
            answer: Some("The fixture was missing.".into()),
            status: crate::qa::QaStatus::Answered,
        });
        app.usage_now = 1_700_000_020;
        let image = draw(&mut app, 120, 40);
        let rendered = text(&image);
        assert!(rendered.contains("Q&A"));
        assert!(rendered.contains("Why?"));
        let (line, _) = qa_header_and_rows(&app, app.view.tasks_rect).unwrap();
        let row = line + 1;
        assert_eq!(qa_row_at(&app, app.view.tasks_rect.x + 2, row), Some(77));
        assert!(qa_header_at(&app, app.view.tasks_rect.x + 2, line));

        app.qa_detail = Some(77);
        app.mode = Mode::QaDetail;
        let popup = text(&draw(&mut app, 120, 40));
        for needle in [
            "Question",
            "Please inspect it. Why is the check failing?",
            "Answer",
            "The fixture was missing.",
            "Jump to pane",
            "Dismiss / Mark read",
        ] {
            assert!(popup.contains(needle), "{needle} missing from popup");
        }
    }

    #[test]
    fn explicit_task_pane_takes_precedence_over_a_working_owner() {
        let mut app = state();
        let pane = app.workspaces[0].test_split(ratatui::layout::Direction::Horizontal);
        app.ensure_test_terminals();
        let workspace = &app.workspaces[0];
        let address = format!(
            "{}-{}",
            workspace.id,
            workspace.public_pane_number(pane).unwrap()
        );
        let mut row = app.tasks.tasks.as_ref().unwrap().rows[0].clone();
        assert_eq!(row.live_mark(&app), Mark::Run);
        row.pane = Some(address);
        assert_eq!(row.live_mark(&app), Mark::Wait);
        row.pane = None;
        row.who = "missing owner".into();
        assert_eq!(row.live_mark(&app), Mark::Wait);
    }

    #[test]
    fn folded_tasks_match_sidebar_and_return_width_to_five_panes() {
        let mut app = state();
        app.sidebar_collapsed = true;
        for direction in [
            ratatui::layout::Direction::Vertical,
            ratatui::layout::Direction::Horizontal,
            ratatui::layout::Direction::Horizontal,
            ratatui::layout::Direction::Vertical,
        ] {
            app.workspaces[0].test_split(direction);
        }
        draw(&mut app, 240, 40);
        let open_tasks_width = app.view.tasks_rect.width;
        let open_panes_width = app.view.terminal_area.width;
        app.tasks_collapsed = true;
        draw(&mut app, 240, 40);
        assert_eq!(app.view.pane_infos.len(), 5);
        assert_eq!(app.view.tasks_rect.width, app.view.sidebar_rect.width);
        assert_eq!(app.view.tasks_rect.width, 1);
        assert_eq!(app.view.tasks_rect.right(), 240);
        assert_eq!(app.view.terminal_area.right(), app.view.tasks_rect.x);
        assert_eq!(
            app.view.terminal_area.width,
            open_panes_width + open_tasks_width - 1
        );
        assert_eq!(column_width(&app, MIN_PANE_WIDTH), 0);
        assert_eq!(column_width(&app, MIN_PANE_WIDTH + 1), 1);
    }

    #[test]
    fn folded_tasks_click_target_covers_only_the_strip() {
        for at_bottom in [false, true] {
            let mut app = state();
            app.tasks_collapsed = true;
            draw(&mut app, 160, 40);
            let area = app.view.tasks_rect;
            let event = |column, row| MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column,
                row,
                modifiers: crossterm::event::KeyModifiers::NONE,
            };
            assert!(!mouse(&mut app, event(area.x - 1, area.y)));
            assert!(!mouse(&mut app, event(area.right(), area.y)));
            assert!(!mouse(&mut app, event(area.x, area.bottom())));
            assert!(app.tasks_collapsed);
            let row = if at_bottom { area.bottom() - 1 } else { area.y };
            assert!(mouse(&mut app, event(area.x, row)));
            assert!(!app.tasks_collapsed);
            assert!(text(&draw(&mut app, 160, 40)).contains("Task 0"));
        }
    }

    #[test]
    fn folded_tasks_preserve_large_counts_and_clip_short_windows() {
        let mut app = state();
        let rows = &mut app.tasks.tasks.as_mut().unwrap().rows;
        rows.extend((0..12).map(|i| Row::new(Mark::Approve, format!("Extra {i}"), "")));
        app.tasks_collapsed = true;
        let buf = draw(&mut app, 160, 40);
        assert_eq!(strip_text(&buf, app.view.tasks_rect), "‹17◆13◐");
        assert_eq!(app.view.tasks_rect.width, 1);
        assert!(has_animation(&app));
        app.view.tasks_rect.height = 6;
        assert!(!has_animation(&app));
        for height in 1..8 {
            draw(&mut app, 160, height);
        }
    }

    #[test]
    fn tasks_column_stays_open_until_panes_would_be_unusable() {
        let mut app = state();
        draw(&mut app, 160, 40);
        assert_eq!(app.view.tasks_rect.width, app.view.sidebar_rect.width);
        assert_eq!(app.view.tasks_rect.right(), 160);
        // A narrow window still shows the full column, the pane shrinks.
        draw(&mut app, 100, 40);
        assert_eq!(app.view.tasks_rect.width, app.view.sidebar_rect.width);
        assert!(app.view.terminal_area.width >= MIN_PANE_WIDTH);
        // Three panes side by side used to fold it at 160 columns.
        app.workspaces[0].test_split(ratatui::layout::Direction::Horizontal);
        app.workspaces[0].test_split(ratatui::layout::Direction::Horizontal);
        draw(&mut app, 160, 40);
        assert_eq!(app.view.tasks_rect.width, app.view.sidebar_rect.width);
        assert!(app
            .view
            .pane_infos
            .iter()
            .all(|p| p.rect.width >= MIN_PANE_WIDTH));
        // Only when a pane would drop under the floor does it fold.
        draw(&mut app, 130, 40);
        assert!(app.view.tasks_rect.width < app.view.sidebar_rect.width);
        assert_eq!(app.view.tasks_rect.width, 1);
        draw(&mut app, 240, 40);
        assert_eq!(app.view.tasks_rect.width, app.view.sidebar_rect.width);
        app.tasks = TasksSnapshot::default();
        draw(&mut app, 160, 40);
        assert!(app.view.tasks_rect.is_empty());
    }
    #[test]
    fn tasks_column_rows_done_limit_error_and_click_fold() {
        let mut app = state();
        let buf = draw(&mut app, 160, 40);
        let rendered = text(&buf);
        for title in [
            "Task 0", "Task 1", "Task 2", "Task 3", "Task 4", "Task 6", "Task 7", "Task 8",
        ] {
            assert!(rendered.contains(title), "{title}");
        }
        assert!(!rendered.contains("Task 5"));
        assert!(has_animation(&app));
        let area = app.view.tasks_rect;
        assert!(mouse(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: area.x + 2,
                row: area.y,
                modifiers: crossterm::event::KeyModifiers::NONE
            }
        ));
        let folded = draw(&mut app, 160, 40);
        assert_eq!(app.view.tasks_rect.width, 1);
        assert!(!text(&folded).contains("Task 0"));
        assert!(has_animation(&app));
        assert_eq!(strip_text(&folded, app.view.tasks_rect), "‹5◆1◐");
        assert_eq!(folded[(app.view.tasks_rect.x, 0)].fg, app.palette.accent);
        assert!(folded[(app.view.tasks_rect.x, 0)]
            .modifier
            .contains(Modifier::BOLD));
        let area = app.view.tasks_rect;
        assert!(mouse(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: area.x,
                row: area.y,
                modifiers: crossterm::event::KeyModifiers::NONE
            }
        ));
        assert!(text(&draw(&mut app, 160, 40)).contains("Task 0"));
        app.tasks.tasks = None;
        app.tasks.error = Some("Invalid tasks file".into());
        let buf = draw(&mut app, 160, 40);
        assert!(text(&buf).contains("Invalid tasks file"));
        assert_eq!(buf[(app.view.tasks_rect.x + 1, 1)].fg, app.palette.overlay0);
        assert_eq!(fit("一二三", 4), "一…");
        assert_eq!(fit("a\nb", 8), "a b");
        let line = row_line(&app, &Row::new(Mark::Ready, "wide 一 title", "owner"), 25);
        assert_eq!(line.width(), 25);
    }

    #[test]
    fn tasks_column_prefix_key_and_quiet_summary_are_visible() {
        let mut app = crate::app::App::new(
            &crate::config::Config::default(),
            true,
            None,
            tokio::sync::mpsc::unbounded_channel().1,
            crate::api::EventHub::default(),
        );
        app.state = state();
        let open = draw(&mut app.state, 160, 40);
        assert!(text(&open).contains("Task 0"));
        app.state.mode = crate::app::Mode::Prefix;
        app.handle_prefix_key(crate::input::TerminalKey::new(
            crossterm::event::KeyCode::Char('t'),
            crossterm::event::KeyModifiers::NONE,
        ));
        assert!(app.state.tasks_collapsed);
        let strip = draw(&mut app.state, 160, 40);
        assert!(!text(&strip).contains("Task 0"));
        let area = app.state.view.tasks_rect;
        assert_eq!(strip_text(&strip, area), "‹5◆1◐");
        app.state.mode = crate::app::Mode::Prefix;
        app.handle_prefix_key(crate::input::TerminalKey::new(
            crossterm::event::KeyCode::Char('t'),
            crossterm::event::KeyModifiers::NONE,
        ));
        assert!(!app.state.tasks_collapsed);
        assert!(text(&draw(&mut app.state, 160, 40)).contains("Task 0"));
        app.state.tasks_collapsed = true;
        app.state
            .tasks
            .tasks
            .as_mut()
            .unwrap()
            .rows
            .iter_mut()
            .for_each(|r| r.mark = Mark::Done);
        let quiet = draw(&mut app.state, 160, 40);
        let area = app.state.view.tasks_rect;
        assert_eq!(strip_text(&quiet, area), "‹0");
        assert!(!has_animation(&app.state));
    }
    #[test]
    fn tasks_column_render_example() {
        let mut app = state();
        let Ok(output) = std::env::var("HERDR_TASKS_RENDER_OUTPUT") else {
            return;
        };
        let mut watcher = crate::tasks::TasksWatcher::new(crate::tasks::configured_path(None));
        watcher.poll(std::time::Instant::now(), &mut app.tasks);
        assert!(app.tasks.error.is_none());
        app.mode = crate::app::Mode::Terminal;
        app.workspaces[0].cached_git_branch = None;
        app.ensure_test_terminals();
        for terminal in app.terminals.values_mut() {
            terminal.cwd = std::env::temp_dir().join("synthetic-project");
            terminal.set_agent_name("builder".into());
            terminal.set_detected_state(
                Some(crate::detect::Agent::Pi),
                crate::detect::AgentState::Working,
            );
            terminal.session_title = Some("Prepare release".into());
        }
        // Wider synthetic sidebar shows the external dispatcher's current titles.
        app.sidebar_width = 42;
        app.sidebar_max_width = 50;
        let mut cells = Vec::new();
        for (collapsed, caption) in [
            (false, "OPEN — tasks header folds"),
            (true, "FOLDED — prefix+t opens"),
        ] {
            app.tasks_collapsed = collapsed;
            let buf = draw(&mut app, 180, 24);
            if collapsed {
                assert!(!text(&buf).contains("tasks ▾"));
            } else {
                assert!(text(&buf).contains("tasks ▾"));
            }
            let mut caption_row =
                vec![serde_json::json!({"text":" ","fg":"Rgb(205, 214, 244)","bold":true}); 180];
            for (x, ch) in caption.chars().enumerate() {
                caption_row[x]["text"] = serde_json::json!(ch.to_string());
            }
            cells.push(caption_row);
            for y in 0..buf.area.height {
                cells.push((0..buf.area.width).map(|x| {let c=&buf[(x,y)];serde_json::json!({"text":c.symbol(),"fg":format!("{:?}",c.fg),"bold":c.modifier.contains(Modifier::BOLD)})}).collect::<Vec<_>>());
            }
        }
        std::fs::write(output, serde_json::to_vec_pretty(&cells).unwrap()).unwrap();
    }

    #[test]
    fn recent_file_rows_render_below_tasks_and_hit_testing_tracks_newest_insertions() {
        let mut app = state();
        app.recent_files = crate::recent_files::RecentFilesSnapshot {
            root: Some("/project".into()),
            files: ["/project/reports/first.md", "/project/reports/second.html"]
                .into_iter()
                .map(|path| crate::recent_files::RecentFile {
                    path: path.into(),
                    modified: std::time::SystemTime::now(),
                    agent: "codex".into(),
                })
                .collect(),
            ..Default::default()
        };
        let buf = draw(&mut app, 160, 24);
        let area = app.view.tasks_rect;
        let rendered = text(&buf);
        if let Ok(path) = std::env::var("HERDR_RECENT_AGENT_FILES_RENDER") {
            std::fs::write(path, rendered.as_bytes()).expect("write recent agent file render");
        }
        assert!(rendered.contains("agent files"));
        assert!(
            rendered.contains("Task 0"),
            "top-priority task remains visible"
        );
        app.recent_files.truncated = true;
        let partial_rendered = text(&draw(&mut app, 160, 24));
        assert!(partial_rendered.contains("partial"));
        app.recent_files.truncated = false;
        assert!(
            rendered.contains("reports"),
            "relative parent path is discoverable"
        );
        let find_row = |buffer: &ratatui::buffer::Buffer, needle: &str| {
            (area.y..area.bottom())
                .find(|y| {
                    (area.x..area.right())
                        .map(|x| buffer[(x, *y)].symbol())
                        .collect::<String>()
                        .contains(needle)
                })
                .unwrap_or_else(|| panic!("{needle} missing; rendered: {}", text(buffer)))
        };
        let first = find_row(&buf, "first.md");
        assert_eq!(recent_file_at(&app, area.x + 1, first), Some(0));

        app.recent_files.files.insert(
            0,
            crate::recent_files::RecentFile {
                path: "/project/reports/new.webp".into(),
                modified: std::time::SystemTime::now(),
                agent: "cursor".into(),
            },
        );
        let buf = draw(&mut app, 160, 24);
        let newest = find_row(&buf, "new.webp");
        assert_eq!(recent_file_at(&app, area.x + 1, newest), Some(0));
        let first_after = find_row(&buf, "first.md");
        assert_eq!(recent_file_at(&app, area.x + 1, first_after), Some(1));
        app.recent_files.scroll_offset = 1;
        let scrolled = draw(&mut app, 160, 24);
        let first_visible = find_row(&scrolled, "first.md");
        assert_eq!(recent_file_at(&app, area.x + 1, first_visible), Some(1));

        if let Ok(path) = std::env::var("HERDR_RECENT_FILES_RENDER_OUTPUT") {
            let cells = (0..buf.area.height)
                .map(|y| {
                    (0..buf.area.width)
                        .map(|x| {
                            let cell = &buf[(x, y)];
                            serde_json::json!({
                                "text": cell.symbol(),
                                "fg": format!("{:?}", cell.fg),
                                "bold": cell.modifier.contains(Modifier::BOLD)
                            })
                        })
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>();
            std::fs::write(
                path,
                serde_json::to_vec_pretty(&cells).expect("serialize rendered cells"),
            )
            .expect("write rendered UI capture");
        }
    }

    #[test]
    fn focused_partial_recent_files_keep_key_hints_at_narrow_widths() {
        for width in (0..=64).rev() {
            let mut app = state();
            app.tasks.tasks.as_mut().unwrap().rows.clear();
            app.sidebar_width = width + 1;
            app.sidebar_min_width = width + 1;
            app.sidebar_max_width = width + 1;
            app.recent_files.truncated = true;
            app.recent_files.keyboard_focus = true;
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(width + 3, 5)).unwrap();
            terminal
                .draw(|frame| {
                    frame.buffer_mut()[(0, 1)].set_symbol("L");
                    frame.buffer_mut()[(width + 2, 1)].set_symbol("R");
                    render(&app, frame, Rect::new(1, 0, width + 1, 5));
                })
                .unwrap();
            let buf = terminal.backend().buffer();
            let heading_row = (0..5)
                .find(|row| {
                    (2..width + 2)
                        .map(|x| buf[(x, *row)].symbol())
                        .collect::<String>()
                        .contains("Esc")
                })
                .unwrap_or(1);
            let heading = (2..width + 2)
                .map(|x| buf[(x, heading_row)].symbol())
                .collect::<String>();
            assert_eq!(buf[(0, 1)].symbol(), "L");
            assert_eq!(buf[(width + 2, 1)].symbol(), "R");
            assert!(heading.width() <= width as usize, "{width}: {heading}");
            if width >= 13 {
                assert!(heading.contains("partial"), "{width}: {heading}");
                assert!(heading.contains("Esc"), "{width}: {heading}");
                assert!(
                    heading.contains("Enter") || heading.contains('↵'),
                    "{width}: {heading}"
                );
            }
            if width >= 25 {
                assert!(heading.contains("↑↓ Enter · Esc"), "{width}: {heading}");
            }
            if width >= 40 {
                assert!(heading.contains("agent files"), "{width}: {heading}");
            }
        }
    }

    #[test]
    fn partial_recent_files_error_keeps_valid_rows_rendered_and_selectable() {
        let mut app = state();
        app.recent_files = crate::recent_files::RecentFilesSnapshot {
            root: Some("/project".into()),
            files: ["/project/reports/first.md", "/project/reports/second.html"]
                .into_iter()
                .map(|path| crate::recent_files::RecentFile {
                    path: path.into(),
                    modified: std::time::SystemTime::now(),
                    agent: "codex".into(),
                })
                .collect(),
            truncated: true,
            error: Some("Partial activity: some records could not be read".into()),
            selected: Some(1),
            keyboard_focus: true,
            ..Default::default()
        };

        let buf = draw(&mut app, 160, 24);
        let area = app.view.tasks_rect;
        let rendered = text(&buf);
        assert!(rendered.contains("partial"));
        let rendered_lines = (area.y..area.bottom())
            .map(|row| {
                (area.x..area.right())
                    .map(|x| buf[(x, row)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>();
        assert!(rendered_lines
            .iter()
            .any(|line| line.contains("Partial activity")));
        assert!(rendered.contains("first.md"));
        assert!(rendered.contains("second.html"));
        assert_eq!(
            crate::recent_files::selected_for_open(&app.recent_files),
            Some(1)
        );

        let selected_row = (area.y..area.bottom())
            .find(|row| {
                (area.x..area.right())
                    .map(|x| buf[(x, *row)].symbol())
                    .collect::<String>()
                    .contains("second.html")
            })
            .expect("second captured row should render");
        assert_eq!(recent_file_at(&app, area.x + 1, selected_row), Some(1));
        let selected_line = (area.x..area.right())
            .map(|x| buf[(x, selected_row)].symbol())
            .collect::<String>();
        assert!(selected_line.contains("› second.html"), "{selected_line}");

        app.recent_files.files.clear();
        let error_only = draw(&mut app, 160, 24);
        let error_lines = (area.y..area.bottom())
            .map(|row| {
                (area.x..area.right())
                    .map(|x| error_only[(x, row)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>();
        assert!(error_lines
            .iter()
            .any(|line| line.contains("Partial activity")));
        let error_only = text(&error_only);
        assert!(!error_only.contains("no captured agent files"));
        assert!(!error_only.contains("second.html"));
    }

    #[test]
    fn combined_diagnostics_are_visible_at_sixty_columns_with_correct_hit_rows() {
        let mut app = state();
        app.sidebar_width = 60;
        app.sidebar_max_width = 64;
        app.tasks.tasks.as_mut().unwrap().rows.clear();
        app.recent_files.error = Some("Some agent file events were incomplete or unsupported\nFile watcher partial, coverage may be incomplete".into());
        app.recent_files
            .files
            .push(crate::recent_files::RecentFile {
                path: "/project/visible.txt".into(),
                modified: std::time::SystemTime::now(),
                agent: String::new(),
            });
        let buf = draw(&mut app, 180, 24);
        let area = app.view.tasks_rect;
        assert_eq!(area.width, 60);
        let lines: Vec<_> = (area.y..area.bottom())
            .map(|y| {
                (area.x..area.right())
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect();
        let journal = lines
            .iter()
            .position(|line| line.contains("Some agent file events were incomplete or unsupported"))
            .unwrap();
        assert!(lines[journal + 1].contains("File watcher partial, coverage may be incomplete"));
        let file = lines
            .iter()
            .position(|line| line.contains("visible.txt"))
            .unwrap();
        assert_eq!(recent_file_viewport(&app).unwrap().0, area.y + file as u16);
        assert_eq!(
            recent_file_at(&app, area.x + 2, area.y + file as u16),
            Some(0)
        );
    }

    #[test]
    fn disappearing_viewport_clears_keyboard_focus_during_layout() {
        for (width, height, collapsed) in [(180, 24, true), (40, 24, false), (180, 2, false)] {
            let mut app = state();
            app.recent_files.keyboard_focus = true;
            app.recent_files.selected = Some(0);
            app.tasks_collapsed = collapsed;
            draw(&mut app, width, height);
            assert!(recent_file_viewport(&app).is_none());
            // Layout alone cannot decide whether this is the typing client.
            // The key-time hidden-panel check releases focus and forwards keys.
            assert!(app.recent_files.keyboard_focus);
            assert_eq!(app.recent_files.selected, Some(0));
        }
    }

    fn row_text(buf: &ratatui::buffer::Buffer, area: Rect, y: u16) -> String {
        (area.x..area.right())
            .map(|x| buf[(x, y)].symbol())
            .collect()
    }

    #[test]
    fn task_hit_testing_matches_what_is_drawn_for_open_and_done_rows() {
        let mut app = state();
        let buf = draw(&mut app, 160, 40);
        let area = app.view.tasks_rect;
        let x = area.x + 2;
        assert_eq!(
            task_row_at(&app, x, area.y),
            None,
            "the heading is not a row"
        );
        // Open rows 0..=4 sit right under the heading, then the divider.
        for index in 0..5 {
            let y = area.y + 1 + index as u16;
            assert_eq!(task_row_at(&app, x, y), Some(index));
            assert!(row_text(&buf, area, y).contains(&format!("Task {index}")));
        }
        assert_eq!(task_row_at(&app, x, area.y + 6), None, "the divider");
        // Of four done rows only the last three are drawn, and only they hit.
        for (offset, index) in [6usize, 7, 8].into_iter().enumerate() {
            let y = area.y + 7 + offset as u16;
            assert_eq!(task_row_at(&app, x, y), Some(index));
            assert!(row_text(&buf, area, y).contains(&format!("Task {index}")));
        }
        assert_eq!(task_row_at(&app, x, area.y + 10), None, "below the rows");
        // The divider column and the cells outside the column are not rows.
        assert_eq!(task_row_at(&app, area.x, area.y + 1), None);
        assert_eq!(task_row_at(&app, area.right(), area.y + 1), None);
        assert_eq!(visible_open_tasks(&app), 5);
        // A folded strip has no rows at all.
        app.tasks_collapsed = true;
        draw(&mut app, 160, 40);
        assert_eq!(task_row_at(&app, app.view.tasks_rect.x, 1), None);
        assert_eq!(visible_open_tasks(&app), 0);
    }

    #[test]
    fn task_hit_testing_follows_a_short_window_and_a_list_with_no_open_rows() {
        let mut app = state();
        draw(&mut app, 160, 40);
        app.view.tasks_rect.height = 3;
        let area = app.view.tasks_rect;
        assert_eq!(visible_open_tasks(&app), 2);
        assert_eq!(task_row_at(&app, area.x + 2, area.y + 2), Some(1));
        assert_eq!(task_row_at(&app, area.x + 2, area.y + 3), None);

        let mut app = state();
        for row in &mut app.tasks.tasks.as_mut().unwrap().rows {
            row.mark = Mark::Done;
        }
        draw(&mut app, 160, 40);
        let area = app.view.tasks_rect;
        assert_eq!(visible_open_tasks(&app), 0);
        assert_eq!(
            task_row_at(&app, area.x + 2, area.y + 1),
            None,
            "the divider is first"
        );
        assert_eq!(task_row_at(&app, area.x + 2, area.y + 2), Some(6));
    }

    #[test]
    fn selected_row_shows_start_or_resume_and_the_highlight() {
        let mut app = state();
        let rows = app.tasks.tasks.as_ref().unwrap().rows.clone();
        assert!(app.tasks_ui.select(&rows, 2));
        let buf = draw(&mut app, 160, 40);
        let area = app.view.tasks_rect;
        let ready = row_text(&buf, area, area.y + 3);
        assert!(ready.contains("▶ start"), "{ready}");
        assert!(
            !ready.contains("owner"),
            "the button takes the owner's place"
        );
        assert_eq!(buf[(area.x + 4, area.y + 3)].bg, app.palette.surface0);
        for other in [1u16, 2, 4, 5] {
            assert!(!row_text(&buf, area, area.y + other).contains('▶'));
            assert_ne!(buf[(area.x + 4, area.y + other)].bg, app.palette.surface0);
        }
        assert!(app.tasks_ui.select(&rows, 0));
        let buf = draw(&mut app, 160, 40);
        assert!(row_text(&buf, area, area.y + 1).contains("▶ resume"));
        // Too narrow to spare the room: the owner stays, Enter still works.
        app.sidebar_width = 14;
        app.sidebar_min_width = 14;
        app.sidebar_max_width = 14;
        let buf = draw(&mut app, 160, 40);
        let area = app.view.tasks_rect;
        assert!(!row_text(&buf, area, area.y + 1).contains('▶'));
        // The heading tells the keyboard user what the keys do.
        assert!(!text(&buf).contains("Enter start"));
        app.tasks_ui.keyboard_focus = true;
        app.sidebar_width = 40;
        app.sidebar_min_width = 40;
        app.sidebar_max_width = 40;
        assert!(text(&draw(&mut app, 160, 40)).contains("↑↓ Enter start · Esc"));
    }

    #[test]
    fn clicking_the_button_only_counts_on_the_selected_open_row() {
        let mut app = state();
        draw(&mut app, 160, 40);
        let area = app.view.tasks_rect;
        let rows = app.tasks.tasks.as_ref().unwrap().rows.clone();
        let right_edge = area.right() - 1;
        let click = |app: &mut AppState, column, row| {
            mouse(
                app,
                MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Left),
                    column,
                    row,
                    modifiers: crossterm::event::KeyModifiers::NONE,
                },
            )
        };
        // First click selects and hands over the keyboard, nothing starts.
        assert!(click(&mut app, right_edge, area.y + 3));
        assert_eq!(app.tasks_ui.selected_index(&rows), Some(2));
        assert!(app.tasks_ui.keyboard_focus);
        assert!(app.task_request.is_none());
        draw(&mut app, 160, 40);
        // The button lives at the right end; the title does not start anything.
        assert!(click(&mut app, area.x + 4, area.y + 3));
        assert!(app.task_request.is_none());
        assert!(click(&mut app, right_edge, area.y + 3));
        assert_eq!(
            app.task_request,
            Some(TaskRequest::Start(TaskRef::of(2, &rows[2])))
        );
        // Another row's right end only selects it.
        app.task_request = None;
        assert!(click(&mut app, right_edge, area.y + 2));
        assert!(app.task_request.is_none());
        assert_eq!(app.tasks_ui.selected_index(&rows), Some(1));
        // Done rows are history: not selected, never started, selection kept.
        assert!(click(&mut app, right_edge, area.y + 7));
        assert!(app.task_request.is_none());
        assert_eq!(app.tasks_ui.selected_index(&rows), Some(1));
        // The heading still folds the column.
        assert!(click(&mut app, area.x + 2, area.y));
        assert!(app.tasks_collapsed);
    }

    #[test]
    fn right_click_selects_without_the_keyboard_and_opens_a_task_menu_on_any_row() {
        let mut app = state();
        draw(&mut app, 160, 40);
        let area = app.view.tasks_rect;
        let rows = app.tasks.tasks.as_ref().unwrap().rows.clone();
        let right = |app: &mut AppState, row| {
            mouse(
                app,
                MouseEvent {
                    kind: MouseEventKind::Down(MouseButton::Right),
                    column: area.x + 3,
                    row,
                    modifiers: crossterm::event::KeyModifiers::NONE,
                },
            )
        };
        let expected = [
            (0usize, area.y + 1, "Running · owner"),
            (1, area.y + 2, "Waiting for approval · owner"),
            (2, area.y + 3, "Ready to start · owner"),
            (3, area.y + 4, "Waiting · owner"),
            (4, area.y + 5, "Stuck · owner"),
            (8, area.y + 9, "Done · owner"),
        ];
        for (index, y, header) in expected {
            app.mode = Mode::Terminal;
            app.context_menu = None;
            assert!(right(&mut app, y));
            assert_eq!(app.mode, Mode::ContextMenu, "row {index}");
            let menu = app.context_menu.as_ref().unwrap();
            assert!(matches!(
                &menu.kind,
                ContextMenuKind::Task { task, mark }
                    if task == &TaskRef::of(index, &rows[index]) && *mark == rows[index].mark
            ));
            assert_eq!(menu.items()[0], header);
            assert!(!menu.item_enabled(0), "the header is not a choice");
            assert_eq!(menu.list.highlighted, MENU_FIRST_ACTION);
            assert_eq!((menu.x, menu.y), (area.x + 3, y));
        }
        // Only open rows take selection, and a right click never gives the
        // keyboard to the list, so Enter keeps going to the pane.
        assert_eq!(app.tasks_ui.selected_index(&rows), Some(4));
        assert!(!app.tasks_ui.keyboard_focus);
        // No row, no menu.
        app.mode = Mode::Terminal;
        app.context_menu = None;
        assert!(right(&mut app, area.y));
        assert!(app.context_menu.is_none());
        assert_eq!(app.mode, Mode::Terminal);
    }

    #[test]
    fn inspect_overlay_shows_the_whole_task_in_plain_english() {
        let mut app = state();
        let title = format!(
            "{} ENDMARK",
            "A very long task title that would never fit a column".repeat(2)
        );
        {
            let row = &mut app.tasks.tasks.as_mut().unwrap().rows[1];
            row.title = title.clone();
            row.who = "overseer".into();
            row.pane = Some("overseer-2".into());
            row.prompt = Some("First line of the prompt\nSecond line\u{1b}[31m of it".into());
            row.cwd = Some("~/code/herdr".into());
            row.command = Some("cargo test -p herdr".into());
            row.summary = Some("Plain summary line.".into());
            row.details = Some("Details line one.\nDetails line two.".into());
        }
        let row = app.tasks.tasks.as_ref().unwrap().rows[1].clone();
        app.task_detail = Some(TaskRef::of(1, &row));
        app.mode = Mode::TaskDetail;
        let rendered = text(&draw(&mut app, 160, 40));
        for needle in [
            "ENDMARK",
            "Waiting for approval",
            "overseer",
            "overseer-2",
            "Plain summary line.",
            "Details line one.",
            "Details line two.",
            "First line of the prompt",
            "Second line",
            "~/code/herdr",
            "cargo test -p herdr",
            "s start task",
            "Esc or click to close",
        ] {
            assert!(rendered.contains(needle), "{needle} missing in {rendered}");
        }
        assert!(
            !rendered.contains('\u{1b}'),
            "control characters are not drawn"
        );
        // Optional fields that are not set are not drawn.
        let mut app = state();
        let row = app.tasks.tasks.as_ref().unwrap().rows[0].clone();
        app.task_detail = Some(TaskRef::of(0, &row));
        app.mode = Mode::TaskDetail;
        let rendered = text(&draw(&mut app, 160, 40));
        assert!(rendered.contains("Running"));
        for absent in ["Pane", "Folder", "Command", "Prompt", "Summary", "Details"] {
            assert!(!rendered.contains(absent), "{absent} should not show");
        }
        assert!(
            rendered.contains("s start task"),
            "a running task can start"
        );
        // A done task has nothing to start, so the popup does not offer it.
        app.tasks.tasks.as_mut().unwrap().rows[0].mark = Mark::Done;
        let row = app.tasks.tasks.as_ref().unwrap().rows[0].clone();
        app.task_detail = Some(TaskRef::of(0, &row));
        let rendered = text(&draw(&mut app, 160, 40));
        assert!(!rendered.contains("s start task"));
        assert!(rendered.contains("Esc or click to close"));
        // The task left the file while the overlay was up.
        app.tasks.tasks.as_mut().unwrap().rows.clear();
        assert!(text(&draw(&mut app, 160, 40)).contains("no longer in the tasks file"));
        // A window too small for the overlay does not panic.
        for (w, h) in [(1, 1), (10, 3), (30, 6)] {
            draw(&mut app, w, h);
        }
    }
}
