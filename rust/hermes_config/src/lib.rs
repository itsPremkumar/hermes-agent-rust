//! Profile-aware configuration and identity.
//!
//! F1 of the full-replacement program (§17): profile paths (`ProfileContext`,
//! mirroring Python `hermes_constants`/`profiles.py` semantics), the YAML
//! comment-preserving round-trip ([`yaml_edit`], mirroring
//! `atomic_roundtrip_yaml_save`), the `.env` tokenizer and the secrets
//! precedence ladder ([`env_file`], [`secrets`]).
//!
//! F1 config-effective pure helpers ([`config_effective`]) port the CLI's effective
//! config pipeline (env expansion → managed overlay → model canon), defaults merge
//! and value verdicts over injected dictionaries — no file/env reads.
//!
//! The JSON `Config` below is the typed config of the native backend slice
//! (`hermes_backend`); the real `config.yaml` surface is YAML.

#![forbid(unsafe_code)]
#![deny(warnings)]

pub mod config_effective;
pub mod config_migrations;
pub mod env_file;
pub mod secrets;
pub mod yaml_doc;
pub mod yaml_edit;
pub mod yaml_scan;

pub use config_effective::{
    EffectiveFacts, EffectiveVerdict, deep_merge, effective, effective_verdict, expand_env_vars,
    merge_file_config, normalize_root_model_keys, parse_reasoning_effort, parse_service_tier,
    resolve_prefill_messages_file, root_is_mapping,
};

pub use config_migrations::{
    BROWSER_ENV_KEYS, BrowserMove, BrowserPathFacts, LEGACY_KEY_STEPS, LadderVerdict,
    MIGRATION_VERSIONS, MigrationFacts, MigrationVerdict, STAMP_INDEPENDENT_STEPS,
    SUPPORT_FLOOR_VERSION, backend_removed_note, below_floor, browser_value_from_env,
    cleaned_toolsets, config_decided, disabled_mcp_servers, due_steps, folded_async_children,
    is_legacy_key_step, is_stamp_independent_step, lower_is, matches_stale_default,
    migration_verdict, move_agent_browser_env, rewrite_stale_defaults_due, run_migrations_decision,
    write_approval_from_mode,
};

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid configuration: {0}")]
    Invalid(String),
}

pub type Result<T> = std::result::Result<T, ConfigError>;

/// Explicit profile identity. Process-global environment is NOT the identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileContext {
    pub home: PathBuf,
    pub name: Option<String>,
}

impl ProfileContext {
    /// Resolve from HERMES_HOME + HERMES_PROFILE, falling back to ~/.hermes.
    pub fn from_env() -> Result<Self> {
        let home = match env::var_os("HERMES_HOME") {
            Some(v) if !v.is_empty() => PathBuf::from(v),
            _ => {
                let base = env::var_os("USERPROFILE")
                    .or_else(|| env::var_os("HOME"))
                    .unwrap_or_default();
                if base.is_empty() {
                    return Err(ConfigError::Invalid("cannot resolve home".to_string()));
                }
                PathBuf::from(base).join(".hermes")
            }
        };
        let name = env::var("HERMES_PROFILE")
            .ok()
            .filter(|s| !s.trim().is_empty());
        Ok(Self { home, name })
    }

    pub fn root(&self) -> PathBuf {
        match &self.name {
            Some(name) => self.home.join("profiles").join(name),
            None => self.home.clone(),
        }
    }

    pub fn config_path(&self) -> PathBuf {
        self.root().join("config.yaml")
    }

    pub fn sessions_dir(&self) -> PathBuf {
        self.root().join("sessions")
    }

    pub fn secrets_path(&self) -> PathBuf {
        self.root().join(".env")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_model")]
    pub model: String,
    #[serde(default = "default_base_url")]
    pub base_url: String,
    #[serde(default = "default_max_turns")]
    pub max_turns: usize,
    #[serde(default)]
    pub enabled_toolsets: Vec<String>,
}

fn default_model() -> String {
    "gpt-4o-mini".to_string()
}
fn default_base_url() -> String {
    "https://api.openai.com/v1".to_string()
}
fn default_max_turns() -> usize {
    12
}

impl Default for Config {
    fn default() -> Self {
        Self {
            model: default_model(),
            base_url: default_base_url(),
            max_turns: default_max_turns(),
            enabled_toolsets: Vec::new(),
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = fs::read_to_string(path)?;
        let cfg: Self = serde_json::from_str(&text)?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        self.validate()?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string_pretty(self)?;
        fs::write(path, format!("{text}\n"))?;
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        if self.model.trim().is_empty() {
            return Err(ConfigError::Invalid("model must not be empty".to_string()));
        }
        if self.max_turns == 0 || self.max_turns > 200 {
            return Err(ConfigError::Invalid(
                "max_turns must be between 1 and 200".to_string(),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_home(tag: &str) -> PathBuf {
        let path = env::temp_dir().join(format!("hermes-config-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("temp dir");
        path
    }

    #[test]
    fn profile_isolation() {
        let base = temp_home("profile");
        let default = ProfileContext {
            home: base.clone(),
            name: None,
        };
        let named = ProfileContext {
            home: base.clone(),
            name: Some("work".to_string()),
        };
        assert_eq!(default.config_path(), base.join("config.yaml"));
        assert_eq!(named.config_path(), base.join("profiles/work/config.yaml"));
        assert_ne!(default.config_path(), named.config_path());
        fs::remove_dir_all(base).expect("cleanup");
    }

    #[test]
    fn config_roundtrip() {
        let base = temp_home("roundtrip");
        let path = base.join("config.yaml");
        let cfg = Config {
            model: "test-model".to_string(),
            max_turns: 7,
            enabled_toolsets: vec!["terminal".to_string()],
            ..Config::default()
        };
        cfg.save(&path).expect("save");
        let loaded = Config::load(&path).expect("load");
        assert_eq!(loaded, cfg);
        fs::remove_dir_all(base).expect("cleanup");
    }

    #[test]
    fn invalid_config_rejected() {
        let cfg = Config {
            max_turns: 0,
            ..Config::default()
        };
        assert!(cfg.validate().is_err());
    }
}
