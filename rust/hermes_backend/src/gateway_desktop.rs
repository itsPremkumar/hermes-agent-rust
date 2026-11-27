//! Pure decision cores for the read-only RPCs the official Desktop frontend fires at boot,
//! BEYOND the six TUI boot-burst methods in [`crate::gateway_boot`].
//!
//! Desktop reuses the same gateway owner as the TUI and dashboard. Once its profile's ready frame
//! has landed, the renderer pulls a second wave of read-only catalogs and readiness verdicts to
//! paint the model picker, the profile roster, the settings/config summary, the plugin hub and the
//! onboarding/free-tier cards. This module owns the *decisions* those six methods make, expressed
//! as typed Facts -> typed Verdict functions. It opens no socket, reads no clock, environment,
//! config file, profile home, credential store, plugin manager or state.db: every value is
//! injected by the caller. The wire envelope comes from [`crate::gateway_transport`] and the two
//! typed decline reasons come from [`crate::gateway_boot::BootError`], so a listener has one JSON-RPC
//! shape and one error vocabulary for both boot waves.
//!
//! Real wire shapes mirrored here (all citations are source-of-truth lines, not guesses):
//!
//! * `setup.runtime_check` — `tui_gateway/contracts/config_free_tier_control.py:131-151`
//!   (`SetupRuntimeCheckParams` / `SetupRuntimeCheckResult`); handler
//!   `tui_gateway/methods_config.py:425-481`. The refusal order is ported verbatim: unknown profile
//!   (shared `_readiness_check` `:354-380`), bedrock without config on an IAM chain, missing
//!   credentials, then `ok=true`. Failures blame the STARTUP/config pin, not a fallback tail
//!   (`:452-459`); `free_tier_route` is keyed on the selected route (`:471-475`).
//! * `free_tier.status` — `tui_gateway/contracts/config_free_tier_control.py:193-217`; handler
//!   `tui_gateway/methods_free_tier.py:20-58`. `available` is the identity carrying inference,
//!   `enabled = available or trial_claimable`, `notice_pending = available and guest_notice_pending`,
//!   nudge fields appear only when due, and a mint failure rides along only when enabled without an
//!   identity (`:33-56`). Constants `GUEST_MODEL` / `FREE_TIER_LABEL` are injected facts.
//! * `config.show` — `tui_gateway/contracts/tools_commands.py:346-362` (`ConfigSection`,
//!   `ConfigShowResult`); handler `tui_gateway/methods_tools.py:1222-1238`. The API key is masked
//!   as `****<last4>` or `(not set)`, an empty Base URL becomes `(default)`, empty toolsets become
//!   `all`, and `verbose` uses Python's capitalised `str(bool)`.
//! * `model.options` — `tui_gateway/contracts/config_free_tier_control.py:451-579`
//!   (`ModelOptionsParams` / `ModelOptionProvider` / `ModelOptionsResult`); handler
//!   `tui_gateway/methods_complete.py:320-332` -> `hermes_cli/inventory.py:76-154,686-857`. The
//!   portable parts of that builder are ported: `explicit_only` row filtering,
//!   `include_unconfigured` skeletons from the canonical provider list, aggregator/user-model
//!   overlap stripping and canonical-order reordering. Provider rows stay open `Value`s exactly as
//!   the inventory builder mutates plain dicts.
//! * `profiles.list` — `tui_gateway/contracts/profiles_vault_complete_foreign_subagents.py:153-187`;
//!   handler `tui_gateway/methods_profiles.py:271-293` plus `:223-268`. `include_sessions` uses the
//!   shared truthy coercion (`utils/env.py:8-17`) and DEFAULTS TRUE; `ui_meta_revisions` and
//!   `has_avatar` are always present, `ui_meta` only when non-empty.
//! * `plugins.list` — `tui_gateway/contracts/tools_mcp_plugins.py:584-614`; canonical owner
//!   `gateway/session_discovery.py:38-62` (the richer row shape, which is what the Plugins Hub and
//!   the classic CLI's `/plugins` read). Every row is coerced to plain scalars and the portable MCP
//!   server names are `sorted()` before the wire — a set-derived list, normalised here.
//!
//! # Deliberately PARTIAL (documented, never faked)
//!
//! * No discovery, probing, credential read, plugin import or filesystem walk runs here. Provider
//!   rows, canonical provider order, profile rows and plugin rows are injected; the caller owns the
//!   scoped reads and the `refresh` flag's live probing (a pure projection cannot refresh a cache).
//! * The canonical `plugins.list` refuses ANY non-empty params (`session_discovery.py:44-45`); that
//!   refusal is a typed `InvalidParams`, never an empty plugin list.
//! * `setup.runtime_check` reports the resolver's verdict; it does not run the resolver, arm a
//!   listener or settle the boot bootstrap record. A failure's `blamed` provider is derived from
//!   the injected startup/config pin, not recomputed from a config file.
//! * `free_tier.status` never mints, claims or acknowledges an identity. `machine.facts` (host
//!   capabilities, `tui_gateway/contracts/machine.py`) and the legacy flat `plugins.list` builder
//!   are deliberately not duplicated here — see the wiring report.

