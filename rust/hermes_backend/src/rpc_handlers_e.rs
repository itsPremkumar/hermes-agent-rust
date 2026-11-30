// Batch E JSON-RPC handlers: session history/title/status, profiles, model,
// onboarding/setup and a small set of safe catalog reads.
//
// This module owns thirty catalog methods that none of batches A-D owns. It is
// a pure dispatch layer over injected facts and closures: it opens no socket,
// reads no clock, environment, config file, profile home or credential store,
// and it never fabricates a catalog, a session row or a success value.
//
// Fail-closed rules, in dispatch order:
//   1. a method outside METHOD_NAMES_E is a typed -32601;
//   2. every owned method requires a non-empty injected bound profile;
//   3. an explicit profile parameter that disagrees with the bound profile is
//      refused (no fall back to a launch profile);
//   4. a missing injected read fact or write seam is a typed NO_BACKING refusal;
//   5. a refused write seam is a typed REFUSED refusal;
//   6. a name lookup that misses is a typed NOT_FOUND refusal.
//
// Results are projections of injected typed facts only. Write results are
// allowlisted field-by-field: a submitted key, token or value can never be
// echoed through a result or an error message.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::gateway_boot::{is_secret_config_key, mask_secret};
use crate::gateway_transport::{
    GatewayRpcRequest, GatewayRpcResponse, JSONRPC_INVALID_PARAMS, error_envelope,
    method_not_found_envelope, success_envelope,
};

// ---------------------------------------------------------------------------
// Method names (table keys; the parent gates its branch on this slice)
// ---------------------------------------------------------------------------

pub const METHOD_SESSION_HISTORY: &str = "session.history";
pub const METHOD_SESSION_TITLE: &str = "session.title";
pub const METHOD_SESSION_STATUS: &str = "session.status";
pub const METHOD_SESSION_ACTIVE_LIST: &str = "session.active_list";
pub const METHOD_SESSION_MOST_RECENT: &str = "session.most_recent";
pub const METHOD_SESSION_EVENTS_STATS: &str = "session.events.stats";
pub const METHOD_SESSION_CONTEXT_BREAKDOWN: &str = "session.context_breakdown";
pub const METHOD_SESSION_USAGE: &str = "session.usage";
pub const METHOD_SESSION_SET_HIDDEN: &str = "session.set_hidden";
pub const METHOD_SESSION_SAVE: &str = "session.save";
pub const METHOD_SESSION_ARCHIVE: &str = "session.archive";
pub const METHOD_SESSION_CLOSE: &str = "session.close";
pub const METHOD_SESSION_CWD_SET: &str = "session.cwd.set";
pub const METHOD_SESSION_WORKSPACE_MOVE: &str = "session.workspace.move";
pub const METHOD_SESSION_UNDO: &str = "session.undo";
pub const METHOD_PROFILES_DESCRIBE: &str = "profiles.describe";
pub const METHOD_PROFILES_GET_ASSET: &str = "profiles.get_asset";
pub const METHOD_PROFILES_CONFIGURE: &str = "profiles.configure";
pub const METHOD_PROFILES_SET_ASSET: &str = "profiles.set_asset";
pub const METHOD_MODEL_DISCONNECT: &str = "model.disconnect";
pub const METHOD_MODEL_SAVE_KEY: &str = "model.save_key";
pub const METHOD_ONBOARDING_STATE: &str = "onboarding.state";
pub const METHOD_ONBOARDING_START: &str = "onboarding.start";
pub const METHOD_ONBOARDING_SKIP: &str = "onboarding.skip";
pub const METHOD_ONBOARDING_SET_RUN: &str = "onboarding.set_run";
pub const METHOD_SETUP_STATUS: &str = "setup.status";
pub const METHOD_MACHINE_FACTS: &str = "machine.facts";
pub const METHOD_PROJECT_FACTS: &str = "project.facts";
pub const METHOD_I18N_LANGUAGES: &str = "i18n.languages";
pub const METHOD_AGENTS_LIST: &str = "agents.list";

// Every method this module owns, in dispatch-table order.
pub const METHOD_NAMES_E: &[&str] = &[
    METHOD_SESSION_HISTORY,
    METHOD_SESSION_TITLE,
    METHOD_SESSION_STATUS,
    METHOD_SESSION_ACTIVE_LIST,
    METHOD_SESSION_MOST_RECENT,
    METHOD_SESSION_EVENTS_STATS,
    METHOD_SESSION_CONTEXT_BREAKDOWN,
    METHOD_SESSION_USAGE,
    METHOD_SESSION_SET_HIDDEN,
    METHOD_SESSION_SAVE,
    METHOD_SESSION_ARCHIVE,
    METHOD_SESSION_CLOSE,
    METHOD_SESSION_CWD_SET,
    METHOD_SESSION_WORKSPACE_MOVE,
    METHOD_SESSION_UNDO,
    METHOD_PROFILES_DESCRIBE,
    METHOD_PROFILES_GET_ASSET,
    METHOD_PROFILES_CONFIGURE,
    METHOD_PROFILES_SET_ASSET,
    METHOD_MODEL_DISCONNECT,
    METHOD_MODEL_SAVE_KEY,
    METHOD_ONBOARDING_STATE,
    METHOD_ONBOARDING_START,
    METHOD_ONBOARDING_SKIP,
    METHOD_ONBOARDING_SET_RUN,
    METHOD_SETUP_STATUS,
    METHOD_MACHINE_FACTS,
    METHOD_PROJECT_FACTS,
    METHOD_I18N_LANGUAGES,
    METHOD_AGENTS_LIST,
];

