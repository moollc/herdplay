use super::super::{has_confirmation_prompt, has_selection_prompt, AgentState};

const SPINNER_CHARS: &str = "·✱✲✳✴✵✶✷✸✹✺✻✼✽✾✿❀❁❂❃❇❈❉❊❋✢✣✤✥✦✧✨⊛⊕⊙◉◎◍⁂⁕※⍟☼★☆";

/// Claude Code detection. The most complex — it has a structured prompt box UI.
///
/// Screen layout:
/// ```text
///   (agent output / tool results)
///   ───────────────────────── (top border)
///   ❯ _                      (prompt line)
///   ───────────────────────── (bottom border)
/// ```
pub(super) fn detect(content: &str) -> AgentState {
    detect_with_confidence(content).0
}

/// True when `detect` fell back to `Idle` without positive evidence for it.
/// Claude repaints in bursts, so a poll can land on a frame that shows neither
/// the prompt box nor working chrome while the agent is mid-turn. Reporting
/// that guess as a real `Idle` is what fires "done" chimes during a turn — the
/// caller holds the previous state instead.
pub(super) fn is_ambiguous(content: &str) -> bool {
    detect_with_confidence(content).1
}

fn detect_with_confidence(content: &str) -> (AgentState, bool) {
    let lower = content.to_lowercase();

    // Search overlay covers the prompt box; it says nothing about the turn.
    if content.contains("⌕ Search…") {
        return (AgentState::Idle, true);
    }

    // ctrl+r toggle — the overlay hides live chrome, so Idle is only a default.
    if lower.contains("ctrl+r to toggle") {
        return (AgentState::Idle, true);
    }

    if has_visible_blocker(content) {
        return (AgentState::Blocked, false);
    }

    if has_working_chrome(content) {
        return (AgentState::Working, false);
    }

    if !has_prompt_box(content) && has_claude_blocked_prompt(content, &lower) {
        return (AgentState::Blocked, false);
    }

    if has_prompt_box(content) {
        return (AgentState::Idle, false);
    }

    // No prompt box, no working chrome, no blocker: a mid-repaint frame or a
    // full-screen takeover. Idle is a guess, not an observation.
    (AgentState::Idle, true)
}

pub(super) fn has_visible_blocker(content: &str) -> bool {
    if has_live_blocked_form(content) {
        return true;
    }
    if has_prompt_box(content) {
        return false;
    }
    let lower = content.to_lowercase();
    let permission_question = (lower.contains("do you want to proceed?")
        || lower.contains("would you like to proceed?")
        || lower.contains("do you want to make this edit")
        || lower.contains("do you want to create")
        || lower.contains("do you want to allow this connection?"))
        && (has_claude_yes_no_choice(content) || ends_with_permission_question(content))
        && !has_working_chrome_after_confirmation(content);
    permission_question
        || (!has_trailing_working_chrome(content) && super::super::has_live_yes_no_prompt(content))
}

fn ends_with_permission_question(content: &str) -> bool {
    content
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.eq_ignore_ascii_case("esc to cancel"))
        .is_some_and(|line| {
            let lower = line.to_ascii_lowercase();
            lower.ends_with("do you want to proceed?")
                || lower.ends_with("would you like to proceed?")
        })
}

fn has_working_chrome_after_confirmation(content: &str) -> bool {
    let lines: Vec<&str> = content.lines().collect();
    let Some(last_blocker_line) = lines.iter().rposition(|line| {
        let lower = line.to_ascii_lowercase();
        lower.contains("do you want to proceed?")
            || lower.contains("would you like to proceed?")
            || lower.contains("do you want to make this edit")
            || lower.contains("do you want to create")
            || lower.contains("do you want to allow this connection?")
            || lower.contains("esc to cancel")
    }) else {
        return false;
    };
    has_working_signal_in_slice(&lines[last_blocker_line + 1..])
}

fn has_trailing_working_chrome(content: &str) -> bool {
    let lines: Vec<&str> = content
        .lines()
        .rev()
        .filter(|line| !line.trim().is_empty())
        .take(4)
        .collect();
    let forward: Vec<&str> = lines.into_iter().rev().collect();
    has_working_signal_in_slice(&forward)
}

