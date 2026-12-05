//! Durable question and answer capture for prompts sent to agent panes.
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_ITEMS: usize = 100;

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum QaStatus {
    Pending,
    Answered,
    Read,
    Dismissed,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct QaItem {
    pub id: u64,
    pub pane_id: crate::layout::PaneId,
    pub pane_name: String,
    pub timestamp: u64,
    pub title: String,
    pub question: String,
    #[serde(default)]
    pub answer: Option<String>,
    pub status: QaStatus,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
pub(crate) struct QaLog {
    pub items: Vec<QaItem>,
}

impl QaLog {
    pub(crate) fn load(path: &Path) -> Self {
        let Ok(bytes) = fs::read(path) else {
            return Self::default();
        };
        serde_json::from_slice::<Self>(&bytes)
            .map(|mut log| {
                log.trim();
                log
            })
            .unwrap_or_default()
    }

    pub(crate) fn state_path() -> PathBuf {
        crate::config::state_dir().join("qa.json")
    }

    pub(crate) fn load_default() -> Self {
        Self::load(&Self::state_path())
    }

    pub(crate) fn persist_default(&self) {
        if let Err(error) = self.persist(&Self::state_path()) {
            tracing::warn!(%error, "could not persist Q&A log");
        }
    }

    pub(crate) fn persist(&self, path: &Path) -> std::io::Result<()> {
        let Some(parent) = path.parent() else {
            return Err(std::io::Error::other("Q&A path has no parent directory"));
        };
        fs::create_dir_all(parent)?;
        let temp = path.with_extension(format!("json.{}.tmp", std::process::id()));
        let result = (|| {
            let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
            let mut file = fs::File::create(&temp)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            fs::rename(&temp, path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    }

    pub(crate) fn record_prompt(
        &mut self,
        pane_id: crate::layout::PaneId,
        pane_name: &str,
        prompt: &str,
        timestamp: u64,
    ) -> Option<u64> {
        let question = extract_question(prompt)?;
        let full_prompt = prompt.trim();
        if let Some(existing) = self.items.iter().rev().find(|item| {
            item.pane_id == pane_id
                && item.status == QaStatus::Pending
                && item.question == full_prompt
        }) {
            return Some(existing.id);
        }
        let id = self
            .items
            .iter()
            .map(|item| item.id)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        self.items.push(QaItem {
            id,
            pane_id,
            pane_name: pane_name.to_string(),
            timestamp,
            title: short_title(&question, 60),
            question: full_prompt.to_string(),
            answer: None,
            status: QaStatus::Pending,
        });
        self.trim();
        Some(id)
    }

    pub(crate) fn complete_pane(&mut self, pane_id: crate::layout::PaneId, reply: &str) -> bool {
        let Some(item) = self
            .items
            .iter_mut()
            .rev()
            .find(|item| item.pane_id == pane_id && item.status == QaStatus::Pending)
        else {
            return false;
        };
        item.answer = Some(extract_answer(reply));
        item.status = QaStatus::Answered;
        true
    }

    pub(crate) fn mark_read(&mut self, id: u64) -> bool {
        let Some(item) = self.items.iter_mut().find(|item| item.id == id) else {
            return false;
        };
        if item.status != QaStatus::Answered {
            return false;
        }
        item.status = QaStatus::Read;
        true
    }

    pub(crate) fn ordered(&self) -> Vec<&QaItem> {
        let mut items: Vec<_> = self.items.iter().collect();
        items.sort_by_key(|item| {
            let group = match item.status {
                QaStatus::Answered => 0,
                QaStatus::Pending => 1,
                QaStatus::Read | QaStatus::Dismissed => 2,
            };
            (group, std::cmp::Reverse(item.timestamp))
        });
        items
    }

    fn trim(&mut self) {
        while self.items.len() > MAX_ITEMS {
            let drop_index = self
                .items
                .iter()
                .position(|item| matches!(item.status, QaStatus::Read | QaStatus::Dismissed))
                .unwrap_or(0);
            self.items.remove(drop_index);
        }
    }
}

fn question_sentence(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((start, end)) = sentence_ranges(trimmed).into_iter().find(|(start, end)| {
        trimmed[*start..*end].contains('?') || starts_question_word(trimmed[*start..*end].trim())
    }) {
        return Some(trimmed[start..end].trim().to_string());
    }
    None
}

fn sentence_ranges(text: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut start = 0;
    for (index, ch) in text.char_indices() {
        if matches!(ch, '.' | '?' | '!' | '\n') {
            let end = index + ch.len_utf8();
            if !text[start..end].trim().is_empty() {
                ranges.push((start, end));
            }
            start = end;
        }
    }
    if start < text.len() && !text[start..].trim().is_empty() {
        ranges.push((start, text.len()));
    }
    ranges
}

fn starts_question_word(sentence: &str) -> bool {
    let first = sentence
        .trim_start_matches(|ch: char| !ch.is_alphanumeric())
        .split(|ch: char| !ch.is_alphanumeric() && ch != '\'')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        first.as_str(),
        "what"
            | "why"
            | "how"
            | "where"
            | "when"
            | "which"
            | "can"
            | "does"
            | "is"
            | "are"
            | "should"
    )
}

pub(crate) fn extract_question(prompt: &str) -> Option<String> {
    question_sentence(prompt)
}

pub(crate) fn short_title(question: &str, max_chars: usize) -> String {
    let clean = question.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = clean.chars().count();
    if count <= max_chars {
        return clean;
    }
    if max_chars <= 1 {
        return "…".chars().take(max_chars).collect();
    }
    let mut title: String = clean.chars().take(max_chars - 1).collect();
    if let Some((index, _)) = title
        .char_indices()
        .rev()
        .find(|(_, ch)| ch.is_whitespace())
    {
        title.truncate(index);
    }
    format!("{}…", title.trim_end())
}

pub(crate) fn extract_answer(reply: &str) -> String {
    let lines: Vec<&str> = reply.lines().collect();
    for (index, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        let Some(marker) = lower.find("answer:") else {
            continue;
        };
        let mut answer = Vec::new();
        let first = trimmed[marker + "answer:".len()..].trim();
        if !first.is_empty() {
            answer.push(first);
        }
        for next in lines.iter().skip(index + 1) {
            let next = next.trim();
            if next.is_empty() || next.starts_with('#') {
                break;
            }
            answer.push(next);
        }
        let extracted = answer.join("\n").trim().to_string();
        if !extracted.is_empty() {
            return extracted;
        }
    }
    reply.trim().to_string()
}

pub(crate) fn age(timestamp: u64, now: u64) -> String {
    let seconds = now.saturating_sub(timestamp);
    if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3_600 {
        format!("{}m", seconds / 60)
    } else if seconds < 86_400 {
        format!("{}h", seconds / 3_600)
    } else {
        format!("{}d", seconds / 86_400)
    }
}

pub(crate) fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn detects_question_marks_and_sentence_leads_but_skips_commands() {
        let cases = [
            ("What is this?", true),
            ("Please inspect. Why is this failing?", true),
            ("Fix tests. Can you explain the failure", true),
            ("The answer is 42?", true),
            ("IS the config loaded", true),
            ("Are these safe?", true),
            ("When does it run?", true),
            ("Which file changed", true),
            ("Does this work", true),
            ("How should this behave?", true),
            ("Where is the log", true),
            ("Should I run cargo test", true),
            ("Please fix the lint and add tests.", false),
            ("the word what appears in a command", false),
        ];
        for (input, expected) in cases {
            assert_eq!(extract_question(input).is_some(), expected, "{input}");
        }
    }

    #[test]
    fn question_title_prefers_question_sentence_and_shortens_cleanly() {
        let question =
            extract_question("Run tests. What changed in this very long message?").unwrap();
        assert_eq!(question, "What changed in this very long message?");
        let title = short_title(
            "How does the extremely-long-word-with-many-characters work here?",
            24,
        );
        assert!(title.chars().count() <= 24);
        assert!(title.ends_with('…'));
        assert!(!title[..title.len() - '…'.len_utf8()].ends_with(' '));
    }

    #[test]
    fn answer_extractor_handles_labels_blocks_variants_and_fallback() {
        let cases = [
            ("Answer: yes\nextra", "yes\nextra"),
            ("ANSWER: done", "done"),
            (
                "answer:\nfirst line\nsecond line\n\nmore",
                "first line\nsecond line",
            ),
            ("Answer: result\n## Notes\nignore", "result"),
            ("preamble\nAnSwEr: concise\nbody", "concise\nbody"),
            ("  whole reply\n", "whole reply"),
            ("Answer:  trimmed \n", "trimmed"),
        ];
        for (input, expected) in cases {
            assert_eq!(extract_answer(input), expected);
        }
    }

    fn item(id: u64, status: QaStatus, timestamp: u64) -> QaItem {
        QaItem {
            id,
            pane_id: crate::layout::PaneId::from_raw(1),
            pane_name: "Agent".into(),
            timestamp,
            title: format!("Q{id}"),
            question: "What?".into(),
            answer: None,
            status,
        }
    }

    #[test]
    fn ordering_floats_unread_then_pending_then_read_and_newest_first() {
        let log = QaLog {
            items: vec![
                item(1, QaStatus::Pending, 50),
                item(2, QaStatus::Answered, 10),
                item(3, QaStatus::Read, 99),
                item(4, QaStatus::Answered, 20),
            ],
        };
        assert_eq!(
            log.ordered().iter().map(|item| item.id).collect::<Vec<_>>(),
            [4, 2, 1, 3]
        );
    }

    #[test]
    fn rolling_cap_discards_old_read_items_first() {
        let mut log = QaLog {
            items: (0..MAX_ITEMS as u64)
                .map(|id| {
                    item(
                        id,
                        if id == 0 {
                            QaStatus::Pending
                        } else {
                            QaStatus::Read
                        },
                        id,
                    )
                })
                .collect(),
        };
        log.items.push(item(101, QaStatus::Pending, 101));
        log.trim();
        assert_eq!(log.items.len(), MAX_ITEMS);
        assert!(log.items.iter().any(|item| item.id == 0));
        assert!(!log.items.iter().any(|item| item.id == 1));
    }

    #[test]
    fn persistence_round_trips_and_corrupt_file_is_empty() {
        let dir = std::env::temp_dir().join(format!("herdr-qa-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("qa.json");
        let mut log = QaLog::default();
        log.items.push(item(1, QaStatus::Answered, 5));
        log.persist(&path).unwrap();
        assert_eq!(QaLog::load(&path), log);
        fs::write(&path, "not json").unwrap();
        assert_eq!(QaLog::load(&path), QaLog::default());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn prompt_completion_and_read_transition_are_deduplicated_by_pending_item() {
        let mut log = QaLog::default();
        let pane_id = crate::layout::PaneId::from_raw(2);
        assert!(log
            .record_prompt(pane_id, "Sonnet", "Check this. Why?", 10)
            .is_some());
        assert!(log
            .record_prompt(pane_id, "Sonnet", "Check this. Why?", 10)
            .is_some());
        assert_eq!(log.items.len(), 1);
        assert!(log.complete_pane(pane_id, "Answer: done"));
        assert!(!log.complete_pane(pane_id, "later noise"));
        let id = log.items[0].id;
        assert!(log.mark_read(id));
        assert_eq!(log.items[0].status, QaStatus::Read);
    }
}