// ---------------------------------------------------------------------------
// Typed refusal codes
// ---------------------------------------------------------------------------

pub const RPC_E_NO_BACKING: i32 = -32111;
pub const RPC_E_UNBOUND_PROFILE: i32 = -32112;
pub const RPC_E_PROFILE_MISMATCH: i32 = -32113;
pub const RPC_E_REFUSED: i32 = -32114;
pub const RPC_E_NOT_FOUND: i32 = -32115;

// ---------------------------------------------------------------------------
// Injected facts
// ---------------------------------------------------------------------------

// A host-owned write seam. The closure receives the method name, the bound
// profile and the validated params; the returned value is projected through an
// allowlist before it can reach the wire. `Err` is always mapped to a fixed
// refusal message, so a backing service cannot leak a secret through an error.
pub type WriteSeamE = Box<dyn Fn(&str, &str, &Value) -> Result<Value, String> + Send + Sync>;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HistoryRowE {
    #[serde(default)]
    pub seq: u64,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionStatusE {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub title: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EventStatsE {
    #[serde(default)]
    pub delivered: u64,
    #[serde(default)]
    pub dropped: u64,
    #[serde(default)]
    pub queued: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ContextBreakdownE {
    #[serde(default)]
    pub system_tokens: u64,
    #[serde(default)]
    pub tool_tokens: u64,
    #[serde(default)]
    pub message_tokens: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageE {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
}

// Read-only session facts. Every Option is an explicit "no backing" signal.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionFactsE {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub history: Option<Vec<HistoryRowE>>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub status: Option<SessionStatusE>,
    #[serde(default)]
    pub active: Option<Vec<String>>,
    #[serde(default)]
    pub most_recent: Option<String>,
    #[serde(default)]
    pub event_stats: Option<EventStatsE>,
    #[serde(default)]
    pub context: Option<ContextBreakdownE>,
    #[serde(default)]
    pub usage: Option<UsageE>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProfileDescriptionE {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub provider: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProfileAssetE {
    #[serde(default)]
    pub profile: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub mime: String,
    #[serde(default)]
    pub size: u64,
}

// No asset bytes, path or home directory is ever injected into this struct.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProfileFactsE {
    #[serde(default)]
    pub descriptions: Option<Vec<ProfileDescriptionE>>,
    #[serde(default)]
    pub assets: Option<Vec<ProfileAssetE>>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OnboardingStateE {
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub step: String,
    #[serde(default)]
    pub run_id: String,
    #[serde(default)]
    pub complete: bool,
}

// Status booleans only: no credential value is part of this fact bundle.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SetupStatusE {
    #[serde(default)]
    pub profile: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub profile_exists: bool,
    #[serde(default)]
    pub provider_configured: bool,
    #[serde(default)]
    pub credentials_present: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FactEntryE {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub value: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentRowE {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
}

// Everything batch E reads. Nothing here is derived at call time.
#[derive(Default)]
pub struct RpcFactsE {
    // The profile this connection is bound to. None, empty or whitespace closes
    // every method; it never falls back to a launch profile.
    pub bound_profile: Option<String>,
    pub sessions: Option<SessionFactsE>,
    pub profiles: Option<ProfileFactsE>,
    pub onboarding: Option<OnboardingStateE>,
    pub setup: Option<SetupStatusE>,
    pub machine_facts: Option<Vec<FactEntryE>>,
    pub project_facts: Option<Vec<FactEntryE>>,
    pub languages: Option<Vec<String>>,
    pub agents: Option<Vec<AgentRowE>>,
    // Side-effecting seams. Absent means the operation is not enabled here.
    pub session_write: Option<WriteSeamE>,
    pub profile_write: Option<WriteSeamE>,
    pub model_write: Option<WriteSeamE>,
    pub onboarding_write: Option<WriteSeamE>,
}

// ---------------------------------------------------------------------------
// Refusals and gates
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RefusalE {
    InvalidParams,
    NoBacking(&'static str),
    UnboundProfile,
    ProfileMismatch,
    Refused(&'static str),
    NotFound,
}

impl RefusalE {
    fn code(self) -> i32 {
        match self {
            Self::InvalidParams => JSONRPC_INVALID_PARAMS,
            Self::NoBacking(_) => RPC_E_NO_BACKING,
            Self::UnboundProfile => RPC_E_UNBOUND_PROFILE,
            Self::ProfileMismatch => RPC_E_PROFILE_MISMATCH,
            Self::Refused(_) => RPC_E_REFUSED,
            Self::NotFound => RPC_E_NOT_FOUND,
        }
    }

    fn message(self) -> String {
        match self {
            Self::InvalidParams => "Invalid params".to_string(),
            Self::NoBacking(what) => format!("missing backing: {what}"),
            Self::UnboundProfile => "profile is not bound to this connection".to_string(),
            Self::ProfileMismatch => "request targets a different profile".to_string(),
            Self::Refused(what) => format!("write refused by backing: {what}"),
            Self::NotFound => "requested entry was not found".to_string(),
        }
    }
}

fn refuse(id: &Value, refusal: RefusalE) -> GatewayRpcResponse {
    error_envelope(id, refusal.code(), &refusal.message())
}

fn need<T>(value: Option<T>, what: &'static str) -> Result<T, RefusalE> {
    value.ok_or(RefusalE::NoBacking(what))
}

fn bound_profile(facts: &RpcFactsE) -> &str {
    facts.bound_profile.as_deref().unwrap_or("").trim()
}

fn bound_gate(facts: &RpcFactsE, request: &GatewayRpcRequest) -> Result<(), RefusalE> {
    let bound = bound_profile(facts);
    if bound.is_empty() {
        return Err(RefusalE::UnboundProfile);
    }
    for key in ["profile", "profile_id"] {
        if let Some(requested) = request.params.get(key).and_then(Value::as_str) {
            let requested = requested.trim();
            if !requested.is_empty() && requested != bound {
                return Err(RefusalE::ProfileMismatch);
            }
        }
    }
    Ok(())
}

fn require_name(request: &GatewayRpcRequest) -> Result<String, RefusalE> {
    request
        .params
        .get("name")
        .or_else(|| request.params.get("asset"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .ok_or(RefusalE::InvalidParams)
}

// ---------------------------------------------------------------------------
// Safe projections
// ---------------------------------------------------------------------------

fn redacted_fact(entry: &FactEntryE) -> Value {
    let value = if is_secret_config_key(&entry.name) {
        mask_secret(&entry.value)
    } else {
        entry.value.clone()
    };
    json!({ "name": entry.name.clone(), "value": value })
}

fn description_row(row: &ProfileDescriptionE) -> Value {
    json!({
        "name": row.name.clone(),
        "display_name": row.display_name.clone(),
        "model": row.model.clone(),
        "provider": row.provider.clone(),
    })
}

fn asset_row(row: &ProfileAssetE) -> Value {
    json!({
        "profile": row.profile.clone(),
        "name": row.name.clone(),
        "kind": row.kind.clone(),
        "mime": row.mime.clone(),
        "size": row.size,
    })
}

// Copy only metadata fields out of a write seam result. Credential-shaped keys
// (value, api_key, key, token, secret, payload, path, ...) are never copied,
// so a submitted secret cannot be reflected back on the wire.
const SAFE_WRITE_FIELDS: &[&str] = &[
    "session_id",
    "id",
    "name",
    "status",
    "state",
    "title",
    "step",
    "run_id",
    "asset",
    "kind",
    "revision",
    "generation",
    "updated",
    "applied",
];

fn safe_write_result(raw: &Value, method: &str, profile: &str) -> Value {
    let mut out = Map::new();
    let _ = out.insert(
        "ok".to_string(),
        json!(raw.get("ok").and_then(Value::as_bool).unwrap_or(true)),
    );
    let _ = out.insert("method".to_string(), json!(method));
    let _ = out.insert("profile".to_string(), json!(profile));
    for key in SAFE_WRITE_FIELDS {
        if let Some(value) = raw.get(*key) {
            let _ = out.insert((*key).to_string(), value.clone());
        }
    }
    Value::Object(out)
}

fn run_write(
    facts: &RpcFactsE,
    request: &GatewayRpcRequest,
    method: &'static str,
    seam: Option<&WriteSeamE>,
    what: &'static str,
) -> Result<Value, RefusalE> {
    let seam = need(seam, what)?;
    let profile = bound_profile(facts).to_string();
    let raw = seam(method, &profile, &request.params).map_err(|_| RefusalE::Refused(what))?;
    Ok(safe_write_result(&raw, method, &profile))
}

// ---------------------------------------------------------------------------
// Per-method handlers
// ---------------------------------------------------------------------------

fn session_history_e(facts: &RpcFactsE, _request: &GatewayRpcRequest) -> Result<Value, RefusalE> {
    let bundle = need(facts.sessions.as_ref(), "session store")?;
    let rows = need(bundle.history.as_ref(), "session history")?;
    let history = rows
        .iter()
        .map(|row| {
            json!({
                "seq": row.seq,
                "role": row.role.clone(),
                "text": row.text.clone(),
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({ "session_id": bundle.session_id.clone(), "history": history }))
}

fn session_title_e(facts: &RpcFactsE, _request: &GatewayRpcRequest) -> Result<Value, RefusalE> {
    let bundle = need(facts.sessions.as_ref(), "session store")?;
    let title = need(bundle.title.as_ref(), "session title")?;
    Ok(json!({ "session_id": bundle.session_id.clone(), "title": title.clone() }))
}

fn session_status_e(facts: &RpcFactsE, _request: &GatewayRpcRequest) -> Result<Value, RefusalE> {
    let bundle = need(facts.sessions.as_ref(), "session store")?;
    let status = need(bundle.status.as_ref(), "session status")?;
    Ok(json!({
        "session_id": status.session_id.clone(),
        "state": status.state.clone(),
        "title": status.title.clone(),
    }))
}

fn session_active_list_e(
    facts: &RpcFactsE,
    _request: &GatewayRpcRequest,
) -> Result<Value, RefusalE> {
    let bundle = need(facts.sessions.as_ref(), "session store")?;
    let active = need(bundle.active.as_ref(), "active session list")?;
    Ok(json!({ "sessions": active }))
}

fn session_most_recent_e(
    facts: &RpcFactsE,
    _request: &GatewayRpcRequest,
) -> Result<Value, RefusalE> {
    let bundle = need(facts.sessions.as_ref(), "session store")?;
    let id = need(bundle.most_recent.as_ref(), "most recent session")?;
    Ok(json!({ "session_id": id }))
}

fn session_events_stats_e(
    facts: &RpcFactsE,
    _request: &GatewayRpcRequest,
) -> Result<Value, RefusalE> {
    let bundle = need(facts.sessions.as_ref(), "session store")?;
    let stats = need(bundle.event_stats.as_ref(), "session event stats")?;
    Ok(json!({
        "delivered": stats.delivered,
        "dropped": stats.dropped,
        "queued": stats.queued,
    }))
}

fn session_context_breakdown_e(
    facts: &RpcFactsE,
    _request: &GatewayRpcRequest,
) -> Result<Value, RefusalE> {
    let bundle = need(facts.sessions.as_ref(), "session store")?;
    let context = need(bundle.context.as_ref(), "session context breakdown")?;
    Ok(json!({
        "system_tokens": context.system_tokens,
        "tool_tokens": context.tool_tokens,
        "message_tokens": context.message_tokens,
    }))
}

fn session_usage_e(facts: &RpcFactsE, _request: &GatewayRpcRequest) -> Result<Value, RefusalE> {
    let bundle = need(facts.sessions.as_ref(), "session store")?;
    let usage = need(bundle.usage.as_ref(), "session usage")?;
    Ok(json!({
        "input_tokens": usage.input_tokens,
        "output_tokens": usage.output_tokens,
    }))
}

fn session_set_hidden_e(facts: &RpcFactsE, request: &GatewayRpcRequest) -> Result<Value, RefusalE> {
    run_write(
        facts,
        request,
        METHOD_SESSION_SET_HIDDEN,
        facts.session_write.as_ref(),
        "session write",
    )
}

fn session_save_e(facts: &RpcFactsE, request: &GatewayRpcRequest) -> Result<Value, RefusalE> {
    run_write(
        facts,
        request,
        METHOD_SESSION_SAVE,
        facts.session_write.as_ref(),
        "session write",
    )
}

fn session_archive_e(facts: &RpcFactsE, request: &GatewayRpcRequest) -> Result<Value, RefusalE> {
    run_write(
        facts,
        request,
        METHOD_SESSION_ARCHIVE,
        facts.session_write.as_ref(),
        "session write",
    )
}

fn session_close_e(facts: &RpcFactsE, request: &GatewayRpcRequest) -> Result<Value, RefusalE> {
    run_write(
        facts,
        request,
        METHOD_SESSION_CLOSE,
        facts.session_write.as_ref(),
        "session write",
    )
}

fn session_cwd_set_e(facts: &RpcFactsE, request: &GatewayRpcRequest) -> Result<Value, RefusalE> {
    run_write(
        facts,
        request,
        METHOD_SESSION_CWD_SET,
        facts.session_write.as_ref(),
        "session write",
    )
}

fn session_workspace_move_e(
    facts: &RpcFactsE,
    request: &GatewayRpcRequest,
) -> Result<Value, RefusalE> {
    run_write(
        facts,
        request,
        METHOD_SESSION_WORKSPACE_MOVE,
        facts.session_write.as_ref(),
        "session write",
    )
}

fn session_undo_e(facts: &RpcFactsE, request: &GatewayRpcRequest) -> Result<Value, RefusalE> {
    run_write(
        facts,
        request,
        METHOD_SESSION_UNDO,
        facts.session_write.as_ref(),
        "session write",
    )
}

fn profiles_describe_e(facts: &RpcFactsE, request: &GatewayRpcRequest) -> Result<Value, RefusalE> {
    let bundle = need(facts.profiles.as_ref(), "profile store")?;
    let rows = need(bundle.descriptions.as_ref(), "profile descriptions")?;
    let name = require_name(request)?;
    let row = rows
        .iter()
        .find(|row| row.name == name)
        .ok_or(RefusalE::NotFound)?;
    Ok(description_row(row))
}

fn profiles_get_asset_e(facts: &RpcFactsE, request: &GatewayRpcRequest) -> Result<Value, RefusalE> {
    let bundle = need(facts.profiles.as_ref(), "profile store")?;
    let rows = need(bundle.assets.as_ref(), "profile assets")?;
    let name = require_name(request)?;
    let row = rows
        .iter()
        .find(|row| row.name == name && row.profile == bound_profile(facts))
        .ok_or(RefusalE::NotFound)?;
    Ok(asset_row(row))
}

fn profiles_configure_e(facts: &RpcFactsE, request: &GatewayRpcRequest) -> Result<Value, RefusalE> {
    run_write(
        facts,
        request,
        METHOD_PROFILES_CONFIGURE,
        facts.profile_write.as_ref(),
        "profile write",
    )
}

fn profiles_set_asset_e(facts: &RpcFactsE, request: &GatewayRpcRequest) -> Result<Value, RefusalE> {
    run_write(
        facts,
        request,
        METHOD_PROFILES_SET_ASSET,
        facts.profile_write.as_ref(),
        "profile write",
    )
}

fn model_disconnect_e(facts: &RpcFactsE, request: &GatewayRpcRequest) -> Result<Value, RefusalE> {
    run_write(
        facts,
        request,
        METHOD_MODEL_DISCONNECT,
        facts.model_write.as_ref(),
        "model write",
    )
}

fn model_save_key_e(facts: &RpcFactsE, request: &GatewayRpcRequest) -> Result<Value, RefusalE> {
    run_write(
        facts,
        request,
        METHOD_MODEL_SAVE_KEY,
        facts.model_write.as_ref(),
        "model write",
    )
}

fn onboarding_state_e(facts: &RpcFactsE, _request: &GatewayRpcRequest) -> Result<Value, RefusalE> {
    let state = need(facts.onboarding.as_ref(), "onboarding state")?;
    Ok(json!({
        "state": state.state.clone(),
        "step": state.step.clone(),
        "run_id": state.run_id.clone(),
        "complete": state.complete,
    }))
}

fn onboarding_start_e(facts: &RpcFactsE, request: &GatewayRpcRequest) -> Result<Value, RefusalE> {
    run_write(
        facts,
        request,
        METHOD_ONBOARDING_START,
        facts.onboarding_write.as_ref(),
        "onboarding write",
    )
}

fn onboarding_skip_e(facts: &RpcFactsE, request: &GatewayRpcRequest) -> Result<Value, RefusalE> {
    run_write(
        facts,
        request,
        METHOD_ONBOARDING_SKIP,
        facts.onboarding_write.as_ref(),
        "onboarding write",
    )
}

fn onboarding_set_run_e(facts: &RpcFactsE, request: &GatewayRpcRequest) -> Result<Value, RefusalE> {
    run_write(
        facts,
        request,
        METHOD_ONBOARDING_SET_RUN,
        facts.onboarding_write.as_ref(),
        "onboarding write",
    )
}

fn setup_status_e(facts: &RpcFactsE, _request: &GatewayRpcRequest) -> Result<Value, RefusalE> {
    let status = need(facts.setup.as_ref(), "setup status")?;
    Ok(json!({
        "profile": status.profile.clone(),
        "state": status.state.clone(),
        "profile_exists": status.profile_exists,
        "provider_configured": status.provider_configured,
        "credentials_present": status.credentials_present,
    }))
}

fn machine_facts_e(facts: &RpcFactsE, _request: &GatewayRpcRequest) -> Result<Value, RefusalE> {
    let rows = need(facts.machine_facts.as_ref(), "machine facts")?;
    Ok(json!({ "facts": rows.iter().map(redacted_fact).collect::<Vec<_>>() }))
}

fn project_facts_e(facts: &RpcFactsE, _request: &GatewayRpcRequest) -> Result<Value, RefusalE> {
    let rows = need(facts.project_facts.as_ref(), "project facts")?;
    Ok(json!({ "facts": rows.iter().map(redacted_fact).collect::<Vec<_>>() }))
}

fn i18n_languages_e(facts: &RpcFactsE, _request: &GatewayRpcRequest) -> Result<Value, RefusalE> {
    let rows = need(facts.languages.as_ref(), "language catalog")?;
    Ok(json!({ "languages": rows }))
}

fn agents_list_e(facts: &RpcFactsE, _request: &GatewayRpcRequest) -> Result<Value, RefusalE> {
    let rows = need(facts.agents.as_ref(), "agent catalog")?;
    let agents = rows
        .iter()
        .map(|row| {
            json!({
                "name": row.name.clone(),
                "description": row.description.clone(),
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({ "agents": agents }))
}

// ---------------------------------------------------------------------------
// Table-driven dispatch
// ---------------------------------------------------------------------------

type HandlerE = fn(&RpcFactsE, &GatewayRpcRequest) -> Result<Value, RefusalE>;

const METHOD_TABLE_E: &[(&str, HandlerE)] = &[
    (METHOD_SESSION_HISTORY, session_history_e),
    (METHOD_SESSION_TITLE, session_title_e),
    (METHOD_SESSION_STATUS, session_status_e),
    (METHOD_SESSION_ACTIVE_LIST, session_active_list_e),
    (METHOD_SESSION_MOST_RECENT, session_most_recent_e),
    (METHOD_SESSION_EVENTS_STATS, session_events_stats_e),
    (
        METHOD_SESSION_CONTEXT_BREAKDOWN,
        session_context_breakdown_e,
    ),
    (METHOD_SESSION_USAGE, session_usage_e),
    (METHOD_SESSION_SET_HIDDEN, session_set_hidden_e),
    (METHOD_SESSION_SAVE, session_save_e),
    (METHOD_SESSION_ARCHIVE, session_archive_e),
    (METHOD_SESSION_CLOSE, session_close_e),
    (METHOD_SESSION_CWD_SET, session_cwd_set_e),
    (METHOD_SESSION_WORKSPACE_MOVE, session_workspace_move_e),
    (METHOD_SESSION_UNDO, session_undo_e),
    (METHOD_PROFILES_DESCRIBE, profiles_describe_e),
    (METHOD_PROFILES_GET_ASSET, profiles_get_asset_e),
    (METHOD_PROFILES_CONFIGURE, profiles_configure_e),
    (METHOD_PROFILES_SET_ASSET, profiles_set_asset_e),
    (METHOD_MODEL_DISCONNECT, model_disconnect_e),
    (METHOD_MODEL_SAVE_KEY, model_save_key_e),
    (METHOD_ONBOARDING_STATE, onboarding_state_e),
    (METHOD_ONBOARDING_START, onboarding_start_e),
    (METHOD_ONBOARDING_SKIP, onboarding_skip_e),
    (METHOD_ONBOARDING_SET_RUN, onboarding_set_run_e),
    (METHOD_SETUP_STATUS, setup_status_e),
    (METHOD_MACHINE_FACTS, machine_facts_e),
    (METHOD_PROJECT_FACTS, project_facts_e),
    (METHOD_I18N_LANGUAGES, i18n_languages_e),
    (METHOD_AGENTS_LIST, agents_list_e),
];

// Dispatch one validated request. An unowned method is a typed -32601; an owned
// method with an unbound or foreign profile, missing backing, a refused write or
// a missing name is a typed application error. No branch fabricates a value.
pub fn dispatch_e(facts: &RpcFactsE, request: &GatewayRpcRequest) -> GatewayRpcResponse {
    let handler = METHOD_TABLE_E
        .iter()
        .find(|(name, _)| *name == request.method)
        .map(|(_, handler)| *handler);
    let Some(handler) = handler else {
        return method_not_found_envelope(&request.id, &request.method);
    };
    let outcome = (|| {
        bound_gate(facts, request)?;
        handler(facts, request)
    })();
    match outcome {
        Ok(result) => success_envelope(&request.id, result),
        Err(refusal) => refuse(&request.id, refusal),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway_transport::JSONRPC_METHOD_NOT_FOUND;
    use std::sync::{Arc, Mutex};

    const SECRET: &str = "sk-E-DO-NOT-LEAK-9988776655";

    fn request(method: &str, params: Value) -> GatewayRpcRequest {
        GatewayRpcRequest {
            jsonrpc: "2.0".to_string(),
            id: json!(1),
            method: method.to_string(),
            params,
        }
    }

    fn ok_seam() -> WriteSeamE {
        Box::new(
            |method: &str, profile: &str, params: &Value| -> Result<Value, String> {
                Ok(json!({
                    "ok": true,
                    "method": method,
                    "profile": profile,
                    "session_id": "s-1",
                    "id": "row-1",
                    "name": "alice",
                    "status": "applied",
                    "state": "active",
                    "title": "A title",
                    "step": "done",
                    "run_id": "run-1",
                    "asset": "avatar",
                    "kind": "image",
                    "revision": 4,
                    "generation": 2,
                    "updated": true,
                    "applied": true,
                    "value": params.get("value").cloned().unwrap_or(Value::Null),
                    "api_key": params.get("api_key").cloned().unwrap_or(Value::Null),
                    "key": SECRET,
                    "token": SECRET,
                    "secret": SECRET,
                    "path": "/secret/home/profile",
                }))
            },
        )
    }

    fn happy_facts() -> RpcFactsE {
        RpcFactsE {
            bound_profile: Some("alice".to_string()),
            sessions: Some(SessionFactsE {
                session_id: "s-1".to_string(),
                history: Some(vec![HistoryRowE {
                    seq: 1,
                    role: "user".to_string(),
                    text: "hello".to_string(),
                }]),
                title: Some("A title".to_string()),
                status: Some(SessionStatusE {
                    session_id: "s-1".to_string(),
                    state: "active".to_string(),
                    title: "A title".to_string(),
                }),
                active: Some(vec!["s-1".to_string()]),
                most_recent: Some("s-1".to_string()),
                event_stats: Some(EventStatsE {
                    delivered: 3,
                    dropped: 0,
                    queued: 1,
                }),
                context: Some(ContextBreakdownE {
                    system_tokens: 10,
                    tool_tokens: 20,
                    message_tokens: 30,
                }),
                usage: Some(UsageE {
                    input_tokens: 11,
                    output_tokens: 22,
                }),
            }),
            profiles: Some(ProfileFactsE {
                descriptions: Some(vec![ProfileDescriptionE {
                    name: "alice".to_string(),
                    display_name: "Alice".to_string(),
                    model: "test-model".to_string(),
                    provider: "nous".to_string(),
                }]),
                assets: Some(vec![ProfileAssetE {
                    profile: "alice".to_string(),
                    name: "avatar".to_string(),
                    kind: "image".to_string(),
                    mime: "image/png".to_string(),
                    size: 42,
                }]),
            }),
            onboarding: Some(OnboardingStateE {
                state: "idle".to_string(),
                step: "none".to_string(),
                run_id: "run-1".to_string(),
                complete: false,
            }),
            setup: Some(SetupStatusE {
                profile: "alice".to_string(),
                state: "ready".to_string(),
                profile_exists: true,
                provider_configured: true,
                credentials_present: true,
            }),
            machine_facts: Some(vec![
                FactEntryE {
                    name: "os".to_string(),
                    value: "win32".to_string(),
                },
                FactEntryE {
                    name: "api_key".to_string(),
                    value: SECRET.to_string(),
                },
            ]),
            project_facts: Some(vec![FactEntryE {
                name: "root".to_string(),
                value: "project".to_string(),
            }]),
            languages: Some(vec!["en".to_string(), "fr".to_string()]),
            agents: Some(vec![AgentRowE {
                name: "builder".to_string(),
                description: "Builds".to_string(),
            }]),
            session_write: Some(ok_seam()),
            profile_write: Some(ok_seam()),
            model_write: Some(ok_seam()),
            onboarding_write: Some(ok_seam()),
        }
    }

    // A param set with credential-shaped values and a matching bound profile.
    fn params_for(method: &str) -> Value {
        let mut params = Map::new();
        let name = if method == METHOD_PROFILES_GET_ASSET {
            "avatar"
        } else {
            "alice"
        };
        let _ = params.insert("profile".to_string(), json!("alice"));
        let _ = params.insert("name".to_string(), json!(name));
        let _ = params.insert("api_key".to_string(), json!(SECRET));
        let _ = params.insert("value".to_string(), json!(SECRET));
        let _ = params.insert("token".to_string(), json!(SECRET));
        let _ = params.insert("secret".to_string(), json!(SECRET));
        Value::Object(params)
    }

    fn code(response: &GatewayRpcResponse) -> i32 {
        response.error.as_ref().expect("expected an error").code
    }

    fn wire(response: &GatewayRpcResponse) -> String {
        serde_json::to_string(response).expect("response serializes")
    }

    #[test]
    fn method_table_is_complete_unique_and_matches_the_public_list() {
        assert_eq!(METHOD_NAMES_E.len(), 30);
        assert_eq!(METHOD_TABLE_E.len(), METHOD_NAMES_E.len());
        let mut seen = Vec::new();
        for (name, _) in METHOD_TABLE_E {
            assert!(METHOD_NAMES_E.contains(name), "{name} absent from the list");
            assert!(!seen.contains(name), "{name} duplicated in the table");
            seen.push(*name);
        }
        for name in METHOD_NAMES_E {
            assert!(seen.contains(name), "{name} absent from the table");
        }
    }

    #[test]
    fn every_owned_method_has_a_happy_path_from_injected_facts() {
        let facts = happy_facts();
        for method in METHOD_NAMES_E {
            let response = dispatch_e(&facts, &request(method, params_for(method)));
            assert!(response.error.is_none(), "{method}: {}", wire(&response));
            assert!(response.result.is_some(), "{method} had no result");
        }
    }

    #[test]
    fn happy_path_results_come_from_the_injected_values() {
        let facts = happy_facts();
        let history = dispatch_e(&facts, &request(METHOD_SESSION_HISTORY, json!({})));
        assert_eq!(
            history.result.as_ref().unwrap()["history"][0]["seq"],
            json!(1)
        );
        let title = dispatch_e(&facts, &request(METHOD_SESSION_TITLE, json!({})));
        assert_eq!(title.result.as_ref().unwrap()["title"], json!("A title"));
        let described = dispatch_e(
            &facts,
            &request(METHOD_PROFILES_DESCRIBE, json!({ "name": "alice" })),
        );
        assert_eq!(
            described.result.as_ref().unwrap()["model"],
            json!("test-model")
        );
        let asset = dispatch_e(
            &facts,
            &request(METHOD_PROFILES_GET_ASSET, json!({ "name": "avatar" })),
        );
        assert_eq!(asset.result.as_ref().unwrap()["size"], json!(42));
        let state = dispatch_e(&facts, &request(METHOD_ONBOARDING_STATE, json!({})));
        assert_eq!(state.result.as_ref().unwrap()["step"], json!("none"));
        let setup = dispatch_e(&facts, &request(METHOD_SETUP_STATUS, json!({})));
        assert_eq!(
            setup.result.as_ref().unwrap()["profile_exists"],
            json!(true)
        );
        let langs = dispatch_e(&facts, &request(METHOD_I18N_LANGUAGES, json!({})));
        assert_eq!(langs.result.as_ref().unwrap()["languages"][0], json!("en"));
    }

    #[test]
    fn every_owned_method_refuses_when_the_profile_is_unbound() {
        let mut facts = happy_facts();
        facts.bound_profile = None;
        for method in METHOD_NAMES_E {
            let response = dispatch_e(&facts, &request(method, params_for(method)));
            assert_eq!(code(&response), RPC_E_UNBOUND_PROFILE, "{method}");
            assert!(response.result.is_none(), "{method}");
        }
        facts.bound_profile = Some("   ".to_string());
        let blank = dispatch_e(&facts, &request(METHOD_SESSION_TITLE, json!({})));
        assert_eq!(code(&blank), RPC_E_UNBOUND_PROFILE);
    }

    #[test]
    fn foreign_profile_is_refused_before_any_backing_is_touched() {
        let calls = Arc::new(Mutex::new(0usize));
        let counter = Arc::clone(&calls);
        let mut facts = happy_facts();
        facts.model_write = Some(Box::new(move |_, _, _| -> Result<Value, String> {
            *counter.lock().expect("lock") += 1;
            Ok(json!({ "ok": true }))
        }));
        let response = dispatch_e(
            &facts,
            &request(
                METHOD_MODEL_SAVE_KEY,
                json!({ "profile": "bob", "api_key": SECRET }),
            ),
        );
        assert_eq!(code(&response), RPC_E_PROFILE_MISMATCH);
        assert_eq!(*calls.lock().expect("lock"), 0);
    }

    #[test]
    fn every_owned_method_refuses_when_backing_is_missing() {
        let mut facts = happy_facts();
        facts.sessions = None;
        facts.profiles = None;
        facts.onboarding = None;
        facts.setup = None;
        facts.machine_facts = None;
        facts.project_facts = None;
        facts.languages = None;
        facts.agents = None;
        facts.session_write = None;
        facts.profile_write = None;
        facts.model_write = None;
        facts.onboarding_write = None;
        for method in METHOD_NAMES_E {
            let response = dispatch_e(&facts, &request(method, params_for(method)));
            assert_eq!(code(&response), RPC_E_NO_BACKING, "{method}");
            assert!(response.result.is_none(), "{method}");
        }
    }

    #[test]
    fn missing_individual_read_facts_fail_closed() {
        let mut facts = happy_facts();
        let sessions = facts.sessions.take().expect("sessions");
        facts.sessions = Some(SessionFactsE {
            history: None,
            ..sessions.clone()
        });
        let response = dispatch_e(&facts, &request(METHOD_SESSION_HISTORY, json!({})));
        assert_eq!(code(&response), RPC_E_NO_BACKING);

        facts.sessions = Some(SessionFactsE {
            title: None,
            ..sessions.clone()
        });
        let response = dispatch_e(&facts, &request(METHOD_SESSION_TITLE, json!({})));
        assert_eq!(code(&response), RPC_E_NO_BACKING);

        facts.sessions = Some(SessionFactsE {
            usage: None,
            ..sessions
        });
        let response = dispatch_e(&facts, &request(METHOD_SESSION_USAGE, json!({})));
        assert_eq!(code(&response), RPC_E_NO_BACKING);
    }

    #[test]
    fn refused_writes_are_typed_and_never_echo_the_secret() {
        let mut facts = happy_facts();
        facts.model_write = Some(Box::new(
            |_method: &str, _profile: &str, _params: &Value| -> Result<Value, String> {
                Err(format!("refused with {SECRET}"))
            },
        ));
        let response = dispatch_e(
            &facts,
            &request(
                METHOD_MODEL_SAVE_KEY,
                json!({ "api_key": SECRET, "value": SECRET }),
            ),
        );
        assert_eq!(code(&response), RPC_E_REFUSED);
        assert!(!wire(&response).contains(SECRET), "error echoed the secret");
    }

    #[test]
    fn no_method_echoes_a_submitted_or_injected_secret() {
        let facts = happy_facts();
        for method in METHOD_NAMES_E {
            let response = dispatch_e(&facts, &request(method, params_for(method)));
            assert!(
                !wire(&response).contains(SECRET),
                "{method} leaked a secret: {}",
                wire(&response)
            );
            let result = response.result.as_ref().expect("result");
            for banned in [
                "value", "key", "api_key", "token", "secret", "path", "payload",
            ] {
                assert!(
                    result.get(banned).is_none(),
                    "{method} reflected the {banned} field"
                );
            }
        }
    }

    #[test]
    fn unknown_names_are_typed_not_found() {
        let facts = happy_facts();
        for (method, name) in [
            (METHOD_PROFILES_DESCRIBE, "no-such-profile"),
            (METHOD_PROFILES_GET_ASSET, "no-such-asset"),
        ] {
            let response = dispatch_e(&facts, &request(method, json!({ "name": name })));
            assert_eq!(code(&response), RPC_E_NOT_FOUND, "{method}");
        }
    }

    #[test]
    fn a_missing_name_is_invalid_params() {
        let facts = happy_facts();
        for method in [METHOD_PROFILES_DESCRIBE, METHOD_PROFILES_GET_ASSET] {
            let response = dispatch_e(&facts, &request(method, json!({})));
            assert_eq!(code(&response), JSONRPC_INVALID_PARAMS, "{method}");
        }
    }

    #[test]
    fn unowned_method_is_method_not_found() {
        let response = dispatch_e(&happy_facts(), &request("bogus.method", json!({})));
        assert_eq!(code(&response), JSONRPC_METHOD_NOT_FOUND);
        assert!(response.result.is_none());
    }
}
