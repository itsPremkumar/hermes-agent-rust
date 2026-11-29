// Live, fail-closed `.env` secret writer for the Rust backend.
//
// This module owns the only I/O in the `.env` write slice. Every policy decision is
// delegated to the existing pure cores; nothing here re-implements a routing rule:
//
// - `gateway_config_writes::{is_upper_snake, is_secret_config_key, is_env_config_key,
//   env_route_decision}` decides the `.env` vs `config.yaml` route and the display-mask
//   write-back refusal.
// - `gateway_secret_store::{name_decision, route_decision, value_decision}` decides the
//   name verdict, the storage destination and the value verdict (mask / empty / env ref).
// - `hermes_config::env_file::{save_env_value, remove_env_value}` perform the real
//   line replacement/append and the atomic file swap (via `yaml_edit::atomic_write`).
//
// Profile home is INJECTED (`new(home, profile)`); this module never reads an environment
// variable, never resolves `~/.hermes` and never guesses a launch profile. The default
// profile (None or "default") is `home/.env`; a named profile is
// `home/profiles/<name>/.env`, with the name validated before any path is used.
//
// Fail-closed order: validate key -> validate value -> validate profile -> write. An
// invalid key, value or profile returns `Err` with no filesystem access at all, so a
// refused request cannot truncate or partially rewrite a live credential file.
//
// Host-owned seams (deliberately NOT in this module): resolving the injected home from
// the served request scope, binding/checking the profile secret scope (`secret_scope`),
// reconciling stale `config.yaml` copies (`config_env_routing::_drop_config_yaml_copies`
// / `gateway_config_writes::stale_config_copies`), provider credential verification and
// lifecycle, GET previews (`redacted_credential_preview`) and metrics.
//
// E2E seam: this build cannot run cargo, so no real-file test is executed here. The host
// must add `pub mod live_env_writer;` to `rust/hermes_backend/src/lib.rs` (the crate
// `#![deny(warnings)]` then applies). An E2E test should create a temp home, call
// `set_secret`, read it back with `hermes_config::env_file::load_env_file`, call
// `unset_secret` and assert the key is gone, repeat for two profiles to assert isolation,
// and assert that a refused key/value leaves the file byte-identical.

#![forbid(unsafe_code)]

use std::path::PathBuf;

use crate::gateway_config_writes::{
    ConfigWriteFacts, env_route_decision, is_env_config_key, is_secret_config_key, is_upper_snake,
};
use crate::gateway_secret_store::{
    NameVerdict, SecretDestination, SecretNameFact, SecretValueFact, ValueDecision, ValueVerdict,
    name_decision, route_decision, value_decision,
};
use crate::session_meta::is_valid_profile_name;

// Refusal reasons. No variant carries a value: policy failures name only the class of
// the problem, and I/O failures come straight from the config env writer.
#[derive(Debug, thiserror::Error)]
pub enum EnvError {
    #[error("refused: invalid environment key ({0})")]
    InvalidKey(String),
    #[error("refused: invalid secret value ({0})")]
    InvalidValue(String),
    #[error("refused: invalid profile name ({0})")]
    InvalidProfile(String),
    #[error(transparent)]
    Env(#[from] hermes_config::env_file::EnvError),
}

// Pure key policy over the two reused decision cores. `value_is_mask` is fed to the
// env-route decision so the same display-mask write-back guard the REST slice uses is
// applied before a secret-shaped key reaches the file.
fn key_policy(key: &str, value_is_mask: bool) -> Result<String, &'static str> {
    if key.is_empty() || key.trim() != key {
        return Err("empty or padded name");
    }
    if key
        .chars()
        .any(|ch| ch.is_control() || ch == '/' || ch == '\\' || ch == '.')
    {
        return Err("name must be a bare token");
    }
    if !is_upper_snake(key) {
        return Err("name must be UPPER_SNAKE");
    }

    let is_secret = is_secret_config_key(key);
    let registered = is_env_config_key(key);
    let route = env_route_decision(&ConfigWriteFacts {
        er_key: key.to_string(),
        er_registered: registered,
        er_value_is_mask: value_is_mask,
        ..ConfigWriteFacts::default()
    });
    if route.destination != "dotenv" || !route.refusal.is_empty() {
        return Err("name refused by env route");
    }

