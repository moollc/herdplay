use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
    Frame,
};

use super::widgets::{
    action_button_width, modal_stack_areas, panel_contrast_fg, render_action_button,
    render_modal_shell,
};
use crate::app::AppState;

pub(super) fn render_onboarding_overlay(app: &AppState, frame: &mut Frame, area: Rect) {
    super::dim_background(frame, area);
    render_onboarding_welcome(app, frame, area);
}

pub(crate) fn onboarding_welcome_continue_rect(area: Rect) -> Rect {
    Rect::new(
        area.x,
        area.y,
        action_button_width(Some("↵"), "continue"),
        1,
    )
}

fn render_onboarding_welcome(app: &AppState, frame: &mut Frame, area: Rect) {
    let Some(inner) = render_modal_shell(frame, area, 64, 16, &app.palette) else {
        return;
    };
    if inner.height < 11 {
        return;
    }

    let stack = modal_stack_areas(inner, 2, 0, 1, 1);
    let header_rows =
        Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).areas::<2>(stack.header);
    let content_rows = Layout::vertical([
        Constraint::Length(3),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(0),
    ])
    .areas::<4>(stack.content);

    frame.render_widget(
        Paragraph::new("  herdr").style(
            Style::default()
                .fg(app.palette.text)
                .add_modifier(Modifier::BOLD),
        ),
        header_rows[0],
    );
    frame.render_widget(
        Paragraph::new("  terminal workspace manager for coding agents")
            .style(Style::default().fg(app.palette.overlay0)),
        header_rows[1],
    );

    frame.render_widget(
        Paragraph::new(
            "  this is a mouse-first terminal.\n  click the sidebar to switch spaces, drag pane\n  borders to resize, right-click for context menus.",
        )
        .style(Style::default().fg(app.palette.overlay1)),
        content_rows[0],
    );

    let accent = Style::default()
        .fg(app.palette.accent)
        .add_modifier(Modifier::BOLD);
    let hint_style = Style::default().fg(app.palette.overlay1);
    let prefix = crate::config::format_key_combo((app.prefix_code, app.prefix_mods));
    let prefix_hint = [
        Span::raw("  "),
        Span::styled(prefix, accent),
        Span::styled(" enters prefix mode", hint_style),
    ];
    let help_hint = [
        Span::styled("?", accent),
        Span::styled(" shows keybinds and settings", hint_style),
    ];
    let key_line = Line::from(
        prefix_hint
            .iter()
            .cloned()
            .chain([Span::styled(" · ", hint_style)])
            .chain(help_hint.iter().cloned())
            .collect::<Vec<_>>(),
    );
    if key_line.width() <= usize::from(content_rows[2].width) {
        frame.render_widget(Paragraph::new(key_line), content_rows[2]);
    } else {
        frame.render_widget(
            Paragraph::new(Line::from(prefix_hint.to_vec())),
            content_rows[1],
        );
        let help_line = Line::from(
            [Span::raw("  "), Span::styled(" · ", hint_style)]
                .into_iter()
                .chain(help_hint)
                .collect::<Vec<_>>(),
        );
        frame.render_widget(Paragraph::new(help_line), content_rows[2]);
    }

    frame.render_widget(
        Paragraph::new("  next: install optional agent integrations for more reliable state")
            .style(Style::default().fg(app.palette.overlay1)),
        content_rows[3],
    );

    let continue_rect = onboarding_welcome_continue_rect(stack.actions.unwrap_or_default());
    render_action_button(
        frame,
        continue_rect,
        Some("↵"),
        "continue",
        Style::default()
            .fg(panel_contrast_fg(&app.palette))
            .bg(app.palette.accent)
            .add_modifier(Modifier::BOLD),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use ratatui::{backend::TestBackend, Terminal};

    fn welcome_rows(binding: Option<&str>) -> Vec<String> {
        let mut app = AppState::test_new();
        if let Some(binding) = binding {
            let config: Config = toml::from_str(&format!("[keys]\nprefix = {binding:?}")).unwrap();
            (app.prefix_code, app.prefix_mods) = config.prefix_key();
        }
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| render_onboarding_overlay(&app, frame, frame.area()))
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content()
            .chunks(80)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect())
            .collect()
    }

    #[test]
    fn onboarding_shows_live_prefix_in_fixed_modal() {
        let default = welcome_rows(None);
        assert!(default
            .iter()
            .any(|row| row.contains("ctrl+b enters prefix mode · ? shows keybinds and settings")));

        let custom = welcome_rows(Some("right_alt"));
        assert!(custom
            .iter()
            .any(|row| row.contains("right_alt enters prefix mode")));

        let long_binding = "ctrl+alt+shift+hyper+backspace";
        let long = welcome_rows(Some(long_binding));
        assert!(long
            .iter()
            .any(|row| row.contains(&format!("{long_binding} enters prefix mode"))));
        assert!(long
            .iter()
            .any(|row| row.contains("? shows keybinds and settings")));
        for label in ["herdr", "next: install optional", "continue"] {
            assert_eq!(
                default.iter().position(|row| row.contains(label)),
                long.iter().position(|row| row.contains(label))
            );
        }
    }
}
