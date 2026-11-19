//! Configuration and profile-aware path resolution.
//! Mirrors the Python `hermes_constants.get_hermes_home()` contract: HERMES_HOME
//! wins, else ~/.hermes, and a profile name may be supplied by the operator.

use std::env;
use std::path::PathBuf;

use crate::error::{BackendError, Result};

#[derive(Debug, Clone)]
pub struct Config {
    /// Root of user state (`~/.hermes` by default).
    pub home: PathBuf,
    /// Optional profile name; profiles keep independent state subdirectories.
    pub profile: Option<String>,
    /// OpenAI-compatible API key.
    pub api_key: String,
    /// OpenAI-compatible base URL (no trailing slash).
    pub base_url: String,
    /// Default chat model.
    pub model: String,
    /// Safety cap on agent turns per `run`.
    pub max_turns: usize,
}

impl Config {
    /// Build config from environment variables. Absent values fall back to
    /// safe defaults rather than failing; an explicit bad value is an error.
    pub fn from_env() -> Result<Self> {
        let home = match env::var_os("HERMES_HOME") {
            Some(v) if !v.is_empty() => PathBuf::from(v),
            _ => {
                let base = env::var_os("USERPROFILE")
                    .or_else(|| env::var_os("HOME"))
                    .unwrap_or_default();
                if base.is_empty() {
                    return Err(BackendError::Config(
                        "cannot resolve home directory; set HERMES_HOME".to_string(),
                    ));
                }
                PathBuf::from(base).join(".hermes")
            }
        };

        let profile = env::var("HERMES_PROFILE")
            .ok()
            .filter(|s| !s.trim().is_empty());

        let max_turns = match env::var("HERMES_MAX_TURNS") {
            Ok(raw) => raw
                .parse::<usize>()
                .map_err(|e| BackendError::Config(format!("HERMES_MAX_TURNS: {e}")))?,
            Err(_) => 12,
        };
        if max_turns == 0 || max_turns > 200 {
            return Err(BackendError::Config(
                "HERMES_MAX_TURNS must be between 1 and 200".to_string(),
            ));
        }

        Ok(Self {
            home,
            profile,
            api_key: env::var("OPENAI_API_KEY").unwrap_or_default(),
            base_url: env::var("HERMES_BASE_URL")
                .unwrap_or_else(|_| "https://api.openai.com/v1".to_string())
                .trim_end_matches('/')
                .to_string(),
            model: env::var("HERMES_MODEL").unwrap_or_else(|_| "gpt-4o-mini".to_string()),
            max_turns,
        })
    }

    /// Directory used for this profile's sessions.
    pub fn sessions_dir(&self) -> PathBuf {
        match &self.profile {
            Some(p) => self.home.join("profiles").join(p).join("sessions"),
            None => self.home.join("sessions"),
        }
    }

    /// True when a credential is available for live LLM calls.
    pub fn has_credentials(&self) -> bool {
        !self.api_key.trim().is_empty()
    }

    /// Wire dialect for the native client. Derived from the configured model
    /// and endpoint host rather than a new environment variable (root AGENTS:
    /// behaviour lives in config, not new non-secret `HERMES_*` vars).
    pub fn api_mode(&self) -> hermes_providers::ApiMode {
        let model = self.model.to_ascii_lowercase();
        let url = self.base_url.to_ascii_lowercase();
        if model.contains("claude-")
            || model.contains("anthropic/")
            || url.contains("anthropic")
            || url.contains("/v1/messages")
        {
            hermes_providers::ApiMode::AnthropicMessages
        } else {
            hermes_providers::ApiMode::ChatCompletions
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sessions_dir_is_profile_aware() {
        let cfg = Config {
            home: PathBuf::from("/tmp/hermes"),
            profile: Some("work".to_string()),
            api_key: String::new(),
            base_url: "http://localhost/v1".to_string(),
            model: "m".to_string(),
            max_turns: 4,
        };
        assert_eq!(
            cfg.sessions_dir(),
            PathBuf::from("/tmp/hermes/profiles/work/sessions")
        );
    }

    #[test]
    fn api_mode_is_inferred_from_model_and_endpoint() {
        let mut cfg = Config {
            home: PathBuf::from("/tmp/hermes"),
            profile: None,
            api_key: String::new(),
            base_url: "https://api.openai.com/v1".to_string(),
            model: "gpt-4o-mini".to_string(),
            max_turns: 4,
        };
        assert_eq!(cfg.api_mode(), hermes_providers::ApiMode::ChatCompletions);
        cfg.model = "claude-opus-4-6".to_string();
        assert_eq!(cfg.api_mode(), hermes_providers::ApiMode::AnthropicMessages);
        cfg.model = "gpt-5".to_string();
        cfg.base_url = "https://api.anthropic.com".to_string();
        assert_eq!(cfg.api_mode(), hermes_providers::ApiMode::AnthropicMessages);
    }
}
