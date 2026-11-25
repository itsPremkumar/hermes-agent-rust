//! Pure decision cores for the TUI boot-burst RPC methods (Phase 2 cutover).
//!
//! The TUI dials the profile's gateway owner with a one-use ticket and then fires a small
//! burst of read-only RPCs before it can paint the composer. This module owns the *decisions*
//! those six methods make, expressed as typed Facts -> typed Verdict functions. It opens no
//! socket, reads no clock, environment, config file, profile home or state.db, and starts no
//! session: every value is injected by the caller. The wire envelope helpers come from
//! [`crate::gateway_transport`] so a listener has one JSON-RPC shape.
//!
//! Real wire shapes mirrored here (all citations are source-of-truth lines, not guesses):
//!
//! * `runtime.describe` — `tui_gateway/contracts/canonical.py:394-414`
//!   (`RuntimeDescribeResult`: `instance_id`, `profile_id`, `authority_epoch`, `capabilities`,
//!   `session_create: {sources, parameters}`, `skin`). The handler is
//!   `gateway/session_controls.py:560-572`: `sources = sorted(SURFACES)` and
//!   `parameters = sorted(CREATE_FIELDS | {'title'})` — BOTH SET-DERIVED, so this core sorts
//!   and de-duplicates them. The bootstrap handshake supplies `profile_id` / `instance_id`
//!   (`ui-tui/scripts/gateway_bootstrap.py:63-64`, returned by `bootstrap()`); the canonical
//!   owner's ready frame carries `session_authority: true` (`tui_gateway/contracts/events.py:60`,
//!   `tui_gateway/ws.py:661`) — recorded as verdict CONTEXT, never invented as a wire field.
//! * `commands.catalog` — `tui_gateway/contracts/tools_commands.py:205-249`; the accumulator is
//!   `tui_gateway/command_discovery.py:124-250`. Entries are injected read-only from the
//!   mirrored CLI catalog (`rust/hermes_contracts/src/cli_catalog.rs`, generated from
//!   `hermes_cli/commands.py::COMMAND_REGISTRY`).
//! * `setup.status` — `tui_gateway/contracts/config_free_tier_control.py:108-128`; handler
//!   `tui_gateway/methods_config.py:383-422` (unknown profile -> `ok=false` + `error`).
//! * `session.create` — `tui_gateway/contracts/sessions.py:104-151`; seeding is
//!   `tui_gateway/session_history.py:376-390`, display projection `:297-373`. Hidden seed rows
//!   are accepted but NOT emitted; no DB row is written here
//!   (`tui_gateway/methods_session.py:342-378`).
//! * `config.get full` — `tui_gateway/methods_config.py:262` returns `{"config": ...}`; the
//!   canonical owner's redacted, allowlisted projection is `gateway/session_config.py:46-62`.
//!   Secret-shaped leaves are masked with the exact predicates from
//!   `hermes_cli/config.py:2726-2748` and `hermes_cli/config_secret_display.py:9-37`.
//! * `wake.start` — `tui_gateway/contracts/prompt_voice.py:424-452`; refusal precedence comes
//!   from `tui_gateway/methods_voice.py:555-613` (requirements -> enabled/surface -> owner).
//!
//! # Deliberately PARTIAL (documented, never faked)
//!
//! * No persistence, no profile scope, no secret store. `session.create` returns a caller-minted
//!   id; a real listener still owns minting, the idempotency registry and the lazy DB row.
//! * `commands.catalog` injects displayable registry entries. `argument_mode` is inferred from
//!   the mirrored `args_hint` only (the mirror has no `CommandDef.subcommands` / `desktop`
//!   fields), and skill/plugin/quick-command discovery is injected as empty (no loaders run).
//! * `config.get` serves ONLY the `full` key here; other keys are a typed `InvalidParams`, not a
//!   silently empty result. The `display.platforms.cli` local overlay is applied from injected
//!   config; normalisation of unsupported values stays with the caller.
//! * `wake.start` is an acknowledgement decision: it never arms a detector or writes
//!   `wake_word.enabled`. `persist` is reported as `enabled_persisted` only.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::gateway_transport::{
    GatewayRpcRequest, JSONRPC_INVALID_PARAMS, JSONRPC_METHOD_NOT_FOUND, error_envelope,
    success_envelope,
};

// --------------------------------------------------------------------------- #
// Method names (table keys, not if-chains)
// --------------------------------------------------------------------------- #

pub const METHOD_RUNTIME_DESCRIBE: &str = "runtime.describe";
pub const METHOD_COMMANDS_CATALOG: &str = "commands.catalog";
pub const METHOD_SETUP_STATUS: &str = "setup.status";
pub const METHOD_SESSION_CREATE: &str = "session.create";
pub const METHOD_CONFIG_GET: &str = "config.get";
pub const METHOD_WAKE_START: &str = "wake.start";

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