fn has_working_signal_in_slice(lines: &[&str]) -> bool {
    let text = lines.join("\n");
    let lower = text.to_ascii_lowercase();
    lower.contains("esc to interrupt")
        || lower.contains("ctrl+c to interrupt")
        || has_running_status_line(&text)
        || has_spinner_activity(&text)
}

pub(in crate::detect) fn has_working_chrome(content: &str) -> bool {
    let mut above = content_above_prompt_box(content);
    // A completed turn bounds the activity search. Older spinner/interrupt
    // rows can remain in the terminal tail; only activity after this footer
    // belongs to the current turn. Keep scanning the suffix so a new turn
    // still wins over a previous completion, including long-running turns.
    if has_empty_prompt_box(content) {
        let mut offset = 0;
        let mut completed_end = 0;
        for line in above.split_inclusive('\n') {
            offset += line.len();
            if is_completed_turn_line(line) {
                completed_end = offset;
            }
        }
        above = &above[completed_end..];
    }
    let above_lower = above.to_lowercase();
    above_lower.contains("esc to interrupt")
        || above_lower.contains("ctrl+c to interrupt")
        || has_running_status_line(above)
        || has_spinner_activity(above)
}

fn has_empty_prompt_box(content: &str) -> bool {
    let lines: Vec<&str> = content.lines().collect();
    let Some(top) = claude_prompt_box_top_border_index(&lines) else {
        return false;
    };
    let prompt: String = lines[top + 1..]
        .iter()
        .take_while(|line| !is_horizontal_rule(line))
        .map(|line| line.trim())
        .collect();
    prompt == "❯"
}

fn is_completed_turn_line(line: &str) -> bool {
    let mut chars = line.trim().chars();
    let Some(glyph) = chars.next() else {
        return false;
    };
    if !SPINNER_CHARS.contains(glyph) && glyph != '*' {
        return false;
    }
    let Some((summary, done)) = chars.as_str().split_once(" · done ") else {
        return false;
    };
    let Some((verb, duration)) = summary.trim().split_once(" for ") else {
        return false;
    };
    if verb.is_empty()
        || !verb.chars().all(char::is_alphabetic)
        || !duration.chars().next().is_some_and(|c| c.is_ascii_digit())
        || !duration
            .chars()
            .all(|c| c.is_ascii_digit() || " hms".contains(c))
    {
        return false;
    }
    let mut clock = done
        .split(" · ")
        .next()
        .unwrap_or_default()
        .split_whitespace();
    let Some((hour, minute)) = clock.next().and_then(|time| time.split_once(':')) else {
        return false;
    };
    hour.parse::<u8>().is_ok_and(|hour| hour < 24)
        && minute.len() == 2
        && minute.parse::<u8>().is_ok_and(|minute| minute < 60)
        && clock
            .next()
            .is_none_or(|period| period == "AM" || period == "PM")
        && clock.next().is_none()
}

pub(super) fn is_transcript_viewer(content: &str) -> bool {
    let bottom_lines = bottom_non_empty_lines(content, 3);
    let Some(last_line) = bottom_lines.last() else {
        return false;
    };
    let bottom_text = normalize_lines(&bottom_lines);

    bottom_text.contains("showing detailed transcript")
        && bottom_text.contains("ctrl+o to toggle")
        && (bottom_text.contains("ctrl+e to show all")
            || bottom_text.contains("ctrl+e to collapse"))
        && transcript_control_tail(last_line)
}

pub(super) fn has_prompt_box(content: &str) -> bool {
    let lines: Vec<&str> = content.lines().collect();
    let Some(top_border_index) = claude_prompt_box_top_border_index(&lines) else {
        return false;
    };

    lines[top_border_index + 1..]
        .iter()
        .take_while(|line| !is_horizontal_rule(line))
        .any(|line| line.trim_start().starts_with('❯'))
}