    let name = name_decision(&SecretNameFact {
        name: key.to_string(),
        is_secret,
        registered,
        env_name: Some(key.to_string()),
        ..SecretNameFact::default()
    });
    if !matches!(
        name.verdict,
        NameVerdict::ValidSecret | NameVerdict::ValidSetting
    ) {
        return Err("name refused by secret policy");
    }
    if route_decision(&name).destination != SecretDestination::Dotenv {
        return Err("secret destination refused");
    }
    Ok(name.env_name.unwrap_or_else(|| key.to_uppercase()))
}

// Pure value policy. The mask/empty verdict comes from the secret-store core; the
// newline/control guard is host-side because the config writer would otherwise strip
// `\n`/`\r` silently instead of refusing the write.
fn value_policy(value: &str, decision: &ValueDecision) -> Result<(), &'static str> {
    if value.is_empty() {
        return Err("empty value");
    }
    if value.chars().any(char::is_control) {
        return Err("newline or control character");
    }
    if !matches!(
        decision.verdict,
        ValueVerdict::Accepted
            | ValueVerdict::AcceptedEnvReference
            | ValueVerdict::AcceptedSanitized
    ) {
        return Err("display mask or empty value");
    }
    Ok(())
}

fn value_decision_for(value: &str) -> ValueDecision {
    value_decision(&SecretValueFact {
        repr: value.to_string(),
        ..SecretValueFact::default()
    })
}

// True when `key` is a bare UPPER_SNAKE name (a registered secret-shaped name or an
// env-var setting) that the reused decisions route to `.env`. Pure: no I/O, no env.
pub fn key_is_allowed(key: &str) -> bool {
    key_policy(key, false).is_ok()
}

// True when `value` is usable: non-empty, no newline/control characters and not a
// redaction/display mask. Pure: no I/O, no env, and the value is never echoed.
pub fn value_is_allowed(value: &str) -> bool {
    value_policy(value, &value_decision_for(value)).is_ok()
}

// Live writer bound to one injected Hermes home and one served profile.
#[derive(Debug, Clone)]
pub struct EnvWriter {
    home: PathBuf,
    profile: Option<String>,
}

impl EnvWriter {
    // Bind to a caller-supplied home (the `get_hermes_home` equivalent) and profile.
    // No environment is read here and no I/O happens until a write method is called.
    pub fn new(home: PathBuf, profile: Option<String>) -> Self {
        Self { home, profile }
    }

    // Absolute-or-relative path this writer owns. Never touches the filesystem.
    // A named profile is validated before its segment is joined, so `..`, separators
    // and control characters can never redirect the write to another profile's file.
    pub fn secrets_path(&self) -> Result<PathBuf, EnvError> {
        match self.profile.as_deref() {
            None => Ok(self.home.join(".env")),
            Some("default") => Ok(self.home.join(".env")),
            Some(name) => {
                if name.chars().any(char::is_control) || !is_valid_profile_name(name) {
                    return Err(EnvError::InvalidProfile(name.to_string()));
                }
                Ok(self.home.join("profiles").join(name).join(".env"))
            }
        }
    }

    // Atomically set one secret. Refuses invalid keys and values before any I/O; the
    // canonical UPPER_SNAKE name from the name decision is what gets written.
    pub fn set_secret(&self, key: &str, value: &str) -> Result<(), EnvError> {
        let decision = value_decision_for(value);
        let mask = matches!(decision.verdict, ValueVerdict::RefusedMask);
        let canonical =
            key_policy(key, mask).map_err(|reason| EnvError::InvalidKey(reason.to_string()))?;
        value_policy(value, &decision)
            .map_err(|reason| EnvError::InvalidValue(reason.to_string()))?;
        let path = self.secrets_path()?;
        hermes_config::env_file::save_env_value(&path, &canonical, value)?;
        Ok(())
    }

    // Atomically remove one secret. Uses the same key policy as `set_secret`, so a
    // refused name can never delete another profile's or another key's line.
    pub fn unset_secret(&self, key: &str) -> Result<(), EnvError> {
        let canonical =
            key_policy(key, false).map_err(|reason| EnvError::InvalidKey(reason.to_string()))?;
        let path = self.secrets_path()?;
        hermes_config::env_file::remove_env_value(&path, &canonical)?;
        Ok(())
    }

    // Safe log rendering for a write attempt. The only string returned is the
    // validated key name plus a fixed mask; a value is never passed in or emitted,
    // and an untrusted/invalid key collapses to a constant placeholder.
    pub fn redact_for_log(&self, key: &str) -> String {
        match key_policy(key, false) {
            Ok(canonical) => format!("{canonical}=<redacted>"),
            Err(_) => "<redacted:invalid-key>".to_string(),
        }
    }
}
