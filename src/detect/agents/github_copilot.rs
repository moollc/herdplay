use super::super::AgentState;

pub(super) fn detect(content: &str) -> AgentState {
    let lower = content.to_lowercase();

    // Blocked
    if lower.contains("esc to cancel")
        && (lower.contains("enter to select")
            || lower.contains("enter to confirm")
            || lower.contains("enter to submit"))
    {
        return AgentState::Blocked;
    }

    // Working
    if is_waiting_for_background_agents(content)
        || lower.contains("esc to cancel")
        || lower.contains("esc cancel")
        || lower.contains("esc again to cancel")
    {
        return AgentState::Working;
    }

    AgentState::Idle
}

pub(super) fn is_waiting_for_background_agents(content: &str) -> bool {
    content
        .lines()
        .rev()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(6)
        .any(|line| {
            line.strip_prefix('◎')
                .and_then(|line| {
                    line.trim_start()
                        .strip_prefix("Waiting for background agents")
                })
                .is_some_and(|rest| {
                    rest.is_empty()
                        || rest.starts_with(char::is_whitespace)
                        || rest.starts_with('·')
                })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_background_wait_requires_the_status_control() {
        assert_eq!(
            detect("◎ Waiting for background agents · 2 remaining\n❯"),
            AgentState::Working
        );
        assert_eq!(
            detect("Waiting for background agents is a Copilot status"),
            AgentState::Idle
        );
    }
}
