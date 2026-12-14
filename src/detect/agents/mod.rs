pub(super) mod amp;
pub(super) mod antigravity;
pub(super) mod claude_code;
pub(super) mod cline;
pub(super) mod codex;
pub(super) mod cursor;
pub(super) mod droid;
pub(super) mod gemini;
pub(super) mod github_copilot;
pub(super) mod grok;
pub(super) mod hermes;
pub(super) mod kilo;
pub(super) mod kimi;
pub(super) mod kiro;
pub(super) mod opencode;
pub(super) mod pi;
pub(super) mod qodercli;

use super::{Agent, AgentDetection, AgentState};

pub(super) fn detect(agent: Agent, screen_content: &str) -> AgentDetection {
    let mut state = match agent {
        Agent::Pi => pi::detect(screen_content),
        Agent::Claude => claude_code::detect(screen_content),
        Agent::Codex => codex::detect(screen_content),
        Agent::Gemini => gemini::detect(screen_content),
        Agent::Cursor => cursor::detect(screen_content),
        Agent::Antigravity => antigravity::detect(screen_content),
        Agent::Cline => cline::detect(screen_content),
        Agent::OpenCode => opencode::detect(screen_content),
        Agent::GithubCopilot => github_copilot::detect(screen_content),
        Agent::Kimi => kimi::detect(screen_content),
        Agent::Kiro => kiro::detect(screen_content),
        Agent::Droid => droid::detect(screen_content),
        Agent::Amp => amp::detect(screen_content),
        Agent::Grok => grok::detect(screen_content),
        Agent::Hermes => hermes::detect(screen_content),
        Agent::Kilo => kilo::detect(screen_content),
        Agent::Qodercli => qodercli::detect(screen_content),
    };

    let skip_state_update = should_skip_state_update(agent, screen_content);
    if skip_state_update {
        return AgentDetection {
            state,
            skip_state_update: true,
            ambiguous: false,
            visible_blocker: false,
            visible_idle: false,
            visible_working: false,
        };
    }

    let stopped = super::stopped_error_reason(Some(agent), screen_content).is_some();
    if stopped
        || (state != AgentState::Blocked
            && !matches!(
                agent,
                Agent::Kimi | Agent::Claude | Agent::Codex | Agent::Antigravity | Agent::Gemini
            )
            && !has_visible_idle(agent, screen_content, state)
            && !ends_with_idle_prompt_or_override(agent, screen_content)
            && super::has_live_yes_no_prompt(screen_content))
    {
        state = AgentState::Blocked;
    }
    AgentDetection {
        state,
        skip_state_update: false,
        ambiguous: !stopped && is_ambiguous(agent, screen_content),
        visible_blocker: stopped || has_visible_blocker(agent, screen_content, state),
        visible_idle: has_visible_idle(agent, screen_content, state),
        visible_working: has_visible_working(agent, screen_content, state),
    }
}

fn ends_with_idle_prompt_or_override(agent: Agent, content: &str) -> bool {
    let last = content
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty());
    if last.is_some_and(|line| matches!(line, ">" | "›" | "❯")) {
        return true;
    }
    if agent == Agent::Qodercli {
        let lower = content.to_ascii_lowercase();
        if lower.contains("press ctrl+c again to exit")
            || lower.contains("press ctrl+d again to exit")
            || lower.contains("press esc again to rewind")
        {
            return true;
        }
    }
    false
}

/// Ambiguity is opt-in per agent, like the `visible_*` flags: a detector must
/// be able to tell "I saw an idle prompt" apart from "I saw nothing I know".
fn is_ambiguous(agent: Agent, content: &str) -> bool {
    match agent {
        Agent::Claude => claude_code::is_ambiguous(content),
        Agent::Grok => grok::is_ambiguous(content),
        _ => false,
    }
}

pub(super) fn should_skip_state_update(agent: Agent, content: &str) -> bool {
    match agent {
        Agent::Claude => claude_code::is_transcript_viewer(content),
        Agent::Codex => codex::is_transcript_viewer(content),
        _ => false,
    }
}

fn has_visible_blocker(agent: Agent, content: &str, state: AgentState) -> bool {
    if state != AgentState::Blocked {
        return false;
    }

    match agent {
        // Strong visible blockers are opt-in because this flag can override
        // hook authority. Plain blocked heuristics remain valid fallback state,
        // but they must not become hook overrides unless the current UI chrome
        // is known to be structural and live.
        Agent::Claude => claude_code::has_visible_blocker(content),
        Agent::Codex => codex::has_visible_blocker(content),
        Agent::Kimi => kimi::has_visible_blocker(content),
        Agent::Antigravity => antigravity::has_visible_blocker(content),
        Agent::Kiro => kiro::has_visible_blocker(content) || super::has_live_yes_no_prompt(content),
        Agent::Gemini => false,
        _ => super::has_live_yes_no_prompt(content),
    }
}

fn has_visible_idle(agent: Agent, content: &str, state: AgentState) -> bool {
    if state != AgentState::Idle {
        return false;
    }

    match agent {
        Agent::Claude => claude_code::has_prompt_box(content),
        Agent::Codex => codex::has_prompt(content),
        Agent::Kimi => kimi::has_prompt_box(content),
        Agent::Grok => grok::has_visible_idle(content),
        Agent::Antigravity => antigravity::has_visible_idle(content),
        Agent::Kiro => kiro::has_visible_idle(content),
        _ => false,
    }
}

fn has_visible_working(agent: Agent, content: &str, state: AgentState) -> bool {
    if state != AgentState::Working {
        return false;
    }

    match agent {
        Agent::Claude => claude_code::has_working_chrome(content),
        Agent::Codex => codex::has_visible_working(content),
        Agent::Kimi => kimi::has_visible_working(content),
        Agent::Grok => grok::has_visible_working(content),
        Agent::Antigravity => antigravity::has_visible_working(content),
        Agent::Pi => pi::has_visible_working(content),
        Agent::Kiro => kiro::has_visible_working(content),
        Agent::GithubCopilot => github_copilot::is_waiting_for_background_agents(content),
        _ => false,
    }
}
