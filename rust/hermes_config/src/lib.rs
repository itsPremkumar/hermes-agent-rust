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

pub mod cli_config_load;
pub mod config_backups;
pub mod config_credential_values;
pub mod config_defaults_auxiliary;
pub mod config_defaults_env;
pub mod config_defaults_voice;
pub mod config_effective;
pub mod config_home;
pub mod config_key_notices;
pub mod config_language;
pub mod config_migrations;
pub mod config_model_section;
pub mod config_provider_env;
pub mod config_read_errors;
pub mod config_route_guard;
pub mod config_runtime_keys;
pub mod config_secret_display;
pub mod config_secret_refs;
pub mod config_section_guard;
pub mod config_set_scalars;
pub mod config_turn_limit;
pub mod config_version_stamp;
pub mod config_worker_save;
pub mod env_file;
pub mod env_routing;
pub mod secrets;
pub mod yaml_doc;
pub mod yaml_edit;
pub mod yaml_scan;

pub use cli_config_load::{
    CliConfigFacts, CliConfigVerdict, DEFAULT_SANDBOX_IMAGE, EnvWrite, MirrorVerdict,
    PrefillVerdict, cli_config_defaults, cli_config_loaded, cli_config_verdict, mirror_env_verdict,
    prefill_messages_verdict,
};
pub use config_backups::{
    BACKUPS_SUBDIR, BackupAction, BackupEntry, BackupFacts, BackupVerdict, DEFAULT_KEEP,
    GOOD_REASON, backup_dest_name, backup_verdict, legacy_sweep_eligible, list_config_backups,
    newest_good,
};
pub use config_credential_values::{
    CredValueFacts, CredValueVerdict, CredentialLeaf, credential_leaves, credential_value_verdict,
    holds_mask, is_bare_mask, is_marker_word, is_masked_token, is_password_name,
    is_redacted_credential_value, list_item_identity, mask_candidate, mask_write_back, may_be_mask,
    sanitize_non_ascii_credential, split_key_path,
};
pub use config_defaults_auxiliary::{
    AuxDefaultsFacts, AuxDefaultsVerdict, aux_block, aux_defaults_verdict,
};
pub use config_defaults_env::{
    CATEGORY_FACTORIES, CategorySpec, EnvDefaultsFacts, EnvDefaultsVerdict, MESSAGING, PROVIDER,
    SETTING, SKILL, TOOL, base_url_entry, category_entry, env_defaults_verdict, env_entry,
};
pub use config_defaults_voice::{
    VoiceDefaultsFacts, VoiceDefaultsVerdict, format_voice_record_key_for_status,
    normalize_voice_record_key_for_prompt_toolkit, pt_key_to_sequence, voice_defaults_block,
    voice_defaults_verdict, voice_record_key_from_config,
};
pub use config_effective::{
    EffectiveFacts, EffectiveVerdict, deep_merge, effective, effective_verdict, expand_env_vars,
    merge_file_config, normalize_root_model_keys, parse_reasoning_effort, parse_service_tier,
    resolve_prefill_messages_file, root_is_mapping,
};

pub use config_key_notices::{
    NoticeColor, NoticeFacts, NoticeVerdict, notice_line, notice_verdict, unknown_key_notice_lines,
    unknown_subkey_refusal,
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

pub use config_home::{
    EnsureVerdict, HomeFacts, HomeVerdict, IssueVerdict, config_load_issue_verdict,
    directory_links, ensure_directory_verdict, home_verdict, operator_owned_links,
    required_subdirs, unavailable_link, would_secure_directory,
};
pub use config_language::{
    DEFAULT_LANGUAGE, DISPLAY_LANGUAGE_KEY, LangFacts, LangVerdict, SUPPORTED_LANGUAGES,
    display_language_error, language_verdict, normalize_language, normalize_language_id,
    resolve_display_language, resolve_language_id, supported_languages,
};
pub use config_model_section::{
    ModelSectionFacts, ModelSectionVerdict, canonical_api_mode, coerce_ssl_verify,
    find_provider_entry, is_provider_enabled, model_section_verdict, normalize_extra_headers,
    normalize_provider_models, provider_base_url, split_model_config_default,
    stringify_provider_map,
};
pub use config_provider_env::{
    PROVIDER_CATEGORY, ProviderEnvEntry, ProviderEnvFacts, ProviderEnvVerdict,
    ProviderProfileFacts, RegisteredProviderFacts, core_declared_env_names, entries_for,
    plugin_entries, provider_entries, provider_env_verdict, sync_skip_names,
};
pub use config_read_errors::{
    MarkFacts, ReadErrorFacts, ReadErrorKind, ReadErrorVerdict, RefusalKind, RefusalVerdict,
    format_config_parse_failure, read_error_fix, read_error_verdict, refuse_failed_read,
    refuse_overwrite, yaml_error_details, yaml_error_location,
};
pub use config_route_guard::{
    RouteGuardFacts, RouteGuardVerdict, normalize_route_base_url, route_guard_verdict, route_of,
    same_base_url_origin, url,
};
pub use config_runtime_keys::{
    CORE_RUNTIME_KEYS, RuntimeKeyFacts, RuntimeKeyVerdict, covered, in_default_config,
    is_preset_field_path, is_runtime_read_key, plugin_declared_config_keys, runtime_key_verdict,
    selection_config_keys,
};
pub use config_secret_display::{
    DisplayFacts, DisplayVerdict, display_verdict, is_env_config_key, is_env_placeholder,
    is_secret_config_key, mask_secret, maskable_secret_text, redact_config_value,
};
pub use config_secret_refs::{
    SecretRefFacts, SecretRefVerdict, aux_api_key_env, block_base_url, canonical_endpoint,
    config_block, config_path_api_key_env, credential_blocks, custom_endpoint_key_env,
    custom_provider_entry_key_env, dashboard_endpoint_key_env, digest, endpoint_api_key_env,
    endpoint_identity, env_reference_owners, env_slug, greedy_literal_match, is_env_reference,
    literal_path, model_api_key_env, provider_name_key_env, secret_ref_value, secret_ref_verdict,
};
pub use config_section_guard::{
    GuardFacts, GuardVerdict, guard_section_overwrite, string_subkeys, value_kind,
};
pub use config_set_scalars::{
    SCALAR_WORDS, ScalarFacts, ScalarValue, ScalarVerdict, ScalarWord, coerce_float, coerce_int,
    quoted_bool, scalar_verdict, scalar_word,
};
pub use config_turn_limit::{
    TURN_LIMIT_UNLIMITED, TurnLimitFacts, TurnLimitVerdict, UNLIMITED_SPELLINGS,
    resolve_turn_limit, turn_limit_label, turn_limit_verdict,
};
pub use config_version_stamp::{
    CheckedVersion, FirstStamp, MissingStamp, StampDisposition, StampDocument, StampFacts,
    StampRead, StampVerdict, check_version, coerce_config_version, first_stamp_needed,
    latest_from_default, missing_stamp_decision, newer_stamp_message, note_first_stamp_core,
    read_stamp, stamp_disposition, stamp_verdict,
};
pub use config_worker_save::{
    SaveFacts, SavePath, SaveVerdict, frozen_for_deletion, merge_partial_save, save_verdict,
    schema_default_branch, three_way, three_way_with_frozen,
};
pub use env_routing::{
    EnvRoutingFacts, EnvRoutingVerdict, env_routing_verdict, is_env_setting_key,
    is_registered_env_name, is_setup_hidden_env, matches_env_shape, stale_config_copies,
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
