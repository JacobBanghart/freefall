//! The phone's memory: the user's recent requests, how each ended, and a
//! question Freefall asked that's still open. It lives in the app's data
//! folder (it survives an update), and goes to the brain at every connect as
//! `memory.set`, as the Mac app's memory does. With memory set, the brain
//! also keeps its own follow-up context ("yes" after "Should I…?").

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

pub const MAX_TASKS: usize = 12;
pub const MAX_ENTRY_CHARS: usize = 400;
/// Under the brain's 2000 (MAX_MEMORY_CHARS).
pub const MAX_CONTEXT_CHARS: usize = 1900;

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Memory {
    path: PathBuf,
    /// "request → outcome", newest first.
    pub tasks: Vec<String>,
    /// A question Freefall asked that the user hasn't answered yet.
    pub question: String,
}

impl Memory {
    pub fn file() -> PathBuf {
        ferrotwin::platform::data_dir().join("memory.json")
    }

    /// The memory at `path`; empty if there's none or it can't be read.
    pub fn load(path: &Path) -> Memory {
        let v: Value = std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(Value::Null);
        let tasks = v["tasks"]
            .as_array()
            .map(|a| a.iter().filter_map(|t| t.as_str().map(str::to_string)).take(MAX_TASKS).collect())
            .unwrap_or_default();
        let question = v["question"].as_str().unwrap_or_default().to_string();
        Memory { path: path.to_path_buf(), tasks, question }
    }

    /// Best effort: a write that fails only loses memory.
    pub fn save(&self) {
        let body = json!({ "version": 1, "tasks": self.tasks, "question": self.question });
        let tmp = self.path.with_extension("json.tmp");
        if std::fs::write(&tmp, body.to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }

    /// A finished task: what was asked and how it ended.
    pub fn record(&mut self, request: &str, outcome: &str) {
        let Some(request) = clean(request) else { return };
        let outcome = clean(outcome).unwrap_or_else(|| "ended".into());
        self.tasks.insert(0, format!("\"{request}\" → {outcome}"));
        self.tasks.truncate(MAX_TASKS);
    }

    pub fn ask(&mut self, question: &str) {
        self.question = clean(question).unwrap_or_default();
    }

    pub fn clear(&mut self) {
        self.tasks.clear();
        self.question.clear();
    }

    /// The text for `memory.set`. Never empty: an empty memory turns the
    /// brain's own follow-up context off.
    pub fn context(&self) -> String {
        let mut lines = vec!["From Freefall's Android app, which keeps this across restarts.".to_string()];
        if !self.question.is_empty() {
            lines.push(format!("Freefall's last question, not answered yet: \"{}\"", self.question));
        }
        if self.tasks.is_empty() {
            lines.push("No earlier tasks yet.".into());
        } else {
            lines.push(format!("Recent tasks (newest first): {}", self.tasks.join(" | ")));
        }
        lines.join("\n").chars().take(MAX_CONTEXT_CHARS).collect()
    }
}

/// One line, capped; None for anything about passwords or keys, and words
/// that look like one are dropped.
pub fn clean(text: &str) -> Option<String> {
    let lower = text.to_lowercase();
    if ["password", "passcode", "api key", "secret", "token"].iter().any(|w| lower.contains(w)) {
        return None;
    }
    let t = text.split_whitespace().filter(|w| !looks_secret(w)).collect::<Vec<_>>().join(" ");
    (!t.is_empty()).then(|| t.chars().take(MAX_ENTRY_CHARS).collect())
}

fn looks_secret(word: &str) -> bool {
    let core = word.trim_matches(|c: char| c.is_ascii_punctuation());
    core.chars().count() >= 20
        && core.chars().all(|c| c.is_ascii_alphanumeric() || "-_./+=".contains(c))
        && core.chars().any(|c| c.is_ascii_digit())
        && core.chars().any(|c| c.is_ascii_alphabetic())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("freefall-memory-{}-{:?}", std::process::id(), std::thread::current().id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("memory.json")
    }

    #[test]
    fn it_keeps_tasks_and_the_open_question_across_a_restart() {
        let path = temp();
        let mut m = Memory::load(&path);
        m.record("help me with the FUTO fixes", "Should I turn off Block offensive words?");
        m.ask("Should I turn off Block offensive words?");
        m.save();
        let back = Memory::load(&path);
        assert_eq!(back.tasks, vec!["\"help me with the FUTO fixes\" → Should I turn off Block offensive words?"]);
        assert_eq!(back.question, "Should I turn off Block offensive words?");
        assert!(back.context().contains("last question, not answered yet"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn it_keeps_the_newest_twelve_and_is_never_empty() {
        let mut m = Memory::default();
        assert!(m.context().contains("No earlier tasks"));
        for i in 0..20 {
            m.record(&format!("task {i}"), "done");
        }
        assert_eq!(m.tasks.len(), MAX_TASKS);
        assert!(m.tasks[0].contains("task 19"));
        assert!(m.context().chars().count() <= MAX_CONTEXT_CHARS);
    }

    #[test]
    fn secrets_stay_out() {
        let mut m = Memory::default();
        m.record("type my password hunter2", "done");
        m.record("paste sk-ant-api03-abcdef1234567890xyz please", "done");
        assert_eq!(m.tasks, vec!["\"paste please\" → done"]);
    }
}