/// Claude uses the same generic Select and Dialog widgets for both
/// permission flows and ordinary slash/settings menus. Match only the
/// permission and interview prompts that actually need user input.
fn has_claude_blocked_prompt(content: &str, lower_content: &str) -> bool {
    has_confirmation_prompt(lower_content)
        || lower_content.contains("do you want to proceed?")
        || lower_content.contains("would you like to proceed?")
        || lower_content.contains("waiting for permission")
        || lower_content.contains("do you want to allow this connection?")
        || lower_content.contains("tab to amend")
        || lower_content.contains("ctrl+e to explain")
        || lower_content.contains("review your answers")
        || lower_content.contains("skip interview and plan immediately")
        || (has_selection_prompt(content) && has_claude_yes_no_choice(content))
        || super::super::has_live_yes_no_prompt(content)
}

fn has_live_blocked_form(content: &str) -> bool {
    if has_named_question_footer(content) {
        return true;
    }
    let lines = bottom_non_empty_lines(content, 16);
    let text = normalize_lines(&lines);
    if text.ends_with("esc to cancel") {
        let mcp_header = lines.iter().any(|line| {
            let line = line.trim().to_ascii_lowercase();
            line.starts_with("mcp server ") && line.ends_with(" requests your input")
        });
        let mcp_choice = lines.iter().any(|line| {
            let line = line.trim_start().trim_start_matches('❯').trim_start();
            ["Accept", "Decline"].iter().any(|choice| {
                line.strip_prefix(choice)
                    .is_some_and(|tail| tail.is_empty() || tail.starts_with(char::is_whitespace))
            })
        });
        if (mcp_header && mcp_choice) || text.contains("run a dynamic workflow?") {
            return true;
        }
    }

    content
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .is_some_and(|line| {
            let lower = line.to_ascii_lowercase();
            lower.starts_with("enter to select · ")
                && lower.ends_with(" · esc to cancel")
                && CLAUDE_FORM_NAVIGATION
                    .iter()
                    .any(|hint| lower.contains(hint))
        })
}

const CLAUDE_FORM_NAVIGATION: &[&str] = &[
    "tab/arrow keys to navigate",
    "arrow keys to navigate",
    "arrows to navigate",
    "↑/↓ to navigate",
    "↑↓ to navigate",
];

fn has_named_question_footer(content: &str) -> bool {
    let mut lines = content
        .lines()
        .rev()
        .map(str::trim_end)
        .skip_while(|line| line.is_empty())
        .peekable();

    // A current question can have a task panel below the title divider.
    let has_overflow = lines.next_if(|line| is_task_overflow(line)).is_some();
    let has_tasks = lines.next_if(|line| is_task_row(line)).is_some();
    if has_tasks {
        while lines.next_if(|line| is_task_row(line)).is_some() {}
        if !lines.next().is_some_and(is_task_summary) {
            return false;
        }
    } else if has_overflow {
        return false;
    }

    let mut lines = lines.skip_while(|line| line.is_empty());
    let Some(divider) = lines.next().map(str::trim_start) else {
        return false;
    };
    if !divider.starts_with("───")
        || divider
            .trim_matches(|ch: char| ch == '─' || ch.is_whitespace())
            .is_empty()
    {
        return false;
    }

    // The longest control row has twelve words, including the separators.
    // Join its visual rows to match the controls in their displayed order.
    let mut words = Vec::new();
    for line in lines {
        words.extend(line.split_whitespace().rev());
        if words.len() > 12 {
            return false;
        }
        if words
            .last()
            .is_some_and(|word| word.eq_ignore_ascii_case("enter"))
        {
            let footer = words
                .iter()
                .rev()
                .copied()
                .collect::<Vec<_>>()
                .join(" ")
                .to_ascii_lowercase();
            let Some(action) = footer
                .strip_prefix("enter to ")
                .and_then(|text| text.strip_suffix(" · esc to cancel"))
            else {
                return false;
            };
            return action == "confirm"
                || action
                    .strip_prefix("select · ")
                    .is_some_and(|hint| CLAUDE_FORM_NAVIGATION.contains(&hint));
        }
    }
    false
}

fn is_task_summary(line: &str) -> bool {
    static SUMMARY: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"^[ \t]+[0-9]+ tasks? [(][0-9]+ done, (?:[0-9]+ in progress, )?[0-9]+ open[)]$",
        )
        .expect("valid Claude task summary")
    });
    SUMMARY.is_match(line)
}

