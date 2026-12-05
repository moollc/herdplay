use super::super::AgentState;

pub(super) fn detect(content: &str) -> AgentState {
    if has_visible_idle(content) {
        AgentState::Idle
    } else if has_visible_blocker(content) {
        AgentState::Blocked
    } else if has_visible_working(content) {
        AgentState::Working
    } else {
        AgentState::Idle
    }
}

pub(super) fn has_visible_idle(content: &str) -> bool {
    bottom_lines(content, 4).iter().any(|line| {
        let line = line.trim_start_matches(['>', '›']).trim();
        let line = line
            .strip_suffix(" ↵")
            .or_else(|| line.strip_suffix(" enter"))
            .unwrap_or(line);
        line == "ask a question or describe a task"
    })
}

pub(super) fn has_visible_blocker(content: &str) -> bool {
    let lines = bottom_lines(content, 8);
    let text = lines.join(" ");
    let footer = text.rsplit_once("esc to close").map(|(_, tail)| tail);
    let action = lines.iter().any(|line| {
        let line = line.trim_start_matches(['>', '❯']).trim();
        matches!(
            line,
            "allow"
                | "always allow"
                | "deny"
                | "always deny"
                | "yes, single permission"
                | "trust, always allow in this session"
                | "no (tab to edit)"
                | "entire tool"
        ) || line.starts_with("entire tool (")
            || line.starts_with("trust entire tool")
    });
    let approval = action
        && footer.is_some_and(|tail| {
            tail.contains("to navigate")
                || tail.contains("enter to see more options")
                || text.contains("requires approval")
        });
    let modify_request = lines.last().is_some_and(|line| line == "esc to close")
        && lines
            .iter()
            .any(|line| line.contains("requires approval · modify request"))
        && lines.iter().any(|line| line.starts_with(['>', '›']))
        && lines
            .iter()
            .any(|line| line.starts_with("───") && line.chars().all(|ch| ch == '─'));
    let crew = [
        "tool approval",
        "approve all pending",
        "configure individually",
        "exit (cancel subagents)",
    ]
    .iter()
    .all(|label| text.contains(label));
    let question = ["to navigate", "to submit", "esc to cancel"]
        .iter()
        .all(|label| text.contains(label));
    approval || modify_request || crew || question
}

pub(super) fn has_visible_working(content: &str) -> bool {
    let status = bottom_lines(content, 4).join(" ");
    status.contains("kiro is working")
        || (status.contains("esc to cancel") && has_kiro_tool_spinner(content))
}

fn has_kiro_tool_spinner(content: &str) -> bool {
    content
        .lines()
        .rev()
        .filter(|line| !line.trim().is_empty())
        .take(8)
        .any(|line| {
            let mut chars = line.trim_start().chars();
            chars
                .next()
                .is_some_and(|ch| matches!(ch, '◔' | '◑' | '◕' | '●'))
                && chars
                    .as_str()
                    .trim_start()
                    .chars()
                    .next()
                    .is_some_and(char::is_alphabetic)
        })
}

fn bottom_lines(content: &str, count: usize) -> Vec<String> {
    let mut lines = content
        .lines()
        .rev()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(count)
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>();
    lines.reverse();
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_kiro_controls_keep_approval_separate_from_old_output() {
        for screen in [
            "tool output\n❯ Allow\nAlways allow\nESC to close · ↑/↓ to navigate",
            "1. Plain option\n↑/↓ to navigate · enter to submit · esc to cancel",
            "────────────────\nShell requires approval · modify request\n› echo hello\n────────────────\nesc to close",
        ] {
            assert_eq!(detect(screen), AgentState::Blocked, "{screen}");
            assert!(has_visible_blocker(screen), "{screen}");
        }
        let screen = "Kiro is working · type to steer · ctrl+s to queue\n> Ask a question or describe a task ↵";
        assert_eq!(detect(screen), AgentState::Idle);
    }
}