use std::collections::{BTreeSet, HashMap};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::gateway_boot::{BootError, BootOutcome};
use crate::gateway_transport::{GatewayRpcRequest, error_envelope, success_envelope};

// --------------------------------------------------------------------------- #
// Method names (table keys, not if-chains)
// --------------------------------------------------------------------------- #

pub const METHOD_SETUP_RUNTIME_CHECK: &str = "setup.runtime_check";
pub const METHOD_FREE_TIER_STATUS: &str = "free_tier.status";
pub const METHOD_CONFIG_SHOW: &str = "config.show";
pub const METHOD_MODEL_OPTIONS: &str = "model.options";
pub const METHOD_PROFILES_LIST: &str = "profiles.list";
pub const METHOD_PLUGINS_LIST: &str = "plugins.list";

// --------------------------------------------------------------------------- #
// Small, Python-defaulted value helpers (no panicking parse on a live path)
// --------------------------------------------------------------------------- #

fn s(raw: &Value, key: &str) -> String {
    raw.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn b(raw: &Value, key: &str) -> bool {
    raw.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn i64v(raw: &Value, key: &str) -> i64 {
    raw.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn strings(raw: &Value, key: &str) -> Vec<String> {
    raw.get(key)
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn opt_string(raw: &Value, key: &str) -> Option<String> {
    raw.get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn opt_bool(raw: &Value, key: &str) -> Option<bool> {
    raw.get(key).and_then(Value::as_bool)
}

fn opt_i64(raw: &Value, key: &str) -> Option<i64> {
    raw.get(key).and_then(Value::as_i64)
}

fn value_or_null(raw: &Value, key: &str) -> Value {
    raw.get(key).cloned().unwrap_or(Value::Null)
}

/// Python `set` / `frozenset` iteration is not stable across processes; the real handlers call
/// `sorted(...)` before those values reach the wire. Set-derived lists pass through here so a
/// fixture replay is byte-stable.
fn sorted_unique(mut values: Vec<String>) -> Vec<String> {
    values.sort();
    values.dedup();
    values
}

/// `utils/env.py:11-17::is_truthy_value` with a caller-supplied default. Strings use the shared
/// `{"1", "true", "yes", "on"}` set; every other Python truthy value follows its normal rule.
fn truthy(raw: Option<&Value>, default: bool) -> bool {
    match raw {
        None | Some(Value::Null) => default,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(text)) => matches!(
            text.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        Some(Value::Number(number)) => number.as_f64().is_some_and(|value| value != 0.0),
        Some(Value::Array(values)) => !values.is_empty(),
        Some(Value::Object(values)) => !values.is_empty(),
    }
}

// --------------------------------------------------------------------------- #
// Typed facts (one group per method; all caller-injected)
// --------------------------------------------------------------------------- #

/// `setup.runtime_check` facts: everything the resolver would have computed, plus the boot
/// record's provider-configured answer and the welcome-host predicate result.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RuntimeCheckFacts {
    #[serde(default)]
    pub profile: String,
    #[serde(default)]
    pub profile_exists: bool,
    /// The startup provider pin used to blame a failure when no explicit provider was requested.
    #[serde(default)]
    pub startup_provider: String,
    /// The config `model.provider` pin, after the startup pin in the blame order.
    #[serde(default)]
    pub cfg_model_provider: String,
    /// The model the resolver selected (from the startup pin or fallback chain).
    #[serde(default)]
    pub model: String,
    /// The provider the resolver actually selected.
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub provider_configured: bool,
    #[serde(default)]
    pub credentials_present: bool,
    /// `runtime_readiness.missing_credentials_suffix(blamed)`.
    #[serde(default)]
    pub missing_credentials_suffix: String,
    /// `route_is_welcome_host(runtime.base_url)`.
    #[serde(default)]
    pub welcome_host: bool,
    /// The handler's outer `except` path (`readiness_failure(e)`).
    #[serde(default)]
    pub exception_error: String,
    #[serde(default)]
    pub exception_error_code: String,
}

impl RuntimeCheckFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            profile: s(raw, "profile"),
            profile_exists: b(raw, "profile_exists"),
            startup_provider: s(raw, "startup_provider"),
            cfg_model_provider: s(raw, "cfg_model_provider"),
            model: s(raw, "model"),
            provider: s(raw, "provider"),
            source: s(raw, "source"),
            provider_configured: b(raw, "provider_configured"),
            credentials_present: b(raw, "credentials_present"),
            missing_credentials_suffix: s(raw, "missing_credentials_suffix"),
            welcome_host: b(raw, "welcome_host"),
            exception_error: s(raw, "exception_error"),
            exception_error_code: s(raw, "exception_error_code"),
        }
    }
}

/// `free_tier.status` facts. Every auth-store read is injected; the mint failure's four fields are
/// typed scalars so no verdict needs to introspect an opaque `Value`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FreeTierStatusFacts {
    #[serde(default)]
    pub has_guest: bool,
    /// `anon_auth.free_inference_active()`.
    #[serde(default)]
    pub available: bool,
    /// `_trial_claimable()` — no claim blocker on this machine.
    #[serde(default)]
    pub trial_claimable: bool,
    #[serde(default)]
    pub notice_pending: bool,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub nudge_due_in: Option<i64>,
    #[serde(default)]
    pub connector_nudge_due_in: Option<i64>,
    #[serde(default)]
    pub mint_error: Option<String>,
    #[serde(default)]
    pub mint_error_code: Option<String>,
    #[serde(default)]
    pub mint_retryable: Option<bool>,
    #[serde(default)]
    pub mint_retry_after: Option<i64>,
    /// `FreeTierChallengePayload` from `anon_challenge.pending_challenge()`.
    #[serde(default)]
    pub challenge: Value,
}