fn u64v(raw: &Value, key: &str) -> u64 {
    raw.get(key).and_then(Value::as_u64).unwrap_or(0)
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

fn value_or_null(raw: &Value, key: &str) -> Value {
    raw.get(key).cloned().unwrap_or(Value::Null)
}

/// Python `set` / `frozenset` iteration is not stable across processes; the real handlers
/// call `sorted(...)` before putting those values on the wire. Every set-derived list in this
/// module passes through here so a fixture replay is byte-stable.
fn sorted_unique(mut values: Vec<String>) -> Vec<String> {
    values.sort();
    values.dedup();
    values
}

// --------------------------------------------------------------------------- #
// Typed facts (one group per method; all caller-injected)
// --------------------------------------------------------------------------- #

/// `runtime.describe` facts. `session_authority`, `model` and `toolsets` are boot CONTEXT
/// carried alongside the wire verdict — they are inputs a listener uses for the ready frame
/// and the tool/composer panels, not fields of `RuntimeDescribeResult`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RuntimeDescribeFacts {
    #[serde(default)]
    pub instance_id: String,
    #[serde(default)]
    pub profile_id: String,
    #[serde(default)]
    pub authority_epoch: u64,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub session_create_sources: Vec<String>,
    #[serde(default)]
    pub session_create_parameters: Vec<String>,
    #[serde(default)]
    pub skin: Value,
    #[serde(default)]
    pub session_authority: bool,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub toolsets: Vec<String>,
}

impl RuntimeDescribeFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            instance_id: s(raw, "instance_id"),
            profile_id: s(raw, "profile_id"),
            authority_epoch: u64v(raw, "authority_epoch"),
            capabilities: strings(raw, "capabilities"),
            session_create_sources: strings(raw, "session_create_sources"),
            session_create_parameters: strings(raw, "session_create_parameters"),
            skin: value_or_null(raw, "skin"),
            session_authority: b(raw, "session_authority"),
            model: s(raw, "model"),
            toolsets: strings(raw, "toolsets"),
        }
    }
}

/// One displayable command row from the mirrored CLI catalog. `name` and `aliases` carry the
/// leading `/` exactly as `tui_gateway/command_discovery.py:145-148` puts them on the wire.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogEntryFact {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub args_hint: String,
    #[serde(default)]
    pub visible: bool,
}

impl CatalogEntryFact {
    fn from_value(raw: &Value) -> Self {
        Self {
            name: s(raw, "name"),
            description: s(raw, "description"),
            category: s(raw, "category"),
            aliases: strings(raw, "aliases"),
            args_hint: s(raw, "args_hint"),
            visible: b(raw, "visible"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CommandsCatalogFacts {
    #[serde(default)]
    pub entries: Vec<CatalogEntryFact>,
    #[serde(default)]
    pub warning: String,
    #[serde(default)]
    pub plugin_discovery_error: String,
}

impl CommandsCatalogFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            entries: raw
                .get("entries")
                .and_then(Value::as_array)
                .map(|rows| rows.iter().map(CatalogEntryFact::from_value).collect())
                .unwrap_or_default(),
            warning: s(raw, "warning"),
            plugin_discovery_error: s(raw, "plugin_discovery_error"),
        }
    }
}

/// `setup.status` facts — the boot bootstrap record plus the optional named-profile probe.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SetupStatusFacts {
    #[serde(default)]
    pub profile: String,
    #[serde(default)]
    pub profile_exists: bool,
    #[serde(default)]
    pub record_present: bool,
    #[serde(default)]
    pub provider_configured: bool,
    #[serde(default)]
    pub ready: bool,
    #[serde(default)]
    pub free_tier_account: bool,
    #[serde(default)]
    pub free_tier_route: bool,
    #[serde(default)]
    pub other_providers: bool,
    #[serde(default)]
    pub inference_provider: String,
    #[serde(default)]
    pub error_code: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub retryable: Option<bool>,
    #[serde(default)]
    pub retry_after: Option<i64>,
}

impl SetupStatusFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            profile: s(raw, "profile"),
            profile_exists: b(raw, "profile_exists"),
            record_present: b(raw, "record_present"),
            provider_configured: b(raw, "provider_configured"),
            ready: b(raw, "ready"),
            free_tier_account: b(raw, "free_tier_account"),
            free_tier_route: b(raw, "free_tier_route"),
            other_providers: b(raw, "other_providers"),
            inference_provider: s(raw, "inference_provider"),
            error_code: opt_string(raw, "error_code"),
            error: opt_string(raw, "error"),
            retryable: raw.get("retryable").and_then(Value::as_bool),
            retry_after: raw.get("retry_after").and_then(Value::as_i64),
        }
    }
}

