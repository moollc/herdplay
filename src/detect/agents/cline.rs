use super::super::AgentState;

pub(super) fn detect(content: &str) -> AgentState {
    let lower = content.to_lowercase();
    let lines: Vec<_> = content
        .lines()
        .rev()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(24)
        .collect();
    let recent = lines.join(" ").to_ascii_lowercase();
    let navigation = recent.contains("(tab)") && recent.contains("shift+tab");
    let inline_approval = [
        "cline needs permission",
        "approve tool call?",
        "[y] approve",
        "[n] deny",
    ]
    .iter()
    .all(|label| recent.contains(label));
    let inline_question = navigation
        && lines
            .iter()
            .any(|line| line.eq_ignore_ascii_case("cline is asking a question"))
        && lines
            .iter()
            .any(|line| line.starts_with("> ") && line.len() > 2);

    // Blocked
    if inline_approval || inline_question || lower.contains("let cline use this tool") {
        return AgentState::Blocked;
    }
    // [act mode] or [plan mode] followed by "yes"
    if (lower.contains("[act mode]") || lower.contains("[plan mode]")) && lower.contains("yes") {
        return AgentState::Blocked;
    }

    // Idle
    let has_recent_spinner = lines.iter().take(20).any(|line| {
        let mut chars = line.chars();
        chars
            .next()
            .is_some_and(|ch| ('\u{2801}'..='\u{28ff}').contains(&ch))
            && chars.as_str().starts_with(char::is_whitespace)
            && !chars.as_str().trim().is_empty()
    });
    if has_recent_spinner || recent.contains("thinking... (esc to cancel)") {
        return AgentState::Working;
    }
    let composer = navigation
        && recent.contains('─')
        && lines.iter().take(12).any(|line| line.starts_with('❯'));
    if composer || lower.contains("cline is ready for your message") {
        return AgentState::Idle;
    }

    // Cline defaults to working (unlike most agents that default to idle)
    AgentState::Working
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cline_distinguishes_inline_actions_and_its_idle_composer() {
        let composer = "────────\n❯ Type a message\n────────\n(Tab) switch mode · Shift+Tab";
        assert_eq!(detect(composer), AgentState::Idle);
        assert_eq!(
            detect(&format!("⠋ Reading the workspace\n{composer}")),
            AgentState::Working
        );
        assert_eq!(
            detect("Cline needs permission\nApprove tool call?\n[y] Approve · [n] Deny"),
            AgentState::Blocked
        );
        assert_eq!(
            detect("Cline is asking a question\n> One option\n(Tab) Next · Shift+Tab"),
            AgentState::Blocked
        );
    }
}