impl FreeTierStatusFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            has_guest: b(raw, "has_guest"),
            available: b(raw, "available"),
            trial_claimable: b(raw, "trial_claimable"),
            notice_pending: b(raw, "notice_pending"),
            model: s(raw, "model"),
            label: s(raw, "label"),
            nudge_due_in: opt_i64(raw, "nudge_due_in"),
            connector_nudge_due_in: opt_i64(raw, "connector_nudge_due_in"),
            mint_error: opt_string(raw, "mint_error"),
            mint_error_code: opt_string(raw, "mint_error_code"),
            mint_retryable: opt_bool(raw, "mint_retryable"),
            mint_retry_after: opt_i64(raw, "mint_retry_after"),
            challenge: value_or_null(raw, "challenge"),
        }
    }
}

/// `config.show` facts: the already-resolved display values. No config or secret store is read.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ConfigShowFacts {
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub max_turns_label: String,
    #[serde(default)]
    pub toolsets: Vec<String>,
    #[serde(default)]
    pub verbose: bool,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub config_path: String,
}

impl ConfigShowFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            model: s(raw, "model"),
            api_key: s(raw, "api_key"),
            base_url: s(raw, "base_url"),
            max_turns_label: s(raw, "max_turns_label"),
            toolsets: strings(raw, "toolsets"),
            verbose: b(raw, "verbose"),
            cwd: s(raw, "cwd"),
            config_path: s(raw, "config_path"),
        }
    }
}

/// One injected inventory row: the decision fields plus the open wire dict the inventory builder
/// produced. The core clones the dict and mutates only the fields whose decision it owns.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProviderRowFact {
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub is_user_defined: bool,
    #[serde(default)]
    pub is_current: bool,
    #[serde(default)]
    pub source: Option<String>,
    /// `is_provider_explicitly_configured` and its sibling predicates, already resolved.
    #[serde(default)]
    pub explicit: bool,
    #[serde(default)]
    pub row: Value,
}

impl ProviderRowFact {
    fn from_value(raw: &Value) -> Self {
        Self {
            slug: s(raw, "slug"),
            name: s(raw, "name"),
            models: strings(raw, "models"),
            is_user_defined: b(raw, "is_user_defined"),
            is_current: b(raw, "is_current"),
            source: opt_string(raw, "source"),
            explicit: b(raw, "explicit"),
            row: value_or_null(raw, "row"),
        }
    }
}

/// One canonical provider entry (`listed_canonical_providers()`), used for skeletons and ordering.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CanonicalProviderFact {
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub name: String,
}

impl CanonicalProviderFact {
    fn from_value(raw: &Value) -> Self {
        Self {
            slug: s(raw, "slug"),
            name: s(raw, "name"),
        }
    }
}

/// `model.options` facts: the inventory builder's already-scoped output and its ordering inputs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelOptionsFacts {
    #[serde(default)]
    pub providers: Vec<ProviderRowFact>,
    #[serde(default)]
    pub canonical_providers: Vec<CanonicalProviderFact>,
    #[serde(default)]
    pub excluded_providers: Vec<String>,
    /// `custom:*` / OpenRouter slugs whose shared models must be stripped.
    #[serde(default)]
    pub routing_aggregators: Vec<String>,
    #[serde(default)]
    pub current_model: String,
    #[serde(default)]
    pub current_provider: String,
}

impl ModelOptionsFacts {
    pub fn from_value(raw: &Value) -> Self {
        let rows = |key: &str| -> Vec<ProviderRowFact> {
            raw.get(key)
                .and_then(Value::as_array)
                .map(|values| values.iter().map(ProviderRowFact::from_value).collect())
                .unwrap_or_default()
        };
        Self {
            providers: rows("providers"),
            canonical_providers: raw
                .get("canonical_providers")
                .and_then(Value::as_array)
                .map(|values| {
                    values
                        .iter()
                        .map(CanonicalProviderFact::from_value)
                        .collect()
                })
                .unwrap_or_default(),
            excluded_providers: strings(raw, "excluded_providers"),
            routing_aggregators: strings(raw, "routing_aggregators"),
            current_model: s(raw, "current_model"),
            current_provider: s(raw, "current_provider"),
        }
    }
}

/// One roster row. Session previews are open payloads (`null` when the profile store is unreadable)
/// and `ui_meta` is emitted only when it is a non-empty object.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProfileRowFact {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub skill_count: i64,
    #[serde(default)]
    pub previous_names: Vec<String>,
    #[serde(default)]
    pub last_session: Value,
    #[serde(default)]
    pub worker_session: Value,
    #[serde(default)]
    pub canonical_session: Value,
    #[serde(default)]
    pub ui_meta_revisions: Value,
    #[serde(default)]
    pub ui_meta: Value,
    #[serde(default)]
    pub has_avatar: bool,
}