fn is_task_row(line: &str) -> bool {
    let label = line.trim_start();
    if label.len() == line.len() {
        return false;
    }
    label
        .split_once(char::is_whitespace)
        .is_some_and(|(marker, text)| matches!(marker, "◻" | "◼" | "✔") && !text.trim().is_empty())
}

fn is_task_overflow(line: &str) -> bool {
    let label = line.trim_start();
    label.len() != line.len()
        && label
            .strip_prefix("… +")
            .and_then(|text| text.strip_suffix(" pending"))
            .is_some_and(|count| {
                !count.is_empty() && count.bytes().all(|byte| byte.is_ascii_digit())
            })
}

fn has_running_status_line(content_above_prompt: &str) -> bool {
    let Some(line) = content_above_prompt
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
    else {
        return false;
    };

    // Only a line describing what the agent is doing *now* counts. Claude's
    // end-of-turn summary also mentions leftover background work
    // ("✻ Brewed for 6m 33s · 3 shells still running"), and a dev server the
    // agent started never exits — reading that as working pinned the pane to
    // "working" forever while it sat waiting for input.
    is_background_agent_wait_line(line)
}

fn is_background_agent_wait_line(line: &str) -> bool {
    let mut text = line.trim();
    if !text.starts_with("Waiting for ") && !text.starts_with("waiting for ") {
        let mut chars = text.chars();
        let Some(first) = chars.next() else {
            return false;
        };
        if first.is_alphanumeric() {
            return false;
        }
        text = chars.as_str().trim_start();
    }

    let lower = text.to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix("waiting for ") else {
        return false;
    };
    let Some((count, rest)) = rest.split_once(' ') else {
        return false;
    };
    if count.parse::<u32>().ok().is_none_or(|count| count == 0) {
        return false;
    }

    rest == "background agent to finish" || rest == "background agents to finish"
}

fn has_claude_yes_no_choice(content: &str) -> bool {
    content.lines().any(|line| {
        let trimmed = line
            .trim()
            .trim_start_matches('❯')
            .trim_start()
            .to_lowercase();
        let collapsed = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
        trimmed == "yes"
            || trimmed == "no"
            || trimmed.starts_with("1. yes")
            || trimmed.starts_with("2. no")
            || trimmed.starts_with("yes, and ")
            || trimmed.starts_with("no, and tell claude")
            || trimmed.starts_with("[y] yes")
            || trimmed.starts_with("[n] no")
            || matches!(
                collapsed.as_str(),
                "yes no" | "yes / no" | "yes/no" | "(yes / no)" | "[yes] [no]"
            )
    })
}

/// Claude Code spinner characters + activity label.
/// The verb changes frequently ("Processing…", "Pouncing…", etc.), so rely
/// on the spinner glyph + trailing ellipsis rather than specific wording.
/// Include Claude's narrow-pane middle-dot frame too.
pub(in crate::detect) fn has_spinner_activity(content: &str) -> bool {
    for line in content.lines() {
        let trimmed = line.trim();
        if is_ascii_star_spinner_frame(trimmed) {
            return true;
        }
        let mut chars = trimmed.chars();
        if let Some(first) = chars.next() {
            if SPINNER_CHARS.contains(first) {
                let rest: String = chars.collect();
                if rest.starts_with(' ')
                    && rest.contains('\u{2026}')
                    && rest.chars().any(|c| c.is_alphanumeric())
                {
                    return true;
                }
            }
        }
    }
    false
}

/// Off macOS, Claude's spinner swaps `✳` for a plain `*`, so one frame in
/// every sweep starts with a character Markdown bullets also use. Accept it
/// only in the spinner's own shape — a single verb, the ellipsis, then nothing
/// or the parenthesised timer — so a bullet in the transcript never reads as
/// a live turn.
fn is_ascii_star_spinner_frame(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("* ") else {
        return false;
    };
    let Some((verb, tail)) = rest.split_once('\u{2026}') else {
        return false;
    };
    !verb.is_empty()
        && verb.chars().all(char::is_alphabetic)
        && (tail.is_empty() || tail.starts_with(" ("))
}

