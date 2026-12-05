use super::super::AgentState;

pub(super) fn detect(content: &str) -> AgentState {
    if has_visible_working(content) {
        return AgentState::Working;
    }
    AgentState::Idle
}

pub(super) fn has_visible_working(content: &str) -> bool {
    const SPINNER: &str = "⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏";
    content
        .lines()
        .rev()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(12)
        .any(|line| {
            static SGR: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
                regex::Regex::new(r"\x1b\[[0-9;:]*m").expect("static SGR regex is valid")
            });
            let plain = if line.contains('\x1b') {
                SGR.replace_all(line, "")
            } else {
                std::borrow::Cow::Borrowed(line)
            };
            let line = plain.trim();
            if line == "Working..." {
                return true;
            }
            let (border, status) = line
                .strip_prefix("── ")
                .map_or((false, line), |line| (true, line));
            let mut chars = status.chars();
            chars.next().is_some_and(|ch| SPINNER.contains(ch))
                && if border {
                    chars
                        .as_str()
                        .strip_prefix(" Working ")
                        .is_some_and(|rule| !rule.is_empty() && rule.chars().all(|ch| ch == '─'))
                } else {
                    chars.as_str() == " Working"
                }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pi_detects_compact_and_bordered_spinner_controls() {
        for screen in ["⠋ Working", "── ⠧ Working ─────", "Working..."] {
            assert_eq!(detect(screen), AgentState::Working, "{screen}");
        }
        assert_eq!(detect("The docs say Working...\n>"), AgentState::Idle);
    }
}