/// One wire seed row (`SeedMessage`, `tui_gateway/contracts/sessions.py:104-116`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedMessageFact {
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub display_kind: Option<String>,
}

impl SeedMessageFact {
    fn from_value(raw: &Value) -> Self {
        Self {
            role: s(raw, "role"),
            content: opt_string(raw, "content"),
            text: opt_string(raw, "text"),
            display_kind: opt_string(raw, "display_kind"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionCreateFacts {
    /// Caller-minted live session id. No clock and no id generator run in this core.
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub stored_session_id: String,
    #[serde(default)]
    pub messages: Vec<SeedMessageFact>,
    /// Injected `SessionLiveInfo` projection (`contracts/common.py:73-109`).
    #[serde(default)]
    pub info: Value,
}

impl SessionCreateFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            session_id: s(raw, "session_id"),
            stored_session_id: s(raw, "stored_session_id"),
            messages: raw
                .get("messages")
                .and_then(Value::as_array)
                .map(|rows| rows.iter().map(SeedMessageFact::from_value).collect())
                .unwrap_or_default(),
            info: value_or_null(raw, "info"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ConfigFullFacts {
    /// Raw effective user config; the projection masks secret-shaped leaves itself.
    #[serde(default)]
    pub config: Value,
}

impl ConfigFullFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            config: value_or_null(raw, "config"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WakeStartFacts {
    #[serde(default)]
    pub available: bool,
    #[serde(default)]
    pub hint: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub surface_enabled: bool,
    #[serde(default)]
    pub owner_present: bool,
    #[serde(default)]
    pub owner_surface: String,
    #[serde(default)]
    pub capture: String,
    #[serde(default)]
    pub phrase: String,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub sample_rate: u64,
    #[serde(default)]
    pub frame_length: u64,
}

impl WakeStartFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            available: b(raw, "available"),
            hint: s(raw, "hint"),
            enabled: b(raw, "enabled"),
            surface_enabled: b(raw, "surface_enabled"),
            owner_present: b(raw, "owner_present"),
            owner_surface: s(raw, "owner_surface"),
            capture: s(raw, "capture"),
            phrase: s(raw, "phrase"),
            provider: s(raw, "provider"),
            sample_rate: u64v(raw, "sample_rate"),
            frame_length: u64v(raw, "frame_length"),
        }
    }
}

/// All six fact groups. A listener injects only the groups it serves; missing groups take
/// Python-equivalent defaults (empty strings/lists/objects, false/zero).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BootFacts {
    #[serde(default)]
    pub runtime: RuntimeDescribeFacts,
    #[serde(default)]
    pub commands: CommandsCatalogFacts,
    #[serde(default)]
    pub setup: SetupStatusFacts,
    #[serde(default)]
    pub session_create: SessionCreateFacts,
    #[serde(default)]
    pub config_full: ConfigFullFacts,
    #[serde(default)]
    pub wake: WakeStartFacts,
}

impl BootFacts {
    /// Parse a nested `{runtime, commands, setup, session_create, config_full, wake}` object.
    pub fn from_value(raw: &Value) -> Self {
        let group = |key: &str| raw.get(key).cloned().unwrap_or(Value::Null);
        Self {
            runtime: RuntimeDescribeFacts::from_value(&group("runtime")),
            commands: CommandsCatalogFacts::from_value(&group("commands")),
            setup: SetupStatusFacts::from_value(&group("setup")),
            session_create: SessionCreateFacts::from_value(&group("session_create")),
            config_full: ConfigFullFacts::from_value(&group("config_full")),
            wake: WakeStartFacts::from_value(&group("wake")),
        }
    }
}

// --------------------------------------------------------------------------- #
// Typed verdicts (Serialize; field order == the real wire shape)
// --------------------------------------------------------------------------- #

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionCreateDescriptorVerdict {
    pub sources: Vec<String>,
    pub parameters: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RuntimeDescribeVerdict {
    pub instance_id: String,
    pub profile_id: String,
    pub authority_epoch: u64,
    pub capabilities: Vec<String>,
    pub session_create: SessionCreateDescriptorVerdict,
    /// Open payload; `null` when the skin engine failed to load (`events.py:35-48`).
    pub skin: Value,
    /// Boot CONTEXT (ready-frame handshake), NOT a `RuntimeDescribeResult` field.
    #[serde(skip_serializing)]
    pub session_authority: bool,
    /// Boot CONTEXT: composer model, NOT a `RuntimeDescribeResult` field.
    #[serde(skip_serializing)]
    pub model: String,
    /// Boot CONTEXT: toolset names, NOT a `RuntimeDescribeResult` field.
    #[serde(skip_serializing)]
    pub toolsets: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommandCatalogMetaVerdict {
    pub argument_mode: Option<String>,
    pub desktop: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desktop_subcommands: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommandCategoryVerdict {
    pub name: String,
    pub pairs: Vec<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CommandsCatalogVerdict {
    pub pairs: Vec<Vec<String>>,
    pub sub: Value,
    pub canon: Value,
    pub commands: Value,
    pub categories: Vec<CommandCategoryVerdict>,
    pub skills: Value,
    pub skill_count: usize,
    pub warning: String,
    pub plugin_discovery_error: String,
    pub plugin_commands: Value,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SetupStatusVerdict {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_configured: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ready: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub free_tier_account: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub free_tier_route: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub other_providers: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inference_provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ok: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retryable: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProjectedMessageVerdict {
    pub role: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionCreateVerdict {
    pub session_id: String,
    pub stored_session_id: String,
    pub message_count: usize,
    pub messages: Vec<ProjectedMessageVerdict>,
    pub info: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConfigFullVerdict {
    pub config: Value,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct WakeStartVerdict {
    pub started: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phrase: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_surface: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled_persisted: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capture: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame_length: Option<u64>,
}

/// A typed verdict for exactly one boot method. `untagged` keeps the JSON a plain result
/// object, byte-shaped like the real handler's return dict.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
// Wire-shape verdicts mirror the real RPC results field-for-field; boxing
// them would obscure that one-to-one mapping the parity fixtures pin.
#[allow(clippy::large_enum_variant)]
pub enum BootVerdict {
    RuntimeDescribe(RuntimeDescribeVerdict),
    CommandsCatalog(CommandsCatalogVerdict),
    SetupStatus(SetupStatusVerdict),
    SessionCreate(SessionCreateVerdict),
    ConfigFull(ConfigFullVerdict),
    WakeStart(WakeStartVerdict),
}

impl BootVerdict {
    /// Serialize the verdict as the JSON-RPC `result`. Every struct here is made of scalars,
    /// `Vec`, `Option` and `Value`, so serialization cannot fail; a failure yields null rather
    /// than panicking on a live path.
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

// --------------------------------------------------------------------------- #
// Typed errors and dispatch outcome
// --------------------------------------------------------------------------- #

/// Every way a boot method can decline to answer with a result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BootError {
    /// The requested method is not in the boot table — never fabricate a result.
    MethodNotFound(String),
    /// A required/mismatched parameter (`config.get` key, etc.).
    InvalidParams(String),
}

impl BootError {
    pub fn code(&self) -> i32 {
        match self {
            Self::MethodNotFound(_) => JSONRPC_METHOD_NOT_FOUND,
            Self::InvalidParams(_) => JSONRPC_INVALID_PARAMS,
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::MethodNotFound(method) => format!("Method not found: {method}"),
            Self::InvalidParams(detail) => format!("Invalid params: {detail}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BootOutcome {
    pub response: crate::gateway_transport::GatewayRpcResponse,
    pub error: Option<BootError>,
}

impl BootOutcome {
    pub fn is_method_not_found(&self) -> bool {
        matches!(self.error, Some(BootError::MethodNotFound(_)))
    }
}

// --------------------------------------------------------------------------- #
// Per-method pure decisions
// --------------------------------------------------------------------------- #

fn runtime_describe(
    facts: &BootFacts,
    _request: &GatewayRpcRequest,
) -> Result<BootVerdict, BootError> {
    let f = &facts.runtime;
    Ok(BootVerdict::RuntimeDescribe(RuntimeDescribeVerdict {
        instance_id: f.instance_id.clone(),
        profile_id: f.profile_id.clone(),
        authority_epoch: f.authority_epoch,
        capabilities: f.capabilities.clone(),
        session_create: SessionCreateDescriptorVerdict {
            sources: sorted_unique(f.session_create_sources.clone()),
            parameters: sorted_unique(f.session_create_parameters.clone()),
        },
        skin: f.skin.clone(),
        session_authority: f.session_authority,
        model: f.model.clone(),
        toolsets: f.toolsets.clone(),
    }))
}

/// Real `argument_mode` inference is `hermes_cli/commands.py:360-368`. The mirrored CLI
/// catalog has no `CommandDef.subcommands`, so the `mixed` branch is unreachable here; the
/// remaining rule is `null` for an empty hint and `text` for any non-empty hint.
fn infer_argument_mode(args_hint: &str) -> Option<String> {
    if args_hint.trim().is_empty() {
        None
    } else {
        Some("text".to_string())
    }
}

/// `/config` -> subcommand values from pipe patterns in `args_hint`
/// (`hermes_cli/commands.py:446-453`). Only lowercase pipe words are mirrored.
fn pipe_subcommands(args_hint: &str) -> Option<Vec<String>> {
    // `[a-z]+(?:\|[a-z]+)+` without a regex crate: the longest contiguous run of lowercase
    // letters and pipes that starts/ends with a letter (so `[on|off|later|status]` matches
    // `on|off|later|status`, while `<prompt>` and `session|` do not).
    let chars: Vec<char> = args_hint.chars().collect();
    let mut cursor = 0;
    let mut best: Option<Vec<String>> = None;
    while cursor < chars.len() {
        if !chars[cursor].is_ascii_lowercase() {
            cursor += 1;
            continue;
        }
        let start = cursor;
        while cursor < chars.len() && (chars[cursor].is_ascii_lowercase() || chars[cursor] == '|') {
            cursor += 1;
        }
        let run: String = chars[start..cursor].iter().collect();
        if run.contains('|') && !run.starts_with('|') && !run.ends_with('|') && !run.contains("||")
        {
            let parts: Vec<String> = run.split('|').map(str::to_owned).collect();
            if best
                .as_ref()
                .is_none_or(|current| parts.len() > current.len())
            {
                best = Some(parts);
            }
        }
    }
    best
}

fn commands_catalog(
    facts: &BootFacts,
    _request: &GatewayRpcRequest,
) -> Result<BootVerdict, BootError> {
    let f = &facts.commands;
    let mut pairs: Vec<Vec<String>> = Vec::new();
    let mut canon = Map::new();
    let mut commands = Map::new();
    let mut categories: Vec<CommandCategoryVerdict> = Vec::new();
    let mut sub = Map::new();

    for entry in &f.entries {
        let meta = CommandCatalogMetaVerdict {
            argument_mode: infer_argument_mode(&entry.args_hint),
            desktop: None,
            desktop_subcommands: None,
        };
        let meta_value = serde_json::to_value(&meta).unwrap_or(Value::Null);
        commands.insert(entry.name.clone(), meta_value.clone());
        for alias in &entry.aliases {
            commands.insert(alias.clone(), meta_value.clone());
        }
        if let Some(values) = pipe_subcommands(&entry.args_hint) {
            sub.insert(entry.name.clone(), json!(values));
        }
        if !entry.visible {
            continue;
        }
        canon.insert(entry.name.to_ascii_lowercase(), json!(entry.name));
        for alias in &entry.aliases {
            canon.insert(alias.to_ascii_lowercase(), json!(entry.name));
        }
        let pair = vec![entry.name.clone(), entry.description.clone()];
        pairs.push(pair.clone());
        match categories
            .iter_mut()
            .find(|category| category.name == entry.category)
        {
            Some(category) => category.pairs.push(pair),
            None => categories.push(CommandCategoryVerdict {
                name: entry.category.clone(),
                pairs: vec![pair],
            }),
        }
    }

    Ok(BootVerdict::CommandsCatalog(CommandsCatalogVerdict {
        pairs,
        sub: Value::Object(sub),
        canon: Value::Object(canon),
        commands: Value::Object(commands),
        categories,
        skills: json!({}),
        skill_count: 0,
        warning: f.warning.clone(),
        plugin_discovery_error: f.plugin_discovery_error.clone(),
        plugin_commands: json!({}),
    }))
}

fn setup_status(facts: &BootFacts, request: &GatewayRpcRequest) -> Result<BootVerdict, BootError> {
    let f = &facts.setup;
    // `params.profile`, not the fact's profile, is the requested scope. The fact carries the
    // caller's resolved answer so the core never touches the filesystem.
    let requested = request
        .params
        .get("profile")
        .and_then(Value::as_str)
        .unwrap_or(f.profile.as_str())
        .trim()
        .to_owned();

    if !requested.is_empty() && !f.profile_exists {
        // `tui_gateway/methods_config.py:365-367`: unknown profile is a RESULT, not an error.
        return Ok(BootVerdict::SetupStatus(SetupStatusVerdict {
            profile: Some(requested.clone()),
            ok: Some(false),
            error: Some(format!(
                "Profile '{requested}' does not exist on this backend."
            )),
            ..Default::default()
        }));
    }

    let mut verdict = SetupStatusVerdict {
        provider_configured: Some(f.provider_configured),
        ..Default::default()
    };
    if !requested.is_empty() {
        verdict.profile = Some(requested);
    }
    if f.record_present {
        // The boot bootstrap record (`methods_config.py:415-418`) is authoritative and
        // rides along with its failure fields.
        verdict.ready = Some(f.ready);
        verdict.free_tier_account = Some(f.free_tier_account);
        verdict.free_tier_route = Some(f.free_tier_route);
        verdict.other_providers = Some(f.other_providers);
        verdict.inference_provider = if f.inference_provider.is_empty() {
            None
        } else {
            Some(f.inference_provider.clone())
        };
        verdict.error_code = f.error_code.clone();
        verdict.error = f.error.clone();
        verdict.retryable = f.retryable;
        verdict.retry_after = f.retry_after;
    }
    Ok(BootVerdict::SetupStatus(verdict))
}

/// `tui_gateway/session_history.py:376-390` then `:297-373`: only the three roles are kept;
/// `text` is the alias of `content`; whitespace-only rows are dropped; `display_kind="hidden"`
/// is accepted into history but never projected onto the wire.
fn project_seed(rows: &[SeedMessageFact]) -> Vec<ProjectedMessageVerdict> {
    let mut out = Vec::new();
    for row in rows {
        if !matches!(row.role.as_str(), "user" | "assistant" | "system") {
            continue;
        }
        if row.display_kind.as_deref() == Some("hidden") {
            continue;
        }
        let content = match &row.content {
            Some(content) => Some(content.clone()),
            None => row.text.clone(),
        };
        if let Some(content) = content {
            if !content.trim().is_empty() {
                out.push(ProjectedMessageVerdict {
                    role: row.role.clone(),
                    text: content,
                });
            }
        }
    }
    out
}

fn session_create(
    facts: &BootFacts,
    _request: &GatewayRpcRequest,
) -> Result<BootVerdict, BootError> {
    let f = &facts.session_create;
    let messages = project_seed(&f.messages);
    Ok(BootVerdict::SessionCreate(SessionCreateVerdict {
        session_id: f.session_id.clone(),
        stored_session_id: f.stored_session_id.clone(),
        message_count: messages.len(),
        messages,
        info: f.info.clone(),
    }))
}

// -- config.get full: structural redaction, mirrored from the pinned Python -----------------

/// `hermes_cli/config.py:2729-2748` (the env-key non-secret suffix exceptions in
/// `:2735-2738` are leaf suffixes, so they apply here too).
pub fn is_secret_config_key(key: &str) -> bool {
    let leaf = key
        .rsplit('.')
        .next()
        .unwrap_or(key)
        .to_ascii_lowercase()
        .replace('-', "_");
    const EXACT: &[&str] = &[
        "api_key",
        "apikey",
        "key",
        "token",
        "access_token",
        "refresh_token",
        "id_token",
        "secret",
        "client_secret",
        "password",
        "passwd",
        "authorization",
        "private_key",
        "bearer",
        "jwt",
    ];
    const SUFFIXES: &[&str] = &[
        "_api_key",
        "_token",
        "_secret",
        "_password",
        "_key",
        "_access_key",
    ];
    const NON_SECRET_SUFFIXES: &[&str] = &["_url", "_host", "_user", "_id", "_domain", "_scheme"];
    if NON_SECRET_SUFFIXES
        .iter()
        .any(|suffix| leaf.ends_with(suffix))
    {
        return false;
    }
    EXACT.contains(&leaf.as_str()) || SUFFIXES.iter().any(|suffix| leaf.ends_with(suffix))
}

/// `agent/redact.py:931-939`: strip display control bytes, shorter-than-floor -> `***`,
/// otherwise first 4 / last 4 characters. Empty -> empty string.
pub fn mask_secret(value: &str) -> String {
    let stripped: String = value
        .chars()
        .filter(|c| !c.is_control() && *c != '\u{7f}')
        .collect();
    let chars: Vec<char> = stripped.chars().collect();
    if chars.is_empty() {
        return String::new();
    }
    if chars.len() < 12 {
        return "***".to_string();
    }
    let tail: String = chars[chars.len() - 4..].iter().collect();
    let head: String = chars[..4].iter().collect();
    format!("{head}...{tail}")
}

fn is_env_placeholder(text: &str) -> bool {
    let body = match text
        .strip_prefix("${")
        .and_then(|rest| rest.strip_suffix('}'))
    {
        Some(body) => body,
        None => return false,
    };
    let mut chars = body.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn maskable_text(value: &Value) -> String {
    match value {
        Value::Bool(_) => String::new(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => text.clone(),
        _ => String::new(),
    }
}

fn redact_config_value(value: &Value, depth: usize) -> Value {
    if depth > 20 {
        return value.clone();
    }
    match value {
        Value::Object(object) => {
            let mut out = Map::new();
            for (key, child) in object {
                let text = maskable_text(child);
                if is_secret_config_key(key) && !text.is_empty() && !is_env_placeholder(&text) {
                    out.insert(key.clone(), Value::String(mask_secret(&text)));
                } else {
                    out.insert(key.clone(), redact_config_value(child, depth + 1));
                }
            }
            Value::Object(out)
        }
        Value::Array(values) => Value::Array(
            values
                .iter()
                .map(|v| redact_config_value(v, depth + 1))
                .collect(),
        ),
        _ => value.clone(),
    }
}

/// `gateway/session_config.py:46-62`: allowlisted top-level keys, redaction, the local
/// `display.platforms.cli` overlay, and `voice` re-added AFTER redaction so the `record_key`
/// keybinding is not masked as if it were a credential.
pub fn project_full_config(raw: &Value) -> Value {
    let mut selected = Map::new();
    for key in [
        "display",
        "approvals",
        "paste_collapse_threshold",
        "paste_collapse_char_threshold",
    ] {
        if let Some(child) = raw.get(key) {
            selected.insert(key.to_string(), child.clone());
        }
    }
    let mut result = redact_config_value(&Value::Object(selected), 0);

    if let Some(local) = raw
        .get("display")
        .and_then(|display| display.get("platforms"))
        .and_then(|platforms| platforms.get("cli"))
        .filter(|local| local.is_object())
    {
        if let Some(display) = result.get_mut("display").and_then(Value::as_object_mut) {
            for key in ["show_reasoning", "runtime_footer"] {
                if let Some(value) = local.get(key).filter(|value| !value.is_null()) {
                    display.insert(key.to_string(), value.clone());
                }
            }
        }
    }

    let mut voice = Map::new();
    if let Some(raw_voice) = raw.get("voice").and_then(Value::as_object) {
        for key in ["record_key", "submit_mode"] {
            if let Some(value) = raw_voice.get(key) {
                voice.insert(key.to_string(), value.clone());
            }
        }
    }
    if let Some(object) = result.as_object_mut() {
        object.insert("voice".to_string(), Value::Object(voice));
    }
    json!({ "config": result })
}

fn config_get(facts: &BootFacts, request: &GatewayRpcRequest) -> Result<BootVerdict, BootError> {
    let key = request.params.get("key").and_then(Value::as_str);
    if key != Some("full") {
        return Err(BootError::InvalidParams(
            "config.get boot core serves only key 'full'".to_string(),
        ));
    }
    // `project_full_config` already wraps its result in the wire's `config`
    // key; ConfigFullVerdict carries that same key, so take the inner object.
    let projected = project_full_config(&facts.config_full.config);
    let config = projected.get("config").cloned().unwrap_or(projected);
    Ok(BootVerdict::ConfigFull(ConfigFullVerdict { config }))
}

/// `tui_gateway/methods_voice.py:555-613`, in the real refusal order. No listener is armed
/// and nothing is persisted: `persist` is only reported back as `enabled_persisted`.
fn wake_start(facts: &BootFacts, request: &GatewayRpcRequest) -> Result<BootVerdict, BootError> {
    let f = &facts.wake;
    let surface = request
        .params
        .get("surface")
        .and_then(Value::as_str)
        .unwrap_or("auto")
        .trim()
        .to_ascii_lowercase();
    let persist = request
        .params
        .get("persist")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let prefer_client = matches!(surface.as_str(), "gui" | "desktop")
        || request
            .params
            .get("client_capture")
            .and_then(Value::as_bool)
            .unwrap_or(false);
    let capture = if prefer_client {
        "client".to_string()
    } else {
        f.capture.clone()
    };

    if !f.available {
        return Ok(BootVerdict::WakeStart(WakeStartVerdict {
            started: false,
            reason: Some("unavailable".to_string()),
            hint: Some(f.hint.clone()),
            capture: Some(capture),
            ..Default::default()
        }));
    }

    let enabled_persisted = persist && !f.enabled;
    let enabled = f.enabled || enabled_persisted;
    if !f.surface_enabled {
        let reason = if enabled {
            "disabled_for_surface"
        } else {
            "disabled"
        };
        return Ok(BootVerdict::WakeStart(WakeStartVerdict {
            started: false,
            reason: Some(reason.to_string()),
            ..Default::default()
        }));
    }
    if f.owner_present {
        return Ok(BootVerdict::WakeStart(WakeStartVerdict {
            started: false,
            reason: Some("owned".to_string()),
            owner_surface: Some(f.owner_surface.clone()),
            ..Default::default()
        }));
    }

    Ok(BootVerdict::WakeStart(WakeStartVerdict {
        started: true,
        reason: None,
        phrase: Some(f.phrase.clone()),
        provider: Some(f.provider.clone()),
        owner_surface: Some(surface),
        enabled_persisted: Some(enabled_persisted),
        capture: Some(capture),
        sample_rate: Some(if f.sample_rate == 0 {
            16000
        } else {
            f.sample_rate
        }),
        frame_length: Some(if f.frame_length == 0 {
            1280
        } else {
            f.frame_length
        }),
        hint: None,
    }))
}

// --------------------------------------------------------------------------- #
// Method -> handler table and dispatch
// --------------------------------------------------------------------------- #

type Handler = fn(&BootFacts, &GatewayRpcRequest) -> Result<BootVerdict, BootError>;

const BOOT_METHODS: &[(&str, Handler)] = &[
    (METHOD_RUNTIME_DESCRIBE, runtime_describe),
    (METHOD_COMMANDS_CATALOG, commands_catalog),
    (METHOD_SETUP_STATUS, setup_status),
    (METHOD_SESSION_CREATE, session_create),
    (METHOD_CONFIG_GET, config_get),
    (METHOD_WAKE_START, wake_start),
];

/// All method names in table order. A listener can gate its boot burst on this list.
pub fn boot_method_names() -> Vec<&'static str> {
    BOOT_METHODS.iter().map(|(name, _)| *name).collect()
}

/// Decide one boot method's typed verdict. Anything outside the table is a typed
/// `MethodNotFound` — never a empty/fabricated result.
pub fn decide(
    facts: &BootFacts,
    method: &str,
    request: &GatewayRpcRequest,
) -> Result<BootVerdict, BootError> {
    let handler = BOOT_METHODS
        .iter()
        .find(|(name, _)| *name == method)
        .map(|(_, handler)| *handler);
    let Some(handler) = handler else {
        return Err(BootError::MethodNotFound(method.to_string()));
    };
    handler(facts, request)
}

/// Dispatch one validated request. The response is the ready-to-frame envelope from
/// `gateway_transport`, so a listener needs no second wire shape.
pub fn dispatch(facts: &BootFacts, request: &GatewayRpcRequest) -> BootOutcome {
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
        let empty = Value::Null;
        let facts = BootFacts::from_value(&json!({}));
        assert_eq!(facts, BootFacts::from_value(&empty));
        assert_eq!(facts.runtime.instance_id, "");
        assert_eq!(facts.runtime.authority_epoch, 0);
        assert!(facts.runtime.capabilities.is_empty());
        assert!(!facts.runtime.session_authority);
        assert!(facts.runtime.skin.is_null());
        assert!(facts.setup.profile.is_empty());
        assert!(facts.session_create.messages.is_empty());
        assert!(facts.config_full.config.is_null());
        assert_eq!(facts.wake.sample_rate, 0);
        let wake = WakeStartFacts::from_value(&empty);
        assert!(!wake.available);
        assert!(wake.owner_surface.is_empty());
    }

    #[test]
    fn set_derived_session_create_fields_are_sorted() {
        let facts = BootFacts {
            runtime: RuntimeDescribeFacts::from_value(&json!({
                "session_create_sources": ["tui", "acp", "tui"],
                "session_create_parameters": ["title", "source", "request_id"]
            })),
            ..Default::default()
        };
        let verdict = decide(
            &facts,
            METHOD_RUNTIME_DESCRIBE,
            &request(METHOD_RUNTIME_DESCRIBE, json!({})),
        )
        .expect("runtime.describe");
        let BootVerdict::RuntimeDescribe(describe) = verdict else {
            panic!("runtime.describe verdict");
        };
        assert_eq!(describe.session_create.sources, ["acp", "tui"]);
        assert_eq!(
            describe.session_create.parameters,
            ["request_id", "source", "title"]
        );
        // Context fields never leak onto the real wire shape.
        let wire = serde_json::to_value(&describe).expect("verdict serializes");
        assert!(wire.get("session_authority").is_none());
        assert!(wire.get("model").is_none());
    }

    #[test]
    fn config_full_masks_secrets_and_keeps_keybinding() {
        let cfg = json!({
            "display": {"skin": "default", "api_key": "abcdefghijklmnop"},
            "model": {"api_key": "must-not-appear"},
            "approvals": {"mode": "smart"},
            "voice": {"record_key": "ctrl+r", "api_key": "secret", "submit_mode": "enter"}
        });
        let projected = project_full_config(&cfg);
        let text = projected.to_string();
        assert!(!text.contains("abcdefghijklmnop"));
        assert!(!text.contains("must-not-appear"));
        assert!(!text.contains("secret"));
        assert_eq!(projected["config"]["display"]["api_key"], "abcd...mnop");
        assert_eq!(projected["config"]["voice"]["record_key"], "ctrl+r");
        assert_eq!(projected["config"]["voice"]["submit_mode"], "enter");
        assert!(projected["config"].get("model").is_none());
        assert!(projected["config"]["voice"].get("api_key").is_none());
    }

    #[test]
    fn unknown_method_is_typed_method_not_found() {
        let outcome = dispatch(&BootFacts::default(), &request("bogus.method", json!({})));
        assert!(outcome.is_method_not_found());
        assert_eq!(
            outcome.response.error.as_ref().map(|e| e.code),
            Some(-32601)
        );
        assert!(outcome.response.result.is_none());
    }
}