/// Extract content above Claude's prompt box.
/// The prompt box is two ─── border lines with ❯ between them.
pub(in crate::detect) fn content_above_prompt_box(content: &str) -> &str {
    let lines: Vec<&str> = content.lines().collect();

    if let Some(i) = claude_prompt_box_top_border_index(&lines) {
        let byte_offset: usize = lines[..i].iter().map(|l| l.len() + 1).sum();
        return &content[..byte_offset.min(content.len())];
    }

    // No prompt box found, return all content
    content
}

fn claude_prompt_box_top_border_index(lines: &[&str]) -> Option<usize> {
    let mut border_count = 0;

    for i in (0..lines.len()).rev() {
        if is_horizontal_rule(lines[i]) {
            border_count += 1;
            if border_count == 2 {
                return Some(i);
            }
        }
    }

    None
}

fn is_horizontal_rule(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }

    let rule_chars = trimmed.chars().take_while(|&c| c == '─').count();
    if rule_chars == 0 {
        return false;
    }

    let rule_bytes = trimmed
        .char_indices()
        .nth(rule_chars)
        .map(|(index, _)| index)
        .unwrap_or(trimmed.len());
    let suffix = trimmed[rule_bytes..].trim_start();

    suffix.is_empty() || rule_chars >= 3
}

fn bottom_non_empty_lines(content: &str, max_lines: usize) -> Vec<&str> {
    let mut lines: Vec<&str> = content
        .lines()
        .rev()
        .filter(|line| !line.trim().is_empty())
        .take(max_lines)
        .collect();
    lines.reverse();
    lines
}

