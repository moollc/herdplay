use super::super::AgentState;

pub(super) fn detect(content: &str) -> AgentState {
    if has_visible_blocker(content) {
        AgentState::Blocked
    } else if has_visible_working(content) {
        AgentState::Working
    } else {
        AgentState::Idle
    }
}

pub(super) fn has_visible_blocker(content: &str) -> bool {
    let lines = recent_lines(content);
    let dialog = lines.clone().take(2).any(|line| {
        let line = line.to_ascii_lowercase();
        line.contains("navigate") && (line.contains("tab amend") || line.contains("esc skip"))
    });
    let trust = lines
        .take(8)
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    let lower = content.to_ascii_lowercase();
    let generic_yes_no = !has_visible_idle(content)
        && !recent_lines(content)
            .next()
            .is_some_and(|line| matches!(line, ">" | "›" | "❯"))
        && super::super::has_live_yes_no_prompt(content);
    dialog
        || (trust.contains("do you trust the contents of this project?")
            && trust.contains("yes, i trust this folder")
            && trust.contains("enter confirm"))
        || (lower.contains("requesting permission for:")
            && (lower.contains("do you want to proceed?")
                || (lower.contains("tab amend") && lower.contains("edit command"))))
        || generic_yes_no
}

pub(super) fn has_visible_working(content: &str) -> bool {
    let mut lines = recent_lines(content);
    let Some(last) = lines.next() else {
        return false;
    };
    if last.to_ascii_lowercase().starts_with("esc to cancel")
        && lines
            .clone()
            .next()
            .is_some_and(|line| line.starts_with("───") && line.chars().all(|ch| ch == '─'))
    {
        return true;
    }
    // A shortcut footer is the idle composer, even if a background task
    // count or a prior turn's status is still on screen.
    if last.to_ascii_lowercase().starts_with("? for shortcuts") {
        return false;
    }
    recent_lines(content).take(12).any(|line| {
        let mut chars = line.chars();
        chars
            .next()
            .is_some_and(|ch| ('\u{2801}'..='\u{28ff}').contains(&ch))
            && chars.as_str().starts_with(char::is_whitespace)
            && !chars.as_str().trim().is_empty()
    })
}

pub(super) fn has_visible_idle(content: &str) -> bool {
    recent_lines(content)
        .next()
        .is_some_and(|line| line.to_ascii_lowercase().starts_with("? for shortcuts"))
}

fn recent_lines(content: &str) -> impl Iterator<Item = &str> + Clone {
    content
        .lines()
        .rev()
        .map(str::trim)
        .filter(|line| !line.is_empty())
}
