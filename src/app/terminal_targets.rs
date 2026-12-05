use super::{api_helpers::pane_agent_status, App, AppState};

// Staged for #00f: the agent CLI will use this resolver once #00e provides terminal ids.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TerminalTarget {
    pub ws_idx: usize,
    pub tab_idx: usize,
    pub pane_id: crate::layout::PaneId,
    pub terminal_id: String,
}

// Staged for #00f: ambiguity details are produced before the agent facade consumes them.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TerminalTargetCandidate {
    pub terminal_id: String,
    pub pane_id: String,
    pub workspace_id: String,
    pub tab_id: String,
    pub cwd: Option<String>,
    pub agent_status: crate::api::schema::AgentStatus,
}

// Staged for #00f: target errors are specified now and surfaced by agent commands next.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TerminalTargetError {
    NotFound {
        target: String,
    },
    Ambiguous {
        target: String,
        candidates: Vec<TerminalTargetCandidate>,
    },
}

impl App {
    // Staged for #00f: current pane APIs stay pane-targeted while agent APIs will call this.
    #[allow(dead_code)]
    pub(crate) fn resolve_terminal_target(
        &self,
        target: &str,
    ) -> Result<TerminalTarget, TerminalTargetError> {
        let matches = self.state.terminal_target_matches(target);
        match matches.as_slice() {
            [] => Err(TerminalTargetError::NotFound {
                target: target.to_string(),
            }),
            [resolved] => Ok(resolved.clone()),
            _ => Err(TerminalTargetError::Ambiguous {
                target: target.to_string(),
                candidates: matches
                    .into_iter()
                    .filter_map(|candidate| {
                        self.terminal_target_candidate(candidate.ws_idx, candidate.pane_id)
                    })
                    .collect(),
            }),
        }
    }

    // Staged for #00f with resolve_terminal_target.
    #[allow(dead_code)]
    fn terminal_target_candidate(
        &self,
        ws_idx: usize,
        pane_id: crate::layout::PaneId,
    ) -> Option<TerminalTargetCandidate> {
        if let Some(info) = self
            .state
            .detached_agents
            .iter()
            .find(|item| item.pane_id == pane_id)
            .and_then(|item| self.detached_agent_info(item))
        {
            return Some(TerminalTargetCandidate {
                terminal_id: info.terminal_id,
                pane_id: info.pane_id,
                workspace_id: info.workspace_id,
                tab_id: info.tab_id,
                cwd: info.cwd,
                agent_status: info.agent_status,
            });
        }
        let ws = self.state.workspaces.get(ws_idx)?;
        let tab_idx = ws.find_tab_index_for_pane(pane_id)?;
        let pane = ws.pane_state(pane_id)?;
        let terminal = self.state.terminals.get(&pane.attached_terminal_id)?;
        Some(TerminalTargetCandidate {
            terminal_id: terminal.id.to_string(),
            pane_id: self.public_pane_id(ws_idx, pane_id)?,
            workspace_id: self.public_workspace_id(ws_idx),
            tab_id: self.public_tab_id(ws_idx, tab_idx)?,
            cwd: ws.tabs[tab_idx]
                .cwd_for_pane(pane_id, &self.state.terminals, &self.terminal_runtimes)
                .map(|cwd| cwd.display().to_string()),
            agent_status: pane_agent_status(terminal.state, pane.seen),
        })
    }
}

impl AppState {
    /// Match by stable terminal ID, pane address or name, in that order.
    pub(crate) fn terminal_target_matches(&self, target: &str) -> Vec<TerminalTarget> {
        let targets = self.terminal_targets();
        let terminal_matches: Vec<_> = targets
            .iter()
            .filter(|candidate| candidate.terminal_id == target)
            .cloned()
            .collect();
        if !terminal_matches.is_empty() {
            return terminal_matches;
        }

        if let Some(pane_id) = self.parse_reporting_pane_id(target) {
            if let Some(resolved) = targets.iter().find(|item| item.pane_id == pane_id) {
                return vec![resolved.clone()];
            }
        }

        let assigned = crate::pane_names::assigned_names(&self.terminals);
        targets
            .into_iter()
            .filter(|candidate| {
                self.terminal_state_for_pane(candidate.pane_id)
                    .is_some_and(|terminal| {
                        terminal.agent_name.as_deref() == Some(target)
                            || terminal.effective_agent_label() == Some(target)
                            || terminal.manual_label.as_deref() == Some(target)
                            || terminal.effective_presentation().title.as_deref() == Some(target)
                            || assigned
                                .get(&terminal.id)
                                .is_some_and(|name| name.eq_ignore_ascii_case(target))
                    })
            })
            .collect()
    }

    fn terminal_targets(&self) -> Vec<TerminalTarget> {
        let mut targets: Vec<TerminalTarget> = self
            .workspaces
            .iter()
            .enumerate()
            .flat_map(|(ws_idx, ws)| {
                ws.tabs.iter().enumerate().flat_map(move |(tab_idx, tab)| {
                    tab.layout
                        .pane_ids()
                        .into_iter()
                        .filter_map(move |pane_id| {
                            tab.terminal_id(pane_id).map(|terminal_id| TerminalTarget {
                                ws_idx,
                                tab_idx,
                                pane_id,
                                terminal_id: terminal_id.to_string(),
                            })
                        })
                })
            })
            .collect();
        let ws_idx = self.active.unwrap_or(0);
        for detached in &self.detached_agents {
            targets.push(TerminalTarget {
                ws_idx,
                tab_idx: 0,
                pane_id: detached.pane_id,
                terminal_id: detached.pane.attached_terminal_id.to_string(),
            });
        }
        targets
    }
}
