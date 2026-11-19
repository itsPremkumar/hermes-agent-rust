//! JSONL-style session persistence.
//!
//! A new native binary keeps its own versioned JSON session files rather than
//! writing the Python agent's `state.db` — the SQLite schema stays untouched.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::error::Result;
use crate::llm::Message;

pub struct SessionStore {
    dir: PathBuf,
}

impl SessionStore {
    pub fn new(dir: PathBuf) -> Result<Self> {
        fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    fn path_for(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    pub fn save(&self, id: &str, messages: &[Message]) -> Result<PathBuf> {
        let path = self.path_for(id);
        let payload: Value = json!({
            "version": 1,
            "id": id,
            "created_at": crate::time::now_rfc3339(),
            "messages": messages,
        });
        fs::write(&path, serde_json::to_string_pretty(&payload)?)?;
        Ok(path)
    }

    pub fn load(&self, id: &str) -> Result<Vec<Message>> {
        let path = self.path_for(id);
        let raw = fs::read_to_string(path)?;
        let payload: Value = serde_json::from_str(&raw)?;
        let messages = payload
            .get("messages")
            .cloned()
            .unwrap_or(Value::Array(Vec::new()));
        Ok(serde_json::from_value(messages)?)
    }

    pub fn list(&self) -> Result<Vec<String>> {
        let mut ids = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let path: PathBuf = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json") {
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    ids.push(stem.to_string());
                }
            }
        }
        ids.sort_unstable();
        Ok(ids)
    }
}

/// Generate a sortable, collision-resistant session id.
pub fn new_session_id() -> String {
    crate::time::now_millis_stamp()
}

/// Reject session ids that could escape the sessions directory.
pub fn valid_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && Path::new(id).file_name().and_then(|s| s.to_str()) == Some(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_id_validation() {
        assert!(valid_session_id("20260101T120000123"));
        assert!(!valid_session_id("../escape"));
        assert!(!valid_session_id(""));
    }
}