impl ProfileRowFact {
    fn from_value(raw: &Value) -> Self {
        Self {
            name: s(raw, "name"),
            path: s(raw, "path"),
            is_default: b(raw, "is_default"),
            model: opt_string(raw, "model"),
            provider: opt_string(raw, "provider"),
            description: s(raw, "description"),
            display_name: s(raw, "display_name"),
            skill_count: i64v(raw, "skill_count"),
            previous_names: strings(raw, "previous_names"),
            last_session: value_or_null(raw, "last_session"),
            worker_session: value_or_null(raw, "worker_session"),
            canonical_session: value_or_null(raw, "canonical_session"),
            ui_meta_revisions: value_or_null(raw, "ui_meta_revisions"),
            ui_meta: value_or_null(raw, "ui_meta"),
            has_avatar: b(raw, "has_avatar"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProfilesListFacts {
    #[serde(default)]
    pub profiles: Vec<ProfileRowFact>,
    #[serde(default)]
    pub bot_mode_protocol: bool,
    #[serde(default)]
    pub install_id: String,
}

impl ProfilesListFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            profiles: raw
                .get("profiles")
                .and_then(Value::as_array)
                .map(|values| values.iter().map(ProfileRowFact::from_value).collect())
                .unwrap_or_default(),
            bot_mode_protocol: b(raw, "bot_mode_protocol"),
            install_id: s(raw, "install_id"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PluginRowFact {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub tools: i64,
    #[serde(default)]
    pub hooks: i64,
    #[serde(default)]
    pub commands: i64,
    #[serde(default)]
    pub error: String,
}

impl PluginRowFact {
    fn from_value(raw: &Value) -> Self {
        Self {
            name: s(raw, "name"),
            key: s(raw, "key"),
            version: s(raw, "version"),
            enabled: b(raw, "enabled"),
            tools: i64v(raw, "tools"),
            hooks: i64v(raw, "hooks"),
            commands: i64v(raw, "commands"),
            error: s(raw, "error"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PluginToolsetFact {
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub description: String,
}

impl PluginToolsetFact {
    fn from_value(raw: &Value) -> Self {
        Self {
            key: s(raw, "key"),
            label: s(raw, "label"),
            description: s(raw, "description"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PluginsListFacts {
    #[serde(default)]
    pub plugins: Vec<PluginRowFact>,
    #[serde(default)]
    pub toolsets: Vec<PluginToolsetFact>,
    #[serde(default)]
    pub portable_mcp_servers: Vec<String>,
}

impl PluginsListFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            plugins: raw
                .get("plugins")
                .and_then(Value::as_array)
                .map(|values| values.iter().map(PluginRowFact::from_value).collect())
                .unwrap_or_default(),
            toolsets: raw
                .get("toolsets")
                .and_then(Value::as_array)
                .map(|values| values.iter().map(PluginToolsetFact::from_value).collect())
                .unwrap_or_default(),
            portable_mcp_servers: strings(raw, "portable_mcp_servers"),
        }
    }
}

/// All six fact groups. A listener injects only the groups it serves; missing groups take
/// Python-equivalent defaults (empty strings/lists/objects, false/zero/null).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DesktopFacts {
    #[serde(default)]
    pub runtime_check: RuntimeCheckFacts,
    #[serde(default)]
    pub free_tier: FreeTierStatusFacts,
    #[serde(default)]
    pub config_show: ConfigShowFacts,
    #[serde(default)]
    pub model_options: ModelOptionsFacts,
    #[serde(default)]
    pub profiles: ProfilesListFacts,
    #[serde(default)]
    pub plugins: PluginsListFacts,
}

impl DesktopFacts {
    /// Parse a nested object with one key per method group.
    pub fn from_value(raw: &Value) -> Self {
        let group = |key: &str| raw.get(key).cloned().unwrap_or(Value::Null);
        Self {
            runtime_check: RuntimeCheckFacts::from_value(&group("runtime_check")),
            free_tier: FreeTierStatusFacts::from_value(&group("free_tier")),
            config_show: ConfigShowFacts::from_value(&group("config_show")),
            model_options: ModelOptionsFacts::from_value(&group("model_options")),
            profiles: ProfilesListFacts::from_value(&group("profiles")),
            plugins: PluginsListFacts::from_value(&group("plugins")),
        }
    }
}

// --------------------------------------------------------------------------- #
// Typed verdicts (Serialize; field order == the real wire shape)
// --------------------------------------------------------------------------- #

/// `SetupRuntimeCheckResult`. Sparse refusals omit every optional field, exactly like the handler's
/// `fail()` dicts and the unknown-profile short-circuit.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct RuntimeCheckVerdict {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub free_tier_route: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct FreeTierStatusVerdict {
    pub has_guest: bool,
    pub enabled: bool,
    pub available: bool,
    pub notice_pending: bool,
    pub model: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nudge_due_in: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connector_nudge_due_in: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retryable: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub challenge: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConfigShowSectionVerdict {
    pub title: String,
    pub rows: Vec<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConfigShowVerdict {
    pub sections: Vec<ConfigShowSectionVerdict>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ModelOptionsVerdict {
    pub providers: Vec<Value>,
    pub model: String,
    pub provider: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ProfilesListVerdict {
    pub profiles: Vec<Value>,
    pub bot_mode_protocol: bool,
    pub install_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PluginRowVerdict {
    pub name: String,
    pub key: String,
    pub version: String,
    pub enabled: bool,
    pub tools: i64,
    pub hooks: i64,
    pub commands: i64,
    pub error: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PluginToolsetVerdict {
    pub key: String,
    pub label: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PluginsListVerdict {
    pub plugins: Vec<PluginRowVerdict>,
    pub toolsets: Vec<PluginToolsetVerdict>,
    pub portable_mcp_servers: Vec<String>,
}

/// A typed verdict for exactly one Desktop boot method. `untagged` keeps the JSON a plain result
/// object, byte-shaped like the real handler's return dict.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
// Wire-shape verdicts mirror the real RPC results field-for-field; boxing them would obscure that
// one-to-one mapping the parity fixtures pin.
#[allow(clippy::large_enum_variant)]
pub enum DesktopVerdict {
    RuntimeCheck(RuntimeCheckVerdict),
    FreeTierStatus(FreeTierStatusVerdict),
    ConfigShow(ConfigShowVerdict),
    ModelOptions(ModelOptionsVerdict),
    ProfilesList(ProfilesListVerdict),
    PluginsList(PluginsListVerdict),
}

impl DesktopVerdict {
    /// Serialize the verdict as the JSON-RPC `result`. Every struct here is made of scalars,
    /// `Vec`, `Option` and `Value`, so serialization cannot fail; a failure yields null rather
    /// than panicking on a live path.
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

// --------------------------------------------------------------------------- #
// Per-method pure decisions
// --------------------------------------------------------------------------- #

/// `tui_gateway/methods_config.py:425-481` in the real refusal order. Both typed declines are the
/// shared `BootError` vocabulary from `gateway_boot`; this module defines no new error types.
fn setup_runtime_check(
    facts: &DesktopFacts,
    request: &GatewayRpcRequest,
) -> Result<DesktopVerdict, BootError> {
    let f = &facts.runtime_check;
    if !f.exception_error.is_empty() {
        // The handler's outer `except` returns `readiness_failure(e)` as a RESULT.
        return Ok(DesktopVerdict::RuntimeCheck(RuntimeCheckVerdict {
            ok: false,
            error: Some(f.exception_error.clone()),
            error_code: opt_string_value(&f.exception_error_code),
            ..Default::default()
        }));
    }

    let requested_provider = request
        .params
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let requested_profile = request
        .params
        .get("profile")
        .and_then(Value::as_str)
        .unwrap_or(f.profile.as_str())
        .trim()
        .to_owned();

    if !requested_profile.is_empty() && !f.profile_exists {
        return Ok(DesktopVerdict::RuntimeCheck(RuntimeCheckVerdict {
            ok: false,
            error: Some(format!(
                "Profile '{requested_profile}' does not exist on this backend."
            )),
            profile: Some(requested_profile),
            ..Default::default()
        }));
    }

    // Attribute a failure to the pin, never to the tail of a fallback chain (methods_config.py:452-459).
    let blamed = if !requested_provider.is_empty() {
        requested_provider.clone()
    } else if !f.startup_provider.is_empty() {
        f.startup_provider.clone()
    } else if !f.cfg_model_provider.is_empty() {
        f.cfg_model_provider.clone()
    } else {
        f.provider.clone()
    };
    let scoped = if requested_profile.is_empty() {
        None
    } else {
        Some(requested_profile)
    };
    let fail = |error: String, source: String| -> DesktopVerdict {
        DesktopVerdict::RuntimeCheck(RuntimeCheckVerdict {
            ok: false,
            provider: Some(blamed.clone()),
            model: Some(f.model.clone()),
            source: Some(source),
            error: Some(error),
            profile: scoped.clone(),
            ..Default::default()
        })
    };

    if !f.provider_configured
        && f.provider == "bedrock"
        && matches!(f.source.as_str(), "iam-role" | "aws-sdk-default-chain")
    {
        return Ok(fail(
            "No Hermes provider is configured.".to_string(),
            f.source.clone(),
        ));
    }
    if !f.credentials_present {
        let suffix = if f.missing_credentials_suffix.is_empty() {
            "api_key".to_string()
        } else {
            f.missing_credentials_suffix.clone()
        };
        return Ok(fail(
            format!("No usable credentials found for {blamed}.{suffix}"),
            f.source.clone(),
        ));
    }

    Ok(DesktopVerdict::RuntimeCheck(RuntimeCheckVerdict {
        ok: true,
        provider: Some(f.provider.clone()),
        model: Some(f.model.clone()),
        source: Some(f.source.clone()),
        free_tier_route: Some(f.provider == "nous" && f.welcome_host),
        profile: scoped,
        ..Default::default()
    }))
}

fn opt_string_value(text: &str) -> Option<String> {
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

/// `tui_gateway/methods_free_tier.py:33-56`. A pure read: no identity is created or claimed.
fn free_tier_status(
    facts: &DesktopFacts,
    _request: &GatewayRpcRequest,
) -> Result<DesktopVerdict, BootError> {
    let f = &facts.free_tier;
    let enabled = f.available || f.trial_claimable;
    let mut verdict = FreeTierStatusVerdict {
        has_guest: f.has_guest,
        enabled,
        available: f.available,
        notice_pending: f.available && f.notice_pending,
        model: f.model.clone(),
        label: f.label.clone(),
        nudge_due_in: f.nudge_due_in,
        connector_nudge_due_in: f.connector_nudge_due_in,
        ..Default::default()
    };
    if enabled && !f.has_guest {
        verdict.error = f.mint_error.clone();
        verdict.error_code = f.mint_error_code.clone();
        verdict.retryable = f.mint_retryable;
        verdict.retry_after = f.mint_retry_after;
    }
    if !f.challenge.is_null() {
        verdict.challenge = Some(f.challenge.clone());
    }
    Ok(DesktopVerdict::FreeTierStatus(verdict))
}

/// `tui_gateway/methods_tools.py:1222-1238`. The secret is already injected; this only masks it.
fn config_show(
    facts: &DesktopFacts,
    _request: &GatewayRpcRequest,
) -> Result<DesktopVerdict, BootError> {
    let f = &facts.config_show;
    let chars: Vec<char> = f.api_key.chars().collect();
    let masked = if chars.len() > 4 {
        let tail: String = chars[chars.len() - 4..].iter().collect();
        format!("****{tail}")
    } else {
        "(not set)".to_string()
    };
    let base_url = if f.base_url.is_empty() {
        "(default)"
    } else {
        f.base_url.as_str()
    };
    let toolsets = if f.toolsets.is_empty() {
        "all".to_string()
    } else {
        f.toolsets.join(", ")
    };
    // Python `str(True)` / `str(False)` are capitalised; Rust's `Display` is not.
    let verbose = if f.verbose { "True" } else { "False" };
    Ok(DesktopVerdict::ConfigShow(ConfigShowVerdict {
        sections: vec![
            ConfigShowSectionVerdict {
                title: "Model".to_string(),
                rows: vec![
                    vec!["Model".to_string(), f.model.clone()],
                    vec!["Base URL".to_string(), base_url.to_string()],
                    vec!["API Key".to_string(), masked],
                ],
            },
            ConfigShowSectionVerdict {
                title: "Agent".to_string(),
                rows: vec![
                    vec!["Max Turns".to_string(), f.max_turns_label.clone()],
                    vec!["Toolsets".to_string(), toolsets],
                    vec!["Verbose".to_string(), verbose.to_string()],
                ],
            },
            ConfigShowSectionVerdict {
                title: "Environment".to_string(),
                rows: vec![
                    vec!["Working Dir".to_string(), f.cwd.clone()],
                    vec!["Config File".to_string(), f.config_path.clone()],
                ],
            },
        ],
    }))
}

/// `hermes_cli/inventory.py:764-791::_is_explicit_provider_rows`. The expensive predicates
/// (OAuth/pool reads) are already folded into the injected `explicit` flag.
fn is_explicit_provider(row: &ProviderRowFact, current_provider: &str) -> bool {
    let slug = row.slug.trim().to_ascii_lowercase();
    if slug.is_empty() {
        return false;
    }
    let current = current_provider.trim().to_ascii_lowercase();
    row.is_user_defined
        || (!current.is_empty() && slug == current)
        || row.source.as_deref() == Some("local-runtime")
        || row.explicit
}

/// `hermes_cli/inventory.py:76-154,686-857`, restricted to portable decisions.
fn model_options(
    facts: &DesktopFacts,
    request: &GatewayRpcRequest,
) -> Result<DesktopVerdict, BootError> {
    let f = &facts.model_options;
    let explicit_only = truthy(request.params.get("explicit_only"), false);
    let include_unconfigured = truthy(request.params.get("include_unconfigured"), false);
    // `refresh` changes which live endpoints are probed, not the projection of injected rows.
    let _refresh = truthy(request.params.get("refresh"), false);

    // `_filter_explicit_provider_rows` runs BEFORE overlap stripping and skeleton append.
    let mut rows: Vec<Value> = f
        .providers
        .iter()
        .filter(|row| !explicit_only || is_explicit_provider(row, &f.current_provider))
        .map(|row| row.row.clone())
        .collect();

    // `_strip_aggregator_overlaps`: a user-defined provider's model names are first-party, so a true
    // routing aggregator must not offer the same name under a different (silently broken) provider.
    // Only the SURVIVING user rows contribute names (inventory.py:111-124).
    let mut user_models: BTreeSet<String> = BTreeSet::new();
    for row in &f.providers {
        if (!explicit_only || is_explicit_provider(row, &f.current_provider))
            && row.is_user_defined
            && !f
                .routing_aggregators
                .iter()
                .any(|slug| slug.eq_ignore_ascii_case(&row.slug))
        {
            user_models.extend(row.models.iter().map(|model| model.to_ascii_lowercase()));
        }
    }
    if !user_models.is_empty() {
        for row in &mut rows {
            let slug = row
                .get("slug")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if !f
                .routing_aggregators
                .iter()
                .any(|candidate| candidate.eq_ignore_ascii_case(&slug))
            {
                continue;
            }
            let Some(models) = row.get_mut("models").and_then(Value::as_array_mut) else {
                continue;
            };
            let before = models.len();
            models.retain(|model| {
                model
                    .as_str()
                    .is_none_or(|name| !user_models.contains(&name.to_ascii_lowercase()))
            });
            if models.len() < before {
                let remaining = models.len();
                if let Some(object) = row.as_object_mut() {
                    object.insert("total_models".to_string(), json!(remaining));
                }
            }
        }
    }

    // `_append_unconfigured_rows` runs AFTER strip: skeletons are empty and never overlap.
    if include_unconfigured {
        let mut seen: BTreeSet<String> = rows
            .iter()
            .filter_map(|row| row.get("slug").and_then(Value::as_str))
            .map(|slug| slug.to_ascii_lowercase())
            .collect();
        let excluded: BTreeSet<String> = f
            .excluded_providers
            .iter()
            .map(|slug| slug.trim().to_ascii_lowercase())
            .collect();
        for canonical in &f.canonical_providers {
            let slug = canonical.slug.to_ascii_lowercase();
            if !seen.insert(slug.clone()) || excluded.contains(&slug) {
                continue;
            }
            rows.push(json!({
                "slug": canonical.slug,
                "name": canonical.name,
                "models": [],
                "total_models": 0,
                "source": "canonical",
                "authenticated": false,
            }));
        }
    }

    // `_reorder_canonical`: canonical slugs in the pinned order, truly-custom rows last. Stable sort
    // preserves the injected order of every non-canonical row.
    let order: HashMap<String, usize> = f
        .canonical_providers
        .iter()
        .enumerate()
        .map(|(index, entry)| (entry.slug.to_ascii_lowercase(), index))
        .collect();
    rows.sort_by_key(|row| {
        let slug = row
            .get("slug")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_ascii_lowercase();
        order.get(&slug).copied().unwrap_or(usize::MAX)
    });

    Ok(DesktopVerdict::ModelOptions(ModelOptionsVerdict {
        providers: rows,
        model: f.current_model.clone(),
        provider: f.current_provider.clone(),
    }))
}

/// `tui_gateway/methods_profiles.py:271-293` plus `:223-268`.
fn profiles_list(
    facts: &DesktopFacts,
    request: &GatewayRpcRequest,
) -> Result<DesktopVerdict, BootError> {
    let f = &facts.profiles;
    let include_sessions = truthy(request.params.get("include_sessions"), true);
    let mut rows = Vec::with_capacity(f.profiles.len());
    for row in &f.profiles {
        let mut out = Map::new();
        out.insert("name".to_string(), json!(row.name));
        out.insert("path".to_string(), json!(row.path));
        out.insert("is_default".to_string(), json!(row.is_default));
        out.insert("model".to_string(), json!(row.model));
        out.insert("provider".to_string(), json!(row.provider));
        out.insert("description".to_string(), json!(row.description));
        out.insert("display_name".to_string(), json!(row.display_name));
        out.insert("skill_count".to_string(), json!(row.skill_count));
        out.insert("previous_names".to_string(), json!(row.previous_names));
        if include_sessions {
            out.insert("last_session".to_string(), row.last_session.clone());
            out.insert("worker_session".to_string(), row.worker_session.clone());
            out.insert(
                "canonical_session".to_string(),
                row.canonical_session.clone(),
            );
        }
        // Key order is wire-visible in the real handler; `canonical_text` normalises it, but keep
        // the same insertion order for a listener that logs the raw value.
        out.insert(
            "ui_meta_revisions".to_string(),
            row.ui_meta_revisions.clone(),
        );
        if row.ui_meta.as_object().is_some_and(|meta| !meta.is_empty()) {
            out.insert("ui_meta".to_string(), row.ui_meta.clone());
        }
        out.insert("has_avatar".to_string(), json!(row.has_avatar));
        rows.push(Value::Object(out));
    }
    Ok(DesktopVerdict::ProfilesList(ProfilesListVerdict {
        profiles: rows,
        bot_mode_protocol: f.bot_mode_protocol,
        install_id: f.install_id.clone(),
    }))
}

/// `gateway/session_discovery.py:38-62`. The canonical owner refuses ANY params; that is a typed
/// `InvalidParams`, never a silently empty catalog.
fn plugins_list(
    facts: &DesktopFacts,
    request: &GatewayRpcRequest,
) -> Result<DesktopVerdict, BootError> {
    let has_params = match &request.params {
        Value::Object(map) => !map.is_empty(),
        Value::Null => false,
        _ => true,
    };
    if has_params {
        return Err(BootError::InvalidParams(
            "plugins.list takes no params".to_string(),
        ));
    }
    let f = &facts.plugins;
    Ok(DesktopVerdict::PluginsList(PluginsListVerdict {
        plugins: f
            .plugins
            .iter()
            .map(|row| PluginRowVerdict {
                name: row.name.clone(),
                key: row.key.clone(),
                version: row.version.clone(),
                enabled: row.enabled,
                tools: row.tools,
                hooks: row.hooks,
                commands: row.commands,
                error: row.error.clone(),
            })
            .collect(),
        toolsets: f
            .toolsets
            .iter()
            .map(|row| PluginToolsetVerdict {
                key: row.key.clone(),
                label: row.label.clone(),
                description: row.description.clone(),
            })
            .collect(),
        portable_mcp_servers: sorted_unique(f.portable_mcp_servers.clone()),
    }))
}

// --------------------------------------------------------------------------- #
// Method -> handler table and dispatch
// --------------------------------------------------------------------------- #

type Handler = fn(&DesktopFacts, &GatewayRpcRequest) -> Result<DesktopVerdict, BootError>;

const DESKTOP_METHODS: &[(&str, Handler)] = &[
    (METHOD_SETUP_RUNTIME_CHECK, setup_runtime_check),
    (METHOD_FREE_TIER_STATUS, free_tier_status),
    (METHOD_CONFIG_SHOW, config_show),
    (METHOD_MODEL_OPTIONS, model_options),
    (METHOD_PROFILES_LIST, profiles_list),
    (METHOD_PLUGINS_LIST, plugins_list),
];

/// All method names in table order. A listener can gate its second boot wave on this list.
pub fn desktop_method_names() -> Vec<&'static str> {
    DESKTOP_METHODS.iter().map(|(name, _)| *name).collect()
}

/// Decide one Desktop boot method's typed verdict. Anything outside the table is a typed
/// `MethodNotFound` — never an empty/fabricated result.
pub fn decide(
    facts: &DesktopFacts,
    method: &str,
    request: &GatewayRpcRequest,
) -> Result<DesktopVerdict, BootError> {
    let handler = DESKTOP_METHODS
        .iter()
        .find(|(name, _)| *name == method)
        .map(|(_, handler)| *handler);
    let Some(handler) = handler else {
        return Err(BootError::MethodNotFound(method.to_string()));
    };
    handler(facts, request)
}

/// Dispatch one validated request. The response is the ready-to-frame envelope from
/// `gateway_transport` and the typed error is `gateway_boot::BootError`, so a listener needs no
/// second wire or error shape.
pub fn dispatch(facts: &DesktopFacts, request: &GatewayRpcRequest) -> BootOutcome {
    match decide(facts, &request.method, request) {
        Ok(verdict) => BootOutcome {
            response: success_envelope(&request.id, verdict.to_value()),
            error: None,
        },
        Err(error) => BootOutcome {
            response: error_envelope(&request.id, error.code(), &error.message()),
            error: Some(error),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(method: &str, params: Value) -> GatewayRpcRequest {
        GatewayRpcRequest {
            jsonrpc: "2.0".to_string(),
            id: json!(1),
            method: method.to_string(),
            params,
        }
    }

    #[test]
    fn from_value_takes_python_defaults() {
        let empty = json!({});
        let facts = DesktopFacts::from_value(&empty);
        assert_eq!(facts, DesktopFacts::from_value(&Value::Null));
        assert!(facts.runtime_check.profile.is_empty());
        assert!(!facts.runtime_check.profile_exists);
        assert!(!facts.free_tier.available);
        assert!(facts.free_tier.challenge.is_null());
        assert!(facts.config_show.toolsets.is_empty());
        assert!(facts.model_options.providers.is_empty());
        assert!(facts.profiles.profiles.is_empty());
        assert!(facts.plugins.portable_mcp_servers.is_empty());
    }

    #[test]
    fn set_derived_servers_are_sorted_and_deduplicated() {
        let facts = DesktopFacts {
            plugins: PluginsListFacts::from_value(&json!({
                "portable_mcp_servers": ["zeta", "alpha", "zeta"]
            })),
            ..Default::default()
        };
        let verdict = decide(
            &facts,
            METHOD_PLUGINS_LIST,
            &request(METHOD_PLUGINS_LIST, json!({})),
        )
        .expect("plugins.list");
        let DesktopVerdict::PluginsList(plugins) = verdict else {
            panic!("plugins.list verdict");
        };
        assert_eq!(plugins.portable_mcp_servers, vec!["alpha", "zeta"]);
    }

    #[test]
    fn anything_outside_the_table_is_method_not_found() {
        let outcome = dispatch(
            &DesktopFacts::default(),
            &request("bogus.method", json!({})),
        );
        assert!(outcome.is_method_not_found());
        assert_eq!(outcome.error.expect("error").code(), -32601);
    }

    #[test]
    fn plugins_list_refuses_params_as_invalid_params() {
        let outcome = dispatch(
            &DesktopFacts::default(),
            &request(METHOD_PLUGINS_LIST, json!({"profile": "default"})),
        );
        let error = outcome.error.expect("plugins.list takes no params");
        assert_eq!(error.code(), -32602);
        assert!(outcome.response.result.is_none());
    }
}