fn normalize_lines(lines: &[&str]) -> String {
    lines
        .iter()
        .flat_map(|line| line.split_whitespace())
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn transcript_control_tail(line: &str) -> bool {
    let lower = line.to_lowercase();
    lower.contains("ctrl+e")
        || lower.contains("show all")
        || lower.contains("collapse")
        || lower.contains("verbose")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_mcp_elicitation_and_workflow_dialogs_are_blocked() {
        for screen in [
            "MCP server “test” requests your input\n❯ Accept\nDecline\nEsc to cancel",
            "Run a dynamic workflow?\n❯ Run\nEsc to cancel",
        ] {
            assert_eq!(detect(screen), AgentState::Blocked, "{screen}");
            assert!(has_visible_blocker(screen), "{screen}");
        }
        let stale = "MCP server “test” requests your input\n❯ Accept\nEsc to cancel\n───\n❯\n───";
        assert!(!has_visible_blocker(stale));
    }

    fn prompt_box_below(content_above_prompt: &str) -> String {
        format!(
            "{content_above_prompt}\n────────────────────────────────\n❯ \n────────────────────────────────\n"
        )
    }

    #[test]
    fn completion_boundary_requires_a_summary_and_clock() {
        for line in [
            "✻ Brewed for 5m 9s · done 9:12 AM · 2 shells still running",
            "✻ Worked for 4s · done 21:12",
        ] {
            assert!(is_completed_turn_line(line), "{line}");
        }
        for line in [
            "The task is done 9:12 AM",
            "✻ Brewing… (5m 9s · done 9:12 AM)",
            "✻ Brewed for 5m 9s · done soon",
            "✻ Brewed for 5m 9s · done 9:99 AM",
            "✻ Brewed for 5m 9s · done 29:12 AM",
            "✻ Brewed for 5m 9s · done 9:12 AM then resumed",
        ] {
            assert!(!is_completed_turn_line(line), "{line}");
        }
    }

    #[test]
    fn completion_boundary_needs_an_empty_live_prompt() {
        let done = include_str!("../fixtures/claude-done-shells.txt");
        for screen in [
            done.replace("❯", "❯ queued input"),
            done.split('─').next().expect("summary").to_owned(),
        ] {
            let screen = format!("✻ Brewing… (esc to interrupt)\n{screen}");
            assert!(has_working_chrome(&screen));
        }
    }

    #[test]
    fn finished_turn_leaving_shells_running_is_idle() {
        // Claude's end-of-turn summary reports leftover background shells, and
        // the dev servers an agent starts never exit — so reading that line as
        // working pinned the pane to "working" for as long as the servers ran,
        // while it sat there waiting for input. Shape taken from a real pane.
        let content = format!(
            "{}   Opus 5  high  ⎇ shared-navigation\n  ⏵⏵ auto mode on · 3 shells · ← for agents\n",
            prompt_box_below(
                "● The preview is serving the real blog.\n\n  Nothing is pushed.\n\n✻ Brewed for 6m 33s · 3 shells still running",
            )
        );

        assert_eq!(detect(&content), AgentState::Idle);
        assert!(!has_working_chrome(&content));
        assert!(!is_ambiguous(&content), "the prompt box is the evidence");
    }

    #[test]
    fn shell_still_running_while_the_turn_runs_is_working() {
        // The live footer is what says the turn is in flight, background
        // shells or not.
        let content = prompt_box_below("✻ Brewing… (esc to interrupt) · 1 shell still running");

        assert_eq!(detect(&content), AgentState::Working);
        assert!(has_working_chrome(&content));
    }

    #[test]
    fn finished_turn_leaving_local_agents_running_is_idle() {
        let content = prompt_box_below(
            "● Hey. What do you want to work on?\n\n✻ Worked for 4s · 2 local agents still running",
        );

        assert_eq!(detect(&content), AgentState::Idle);
        assert!(!has_working_chrome(&content));
    }

    #[test]
    fn waiting_on_background_agents_is_still_working() {
        // Unlike the summary line, this one is the live footer: the turn is
        // parked until those agents come back.
        let content = prompt_box_below("Waiting for 2 background agents to finish");

        assert_eq!(detect(&content), AgentState::Working);
        assert!(has_working_chrome(&content));
    }

    #[test]
    fn lower_agent_picker_shell_count_is_not_working_chrome() {
        let content = prompt_box_below("  ~/P/herdr ⎇ master ▱▱▱▱▱ 0%\n  1 shell · ← for agents");

        assert_eq!(detect(&content), AgentState::Idle);
        assert!(!has_working_chrome(&content));
    }

    #[test]
    fn frame_without_prompt_box_or_working_chrome_is_ambiguous() {
        // Mid-repaint: the prompt box has been erased and not yet redrawn.
        let content = "● Reading src/pane.rs\n  Read 3207 lines\n";

        assert_eq!(detect(content), AgentState::Idle);
        assert!(is_ambiguous(content));
    }

    #[test]
    fn visible_prompt_box_is_an_unambiguous_idle() {
        let content = prompt_box_below("● Done.");

        assert_eq!(detect(&content), AgentState::Idle);
        assert!(!is_ambiguous(&content));
    }

    #[test]
    fn working_chrome_is_never_ambiguous() {
        let content = prompt_box_below("✻ Pouncing… (esc to interrupt)");

        assert_eq!(detect(&content), AgentState::Working);
        assert!(!is_ambiguous(&content));
    }

    #[test]
    fn search_and_history_overlays_are_ambiguous() {
        assert!(is_ambiguous("⌕ Search…"));
        assert!(is_ambiguous("bck-i-search: cargo\nctrl+r to toggle"));
    }

    #[test]
    fn ascii_star_spinner_frame_is_working() {
        // Linux frame of Claude's spinner. Missing it read one frame per sweep
        // as a finished turn. Shape taken from a real pane.
        let content = prompt_box_below("* Jiving… (40s · ↓ 2.6k tokens)");

        assert_eq!(detect(&content), AgentState::Working);
        assert!(!is_ambiguous(&content));
        assert!(has_working_chrome(&prompt_box_below("* Jiving…")));
    }

    #[test]
    fn markdown_star_bullet_with_ellipsis_is_not_working() {
        let content = prompt_box_below("* Then it waits… (see below)\n* Loading the config… maybe");

        assert_eq!(detect(&content), AgentState::Idle);
        assert!(!has_working_chrome(&content));
    }

    #[test]
    fn stale_shell_running_line_above_newer_output_is_not_working_chrome() {
        let content = prompt_box_below(
            "● Started. I'll tell you when it finishes.\n\n✻ Crunched for 7s · 1 shell still running\n\n● hi",
        );

        assert_eq!(detect(&content), AgentState::Idle);
        assert!(!has_working_chrome(&content));
    }

    const QUESTION: &str = "  Choose a review mode\n  ❯ 1. Quick review\n    2. Full review\n\n";
    const SELECT: &str = "  Enter to select · Tab/Arrow keys to navigate · Esc to cancel";
    const DIVIDER: &str = "  ────────── integration review ──────────";
    const TASKS: &str = "\n\n  3 tasks (1 done, 1 in progress, 1 open)\n  ◼ Check current input\n  ◻ Check remaining input\n  ✔ Prepare test\n  … +2 pending";

    #[test]
    fn claude_named_question_footer_accepts_only_live_bottom_controls() {
        let wrapped = "  Enter to select · ↑/↓\n  to navigate · Esc to\n  cancel";
        let confirm = "  Enter to confirm · Esc to cancel";
        let live = format!("{QUESTION}{SELECT}\n{DIVIDER}{TASKS}");
        for screen in [
            live.clone(),
            format!("{QUESTION}{wrapped}\n{DIVIDER}\n\n"),
            format!("{QUESTION}{confirm}\n{DIVIDER}"),
            format!("{QUESTION}{SELECT}"),
        ] {
            assert_eq!(detect(&screen), AgentState::Blocked, "{screen}");
            assert!(has_visible_blocker(&screen), "{screen}");
        }

        let idle_prompt = "─────────────\n❯ \n─────────────";
        let quoted = format!("> {SELECT}\n> {DIVIDER}");
        let newer_work = format!("{live}\n✻ Checking…\n{idle_prompt}\n  esc to interrupt");
        assert_eq!(detect(&newer_work), AgentState::Working);
        assert!(!has_visible_blocker(&newer_work));
        for screen in [
            quoted,
            format!("`{SELECT}`\n{DIVIDER}"),
            format!("{live}\n{idle_prompt}"),
            format!("{QUESTION}{SELECT}\n{DIVIDER}\n  … +2 pending"),
            format!("{QUESTION}{SELECT}\n{DIVIDER}\n  3 tasks (1 done, 2 open)"),
            format!("{QUESTION}{SELECT}\n{DIVIDER}\n  ✔ Prepare test"),
            format!("{QUESTION}{SELECT}\n{DIVIDER}{TASKS}\n  unrelated output"),
            format!("{QUESTION}  Enter to select · Esc to cancel\n{DIVIDER}"),
        ] {
            assert_eq!(detect(&screen), AgentState::Idle, "{screen}");
            assert!(!has_visible_blocker(&screen), "{screen}");
        }
    }

    #[test]
    fn claude_yes_no_and_edit_approval_prompts_are_visible_blockers() {
        for screen in [
            "Edit file src/main.rs\nDo you want to proceed?\n❯ 1. Yes\n  2. Yes, allow all edits during this session\n  3. No\nEsc to cancel",
            "✻ Editing… (esc to interrupt)\n\nDo you want to proceed?\n❯ 1. Yes\n  2. No",
            "Do you want to proceed?\nYes / No",
            "Allow execution of ls? (y/n)",
            "Continue? [y/N]",
            "Overwrite existing file? [Y/n]",
            "Proceed? (y/n)",
            "Confirm tool call?\nYes / No",
        ] {
            assert_eq!(detect(screen), AgentState::Blocked, "{screen}");
            assert!(has_visible_blocker(screen), "{screen}");
        }

        let prompt_box = "────────────────\n❯ \n────────────────";
        for non_blocked in [
            format!("Allow execution? (y/n)\n{prompt_box}"),
            format!("The docs mention [y/N] and Yes / No options.\n{prompt_box}"),
            "The docs mention [y/N] prompts.".to_string(),
            "The form has Yes / No radio buttons.".to_string(),
        ] {
            assert_ne!(detect(&non_blocked), AgentState::Blocked, "{non_blocked}");
            assert!(!has_visible_blocker(&non_blocked), "{non_blocked}");
        }
    }
}
