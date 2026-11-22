//! Typed JSON-RPC 2.0 request dispatcher.
//!
//! The wire types here mirror the golden fixtures generated from the Python
//! `tui_gateway.contracts` source of truth. Method validation uses the frozen
//! 262-method catalog (`crate::rpc_methods::METHODS`).
//!
//! A deterministic set of catalog methods has real handlers registered in
//! [`HANDLERS`] (each entry is documented there with its exact catalog name).
//! Their results come only from the mirrored catalogs, from a documented real
//! Rust capability, from the golden `rpc_batch_b.json` / `rpc_batch_c.json` /
//! `rpc_batch_d.json` / `rpc_batch_e.json` / `rpc_batch_f.json` /
//! `rpc_batch_g.json` / `rpc_batch_h.json` / `rpc_batch_i.json` /
//! `rpc_batch_j.json` / `rpc_batch_k.json` / `rpc_batch_l.json` /
//! `rpc_batch_m.json` / `rpc_batch_n.json` / `rpc_batch_o.json` /
//! `rpc_batch_p.json` / `rpc_batch_q.json` / `rpc_batch_r.json` /
//! `rpc_batch_s.json` / `rpc_batch_t.json` / `rpc_batch_u.json` fixtures generated from the pinned
//! Python Pydantic result models, or from the
//! caller-injected [`RpcContext`] session/agent facts —
//! never from fabricated data. Every other catalog method resolves to
//! [`DispatchOutcome::NotImplemented`]; unknown
//! methods resolve to [`DispatchOutcome::UnknownMethod`].
//!
//! Catalog-only handlers use the original [`dispatch`] entry point. Handlers
//! that need live facts are reached through [`dispatch_with_context`]; calling
//! them through [`dispatch`] deliberately reports `NotImplemented` rather than
//! inventing an empty session registry.

use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::backend_catalogs::TOOLSETS;
use crate::catalog_query::config_key_type;
use crate::cli_catalog::{COMMANDS, SUBCOMMANDS};
use crate::config_keys::CONFIG_KEYS;
use crate::rpc_methods::METHODS;
use crate::tool_schemas::TOOL_SCHEMAS;

/// Standard JSON-RPC 2.0 "method not found" code.
pub const METHOD_NOT_FOUND_CODE: i32 = -32601;

/// Implementation-defined code (from the JSON-RPC reserved -32000..-32099
/// range) used for a catalog method that has no handler registered yet.
pub const METHOD_NOT_IMPLEMENTED_CODE: i32 = -32004;

/// Python `tui_gateway.session_registry._sess_nowait` domain code for a
/// session-scoped RPC whose `session_id` is no longer live.
pub const SESSION_NOT_FOUND_CODE: i32 = 4001;

/// JSON-RPC 2.0 request envelope (golden wire shape).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcRequest {
    pub jsonrpc: String,
    pub id: Option<Value>,
    pub method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

/// JSON-RPC 2.0 response envelope (golden wire shape).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcResponse {
    pub jsonrpc: String,
    pub id: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

/// JSON-RPC 2.0 error object (golden wire shape).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// Outcome of dispatching a request.
#[derive(Debug, Clone, PartialEq)]
pub enum DispatchOutcome {
    /// A registered handler produced a result.
    Handled(Value),
    /// The method is absent from the frozen catalog.
    UnknownMethod,
    /// The method is in the catalog but has no handler registered yet (or
    /// needs a context the caller did not supply).
    NotImplemented(String),
    /// A registered handler rejected the request with a Python-domain error.
    Error(RpcError),
}

/// A synchronous handler for one catalog method that needs no runtime facts.
pub type PlainHandler = fn(&RpcRequest) -> Value;

/// A synchronous handler that resolves against injected session/agent facts.
pub type ContextHandler = fn(&RpcRequest, &RpcContext) -> Result<Value, RpcError>;

/// The two kinds of registered handler. Both are table-driven; the variant
/// records whether [`dispatch_with_context`] is required.
#[derive(Clone, Copy)]
pub enum Handler {
    Plain(PlainHandler),
    WithContext(ContextHandler),
}

// ── injected session/agent facts ───────────────────────────────────────────────────────────────
// Each row mirrors a Pydantic result model from `tui_gateway/contracts`. Field
// order and explicit-null serialization match `model_dump_json(by_alias=True)`
// (pinned byte-for-byte by `gen_rpc_session_fixtures.py`).

/// Mirror of `tui_gateway/contracts/sessions.py::SessionListRow`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionListRow {
    pub id: String,
    pub resolved_id: Option<String>,
    pub title: String,
    pub preview: String,
    pub started_at: f64,
    pub message_count: i64,
    pub live_message_count: Option<i64>,
    pub source: String,
    #[serde(rename = "_lineage_root_id")]
    pub lineage_root_id: Option<String>,
}

/// Mirror of `tui_gateway/contracts/sessions.py::SessionActiveItem`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActiveSessionItem {
    pub current: bool,
    pub id: String,
    pub last_active: f64,
    pub message_count: i64,
    pub model: String,
    pub preview: String,
    pub session_key: String,
    pub source: Option<String>,
    pub started_at: f64,
    pub status: String,
    pub title: String,
}

/// Mirror of `tui_gateway/contracts/sessions.py::SessionMostRecentResult`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MostRecentSession {
    pub session_id: Option<String>,
    pub title: Option<String>,
    pub started_at: Option<f64>,
    pub source: Option<String>,
}

/// One live-session status rendering, keyed by the RPC `session_id`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionStatusFact {
    pub session_id: String,
    pub output: String,
}

/// Mirror of `tui_gateway/contracts/tools_commands.py::AgentProcessRow`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentProcessRow {
    pub session_id: String,
    pub command: String,
    pub status: String,
    pub uptime: i64,
}

/// Runtime facts injected by the Rust session registry. Empty by default: a
/// handler can only ever return rows the caller actually supplied.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RpcContext {
    pub session_summaries: Vec<SessionListRow>,
    pub active_sessions: Vec<ActiveSessionItem>,
    pub most_recent: Option<MostRecentSession>,
    pub session_statuses: Vec<SessionStatusFact>,
    pub agent_processes: Vec<AgentProcessRow>,
}

/// Serialize a typed row without unwrapping: a serialization failure is a
/// real internal error, not a panic.
fn to_value<T: Serialize>(value: &T) -> Result<Value, RpcError> {
    serde_json::to_value(value).map_err(|err| RpcError {
        code: -32603,
        message: "internal error".to_string(),
        data: Some(json!({ "detail": err.to_string() })),
    })
}

/// Read a string parameter from the request envelope. Missing or non-string
/// params resolve to `None` so a handler can report "not found" deterministically.
fn param_str<'a>(req: &'a RpcRequest, key: &str) -> Option<&'a str> {
    req.params.as_ref()?.get(key)?.as_str()
}

// ── tool-catalog methods ───────────────────────────────────────────────────────────────────────
// Catalog names (from method_names.json): tools.list, tools.show, toolsets.list.

/// `tools.list` — every mirrored tool name from `TOOL_SCHEMAS`, in catalog order.
fn tools_list(_req: &RpcRequest) -> Value {
    let tools: Vec<&str> = TOOL_SCHEMAS.iter().map(|(name, _)| *name).collect();
    json!({ "tools": tools })
}

/// `tools.show` — each mirrored tool's compact JSON schema, parsed into a typed
/// value. The schema bytes are generated and validated by `gen_tool_schemas.py`.
fn tools_show(_req: &RpcRequest) -> Value {
    let tools: Vec<Value> = TOOL_SCHEMAS
        .iter()
        .map(|(name, schema)| {
            let parsed: Value =
                serde_json::from_str(schema).expect("mirrored tool schema is valid JSON");
            json!({ "name": name, "schema": parsed })
        })
        .collect();
    let count = tools.len();
    json!({ "tools": tools, "count": count })
}

/// `toolsets.list` — the mirrored toolset-to-tools mapping from `TOOLSETS`.
fn toolsets_list(_req: &RpcRequest) -> Value {
    let toolsets: Vec<Value> = TOOLSETS
        .iter()
        .map(|(name, tools)| json!({ "name": name, "tools": tools }))
        .collect();
    json!({ "toolsets": toolsets })
}

// ── config read methods ────────────────────────────────────────────────────────────────────────
// Catalog names: config.get, config.show. (config.set is a write — not served.)

/// `config.get` — resolve the `key` param against the 1,141-key mirrored
/// catalog and return its default's JSON type, or a deterministic not-found.
fn config_get(req: &RpcRequest) -> Value {
    let key = param_str(req, "key").unwrap_or("");
    match config_key_type(key) {
        Some(kind) => json!({ "key": key, "type": kind, "found": true }),
        None => json!({ "key": key, "type": Value::Null, "found": false }),
    }
}

/// `config.show` — the full mirrored config-key catalog as (key, type) rows.
fn config_show(_req: &RpcRequest) -> Value {
    let keys: Vec<Value> = CONFIG_KEYS
        .iter()
        .map(|(key, kind)| json!({ "key": key, "type": kind }))
        .collect();
    let count = keys.len();
    json!({ "config_keys": keys, "count": count })
}

// ── command catalog methods ────────────────────────────────────────────────────────────────────
// Catalog names: commands.catalog, command.resolve.

/// `commands.catalog` — mirrored top-level subcommands and slash-command rows
/// from `cli_catalog`.
fn commands_catalog(_req: &RpcRequest) -> Value {
    let subcommands: Vec<&str> = SUBCOMMANDS.to_vec();
    let commands: Vec<Value> = COMMANDS
        .iter()
        .map(
            |(name, category, aliases, args, cli_only, gateway_only, config_gate)| {
                json!({
                    "name": name,
                    "category": category,
                    "aliases": aliases,
                    "args": args,
                    "cli_only": cli_only,
                    "gateway_only": gateway_only,
                    "config_gate": config_gate,
                })
            },
        )
        .collect();
    json!({ "subcommands": subcommands, "commands": commands })
}

/// `command.resolve` — resolve the `name` param against the mirrored slash
/// registry (by canonical name or alias) and then the subcommand list. A
/// subcommand has no category in the mirror, so its category is null.
fn command_resolve(req: &RpcRequest) -> Value {
    let name = param_str(req, "name").unwrap_or("");
    if let Some(cmd) = COMMANDS
        .iter()
        .find(|cmd| cmd.0 == name || cmd.2.contains(&name))
    {
        json!({ "name": name, "canonical": cmd.0, "category": cmd.1, "found": true })
    } else if SUBCOMMANDS.contains(&name) {
        json!({ "name": name, "canonical": name, "category": Value::Null, "found": true })
    } else {
        json!({
            "name": name,
            "canonical": Value::Null,
            "category": Value::Null,
            "found": false,
        })
    }
}

// ── client capability probe ────────────────────────────────────────────────────────────────────
// Catalog name: client.capabilities.

/// `client.capabilities` — the Rust transport's real capabilities.
///
/// `hermes_contracts` deliberately has no dependency on `hermes_backend` or
/// `hermes_providers`, so these are documented snapshots of the native surface,
/// not invented features:
///   * tools — `hermes_backend/src/tools.rs::Registry::builtin` registers exactly
///     `current_time`, `echo`, `read_file`, `write_file`, `hermes_home` (5).
///   * cli_commands — `hermes_backend/src/cli.rs::dispatch` serves exactly
///     `version`, `status`, `tools`, `sessions`, `help`, `config` (6).
///   * codecs — `hermes_providers` ships `chat_completions` and
///     `anthropic_messages` (`ApiMode` in transport.rs) plus the `codex`
///     codec (codex.rs).
///
/// The Rust transport implements no server→client requests, so no such feature
/// is advertised here.
fn client_capabilities(_req: &RpcRequest) -> Value {
    let tools = [
        "current_time",
        "echo",
        "read_file",
        "write_file",
        "hermes_home",
    ];
    let cli_commands = ["version", "status", "tools", "sessions", "help", "config"];
    let codecs = ["chat_completions", "anthropic_messages", "codex"];
    json!({
        "tools": tools,
        "cli_commands": cli_commands,
        "codecs": codecs,
    })
}

// ── session / agent read methods (F6-RPC-A) ────────────────────────────────────────────────────
// Catalog names: session.list, session.active_list, session.most_recent,
// session.status, agents.list. Every row comes from `RpcContext`; no handler
// mints a session. Wire shapes are pinned by `gen_rpc_session_fixtures.py`.

/// `session.list` — stored human-facing session summaries, in injected order.
fn session_list(_req: &RpcRequest, ctx: &RpcContext) -> Result<Value, RpcError> {
    Ok(json!({ "sessions": to_value(&ctx.session_summaries)? }))
}

/// `session.active_list` — live sessions in this process, in injected order.
fn session_active_list(_req: &RpcRequest, ctx: &RpcContext) -> Result<Value, RpcError> {
    Ok(json!({ "sessions": to_value(&ctx.active_sessions)? }))
}

/// `session.most_recent` — the caller's most-recent row, or the Python contract's
/// all-null "none" shape (`SessionMostRecentResult(session_id=None)`).
fn session_most_recent(_req: &RpcRequest, ctx: &RpcContext) -> Result<Value, RpcError> {
    match &ctx.most_recent {
        Some(row) => to_value(row),
        None => to_value(&MostRecentSession {
            session_id: None,
            title: None,
            started_at: None,
            source: None,
        }),
    }
}

/// `session.status` — the rendered `/status` text supplied by the caller for
/// this `session_id`; a missing id produces Python's exact 4001 error (no `data`).
fn session_status(req: &RpcRequest, ctx: &RpcContext) -> Result<Value, RpcError> {
    let session_id = param_str(req, "session_id").unwrap_or("");
    match ctx
        .session_statuses
        .iter()
        .find(|fact| fact.session_id == session_id)
    {
        Some(fact) => Ok(json!({ "output": fact.output.clone() })),
        None => Err(RpcError {
            code: SESSION_NOT_FOUND_CODE,
            message: "session not found".to_string(),
            data: None,
        }),
    }
}

/// `agents.list` — registry-wide background process summaries, in injected order.
fn agents_list(_req: &RpcRequest, ctx: &RpcContext) -> Result<Value, RpcError> {
    Ok(json!({ "processes": to_value(&ctx.agent_processes)? }))
}

// ── read-only methods (F6-RPC-B) ───────────────────────────────────────────────────────────────
// Catalog names: ping, gateway.capabilities, i18n.languages, mcp.catalog,
// approval.pending, usage.bars, session.usage, plugins.list, onboarding.state,
// process.list.
//
// Each payload is pinned byte-for-byte by `rpc_batch_b.json`, generated from the
// pinned Python Pydantic result models (`gen_rpc_batch_b_fixtures.py`). The
// static methods mirror Python's real build/install-tree constants; the stateful
// ones mirror the canonical empty / fail-open / zero result that Python's
// contracts emit when no live fact exists. Live accounts, approvals, plugins,
// processes and usage stay Python-only — nothing here invents runtime state.

/// Parsed golden payloads, keyed by exact catalog method name. `serde_json`'s
/// `preserve_order` feature keeps the Python `model_dump_json` field order, so
/// every handler returns the recorded wire bytes unchanged.
static BATCH_B_RESULTS: OnceLock<Value> = OnceLock::new();

fn batch_b_result(method: &str) -> Value {
    let results = BATCH_B_RESULTS.get_or_init(|| {
        match serde_json::from_str::<Value>(include_str!(
            "../../../migration/fixtures/contracts/rpc_batch_b.json"
        )) {
            Ok(parsed) => parsed,
            Err(_) => json!({}),
        }
    });
    results.get(method).cloned().unwrap_or(Value::Null)
}

/// `ping` — the cheapest liveness probe: Python's `PingResult(pong=True)`.
fn ping(_req: &RpcRequest) -> Value {
    batch_b_result("ping")
}

/// `gateway.capabilities` — the real build constant `PER_SESSION_EXCLUSIVE_SUBMIT`.
fn gateway_capabilities(_req: &RpcRequest) -> Value {
    batch_b_result("gateway.capabilities")
}

/// `i18n.languages` — the bundled language picker list from a clean Hermes home.
fn i18n_languages(_req: &RpcRequest) -> Value {
    batch_b_result("i18n.languages")
}

/// `mcp.catalog` — the curated MCP presets with a clean profile's installed/enabled state.
fn mcp_catalog(_req: &RpcRequest) -> Value {
    batch_b_result("mcp.catalog")
}

/// `approval.pending` — no approvals waiting on this transport.
fn approval_pending(_req: &RpcRequest) -> Value {
    batch_b_result("approval.pending")
}

/// `usage.bars` — the documented fail-open `UsageModel(available=False)` wire.
fn usage_bars(_req: &RpcRequest) -> Value {
    batch_b_result("usage.bars")
}

/// `session.usage` — the zeroed `SessionUsageResult` wire (no metered turn yet).
fn session_usage(_req: &RpcRequest) -> Value {
    batch_b_result("session.usage")
}

/// `plugins.list` — a process with no loaded plugins.
fn plugins_list(_req: &RpcRequest) -> Value {
    batch_b_result("plugins.list")
}

/// `onboarding.state` — no onboarding run pending and no stored run id.
fn onboarding_state(_req: &RpcRequest) -> Value {
    batch_b_result("onboarding.state")
}

/// `process.list` — no tracked child processes.
fn process_list(_req: &RpcRequest) -> Value {
    batch_b_result("process.list")
}

// ── more read-only methods (F6-RPC-C) ───────────────────────────────────────────────────────────
// Catalog names: billing.state, delegation.status, i18n.catalog,
// mcp.servers.list, pet.info.meta, plugins.catalog.lookup, session.events.stats,
// shared_metrics.status, spawn_tree.list, subscription.state, vault.list,
// verification.status.
//
// Each payload is pinned byte-for-byte by `rpc_batch_c.json`, generated from
// the pinned Python Pydantic result models (`gen_rpc_batch_c_fixtures.py`) by
// calling the real Python handlers against a fresh temporary Hermes home. The
// probe inputs select the deterministic clean-home / fail-open / zero-state
// snapshot; no live account, install id, session or plugin state is invented.

/// Parsed golden payloads, keyed by exact catalog method name. `serde_json`'s
/// `preserve_order` feature keeps the Python `model_dump_json` field order, so
/// every handler returns the recorded wire bytes unchanged.
static BATCH_C_RESULTS: OnceLock<Value> = OnceLock::new();

fn batch_c_result(method: &str) -> Value {
    let results = BATCH_C_RESULTS.get_or_init(|| {
        match serde_json::from_str::<Value>(include_str!(
            "../../../migration/fixtures/contracts/rpc_batch_c.json"
        )) {
            Ok(parsed) => parsed,
            Err(_) => json!({}),
        }
    });
    results.get(method).cloned().unwrap_or(Value::Null)
}

/// `billing.state` — the fail-open, logged-out billing snapshot for a clean profile.
fn billing_state(_req: &RpcRequest) -> Value {
    batch_c_result("billing.state")
}

/// `delegation.status` — no active children, spawn unpaused, default limits.
fn delegation_status(_req: &RpcRequest) -> Value {
    batch_c_result("delegation.status")
}

/// `i18n.catalog` — an unknown language id resolves to `en` with an empty overlay layer.
fn i18n_catalog(_req: &RpcRequest) -> Value {
    batch_c_result("i18n.catalog")
}

/// `mcp.servers.list` — a clean profile has no configured MCP servers.
fn mcp_servers_list(_req: &RpcRequest) -> Value {
    batch_c_result("mcp.servers.list")
}

/// `pet.info.meta` — pets disabled on a clean profile.
fn pet_info_meta(_req: &RpcRequest) -> Value {
    batch_c_result("pet.info.meta")
}

/// `plugins.catalog.lookup` — no `name` param produces the `invalid_name` fail-open result.
fn plugins_catalog_lookup(_req: &RpcRequest) -> Value {
    batch_c_result("plugins.catalog.lookup")
}

/// `session.events.stats` — zeroed event-store counters and the documented limits.
fn session_events_stats(_req: &RpcRequest) -> Value {
    batch_c_result("session.events.stats")
}

/// `shared_metrics.status` — no consent recorded in a clean profile.
fn shared_metrics_status(_req: &RpcRequest) -> Value {
    batch_c_result("shared_metrics.status")
}

/// `spawn_tree.list` — no spawn tree stored under a clean home.
fn spawn_tree_list(_req: &RpcRequest) -> Value {
    batch_c_result("spawn_tree.list")
}

/// `subscription.state` — the fail-open, logged-out personal subscription snapshot.
fn subscription_state(_req: &RpcRequest) -> Value {
    batch_c_result("subscription.state")
}

/// `vault.list` — no vault items stored under a clean home.
fn vault_list(_req: &RpcRequest) -> Value {
    batch_c_result("vault.list")
}

/// `verification.status` — verification disabled on a clean profile.
fn verification_status(_req: &RpcRequest) -> Value {
    batch_c_result("verification.status")
}

// ── further read-only methods (F6-RPC-D) ─────────────────────────────────────────────────────────
// Catalog names: billing.charge_status, complete.path, complete.slash,
// free_tier.status, learning.detail, learning.frames, pet.cells,
// pet.generate.status, pet.info, projects.list, subagent.roster, vault.sources.
//
// Each payload is pinned byte-for-byte by `rpc_batch_d.json`, generated from the
// pinned Python Pydantic result models (`gen_rpc_batch_d_fixtures.py`) by
// calling the real Python handlers against a fresh temporary Hermes home. The
// probe inputs select the deterministic clean-home / fail-open / empty snapshot;
// no host-specific machine facts, live accounts, sessions, install ids, cwd,
// or plugin state is invented. Host-dependent, stateful and mutating methods
// stay Python-only.

/// Parsed golden payloads, keyed by exact catalog method name. `serde_json`'s
/// `preserve_order` feature keeps the Python `model_dump_json` field order, so
/// every handler returns the recorded wire bytes unchanged.
static BATCH_D_RESULTS: OnceLock<Value> = OnceLock::new();

fn batch_d_result(method: &str) -> Value {
    let results = BATCH_D_RESULTS.get_or_init(|| {
        match serde_json::from_str::<Value>(include_str!(
            "../../../migration/fixtures/contracts/rpc_batch_d.json"
        )) {
            Ok(parsed) => parsed,
            Err(_) => json!({}),
        }
    });
    results.get(method).cloned().unwrap_or(Value::Null)
}

/// `billing.charge_status` — no charge id produces the `invalid_charge_id` fail-open result.
fn billing_charge_status(_req: &RpcRequest) -> Value {
    batch_d_result("billing.charge_status")
}

/// `complete.path` — an empty prefix yields no path/@-reference completions.
fn complete_path(_req: &RpcRequest) -> Value {
    batch_d_result("complete.path")
}

/// `complete.slash` — an empty prefix yields no slash/skill completions.
fn complete_slash(_req: &RpcRequest) -> Value {
    batch_d_result("complete.slash")
}

/// `free_tier.status` — a clean profile has the free tier disabled.
fn free_tier_status(_req: &RpcRequest) -> Value {
    batch_d_result("free_tier.status")
}

/// `learning.detail` — an empty slug produces the skill-not-found fail-open result.
fn learning_detail(_req: &RpcRequest) -> Value {
    batch_d_result("learning.detail")
}

/// `learning.frames` — the zeroed `/journey` timeline frames for a clean home.
fn learning_frames(_req: &RpcRequest) -> Value {
    batch_d_result("learning.frames")
}

/// `pet.cells` — pets disabled on a clean profile: an all-null cell result.
fn pet_cells(_req: &RpcRequest) -> Value {
    batch_d_result("pet.cells")
}

/// `pet.generate.status` — generation backend availability on a clean profile.
fn pet_generate_status(_req: &RpcRequest) -> Value {
    batch_d_result("pet.generate.status")
}

/// `pet.info` — no active pet: the all-null sprite/renderer info result.
fn pet_info(_req: &RpcRequest) -> Value {
    batch_d_result("pet.info")
}

/// `projects.list` — a clean profile has no projects and no active id.
fn projects_list(_req: &RpcRequest) -> Value {
    batch_d_result("projects.list")
}

/// `subagent.roster` — no delegated children under a clean home.
fn subagent_roster(_req: &RpcRequest) -> Value {
    batch_d_result("subagent.roster")
}

/// `vault.sources` — the static source list with clean-home install state.
fn vault_sources(_req: &RpcRequest) -> Value {
    batch_d_result("vault.sources")
}

// ── yet more read-only methods (F6-RPC-E) ────────────────────────────────────────────────────────
// Catalog names: billing.auto_reload, billing.charge, billing.keep_going_on_credits,
// cron.manage, display.thumbnail, free_tier.ack_notice, free_tier.claim_nudge,
// groups.list, image.render, learning.delete, learning.edit, mcp.servers.status,
// subscription.change, subscription.preview, subscription.upgrade.
//
// Each payload is pinned byte-for-byte by `rpc_batch_e.json`, generated from the
// pinned Python Pydantic result models (`gen_rpc_batch_e_fixtures.py`) by calling
// the real Python handlers against a fresh temporary Hermes home. The probe
// inputs select the deterministic clean-home / fail-open / empty snapshot; host
// lookups (room store, thumbnail framebuffer, wall-clock timestamp, inline-image
// mode) are pinned to fixed clean-home values. No install id, cwd, process
// epoch, live account, session or host fact is invented. Stateful, host-dependent
// and mutating methods stay Python-only.

/// Parsed golden payloads, keyed by exact catalog method name. `serde_json`'s
/// `preserve_order` feature keeps the Python `model_dump_json` field order, so
/// every handler returns the recorded wire bytes unchanged.
static BATCH_E_RESULTS: OnceLock<Value> = OnceLock::new();

fn batch_e_result(method: &str) -> Value {
    let results = BATCH_E_RESULTS.get_or_init(|| {
        match serde_json::from_str::<Value>(include_str!(
            "../../../migration/fixtures/contracts/rpc_batch_e.json"
        )) {
            Ok(parsed) => parsed,
            Err(_) => json!({}),
        }
    });
    results.get(method).cloned().unwrap_or(Value::Null)
}

/// `billing.auto_reload` — no threshold/top_up_amount gives the documented
/// `invalid_request` fail-open wire.
fn billing_auto_reload(_req: &RpcRequest) -> Value {
    batch_e_result("billing.auto_reload")
}

/// `billing.charge` — no amount_usd gives the `invalid_request` fail-open wire.
fn billing_charge(_req: &RpcRequest) -> Value {
    batch_e_result("billing.charge")
}

/// `billing.keep_going_on_credits` — no enabled bool gives the `invalid_request`
/// fail-open wire.
fn billing_keep_going_on_credits(_req: &RpcRequest) -> Value {
    batch_e_result("billing.keep_going_on_credits")
}

/// `cron.manage` — the default list action sees zero jobs on a clean home.
fn cron_manage(_req: &RpcRequest) -> Value {
    batch_e_result("cron.manage")
}

/// `display.thumbnail` — no display running: null frame, no suppression reason.
fn display_thumbnail(_req: &RpcRequest) -> Value {
    batch_e_result("display.thumbnail")
}

/// `free_tier.ack_notice` — no notice acknowledged on a clean home.
fn free_tier_ack_notice(_req: &RpcRequest) -> Value {
    batch_e_result("free_tier.ack_notice")
}

/// `free_tier.claim_nudge` — no nudge claimed on a clean home.
fn free_tier_claim_nudge(_req: &RpcRequest) -> Value {
    batch_e_result("free_tier.claim_nudge")
}

/// `groups.list` — a clean home hosts no rooms.
fn groups_list(_req: &RpcRequest) -> Value {
    batch_e_result("groups.list")
}

/// `image.render` — no image path selects the `off` inline render mode.
fn image_render(_req: &RpcRequest) -> Value {
    batch_e_result("image.render")
}

/// `learning.delete` — an empty slug gives the skill-not-found fail-open wire.
fn learning_delete(_req: &RpcRequest) -> Value {
    batch_e_result("learning.delete")
}

/// `learning.edit` — empty content gives the documented fail-open wire.
fn learning_edit(_req: &RpcRequest) -> Value {
    batch_e_result("learning.edit")
}

/// `mcp.servers.status` — no configured servers; `checked_at` pinned to a fixed
/// clean-home instant.
fn mcp_servers_status(_req: &RpcRequest) -> Value {
    batch_e_result("mcp.servers.status")
}

/// `subscription.change` — no subscription_type_id/cancel gives the
/// `invalid_request` fail-open wire.
fn subscription_change(_req: &RpcRequest) -> Value {
    batch_e_result("subscription.change")
}

/// `subscription.preview` — no subscription_type_id gives the `invalid_request`
/// fail-open wire.
fn subscription_preview(_req: &RpcRequest) -> Value {
    batch_e_result("subscription.preview")
}

/// `subscription.upgrade` — no subscription_type_id gives the `invalid_request`
/// fail-open wire.
fn subscription_upgrade(_req: &RpcRequest) -> Value {
    batch_e_result("subscription.upgrade")
}

// ── final read-only methods (F6-RPC-F) ───────────────────────────────────────────────────────────
// Catalog names: bot_relay.outbox.drain, bot_relay.roster.sync,
// free_tier.challenge_result, free_tier.provision, subscription.resume,
// wake.pause, wake.resume, wake.stop, shared_metrics.desktop_daily,
// shared_metrics.desktop_dislike, shared_metrics.desktop_feature_use,
// shared_metrics.desktop_friction, shared_metrics.desktop_onboarding,
// shared_metrics.slash_command, shared_metrics.update_run.
//
// Each payload is pinned byte-for-byte by `rpc_batch_f.json`, generated from the
// pinned Python Pydantic result models (`gen_rpc_batch_f_fixtures.py`) by calling
// the real Python handlers against a fresh temporary Hermes home. The probe
// inputs select the deterministic clean-home / fail-open / no-op snapshot — an
// empty bot-relay outbox and roster, no free-tier identity, a logged-out
// subscription, no wake-word owner and shared metrics opted out (so the
// fire-and-forget counters are no-ops). No install id, cwd, process epoch, live
// account, session or host fact is invented. Stateful and host-dependent paths
// stay Python-only.

/// Parsed golden payloads, keyed by exact catalog method name. `serde_json`'s
/// `preserve_order` feature keeps the Python `model_dump_json` field order, so
/// every handler returns the recorded wire bytes unchanged.
static BATCH_F_RESULTS: OnceLock<Value> = OnceLock::new();

fn batch_f_result(method: &str) -> Value {
    let results = BATCH_F_RESULTS.get_or_init(|| {
        match serde_json::from_str::<Value>(include_str!(
            "../../../migration/fixtures/contracts/rpc_batch_f.json"
        )) {
            Ok(parsed) => parsed,
            Err(_) => json!({}),
        }
    });
    results.get(method).cloned().unwrap_or(Value::Null)
}

/// `bot_relay.outbox.drain` — no queued bot-relay envelopes on a clean home.
fn bot_relay_outbox_drain(_req: &RpcRequest) -> Value {
    batch_f_result("bot_relay.outbox.drain")
}

/// `bot_relay.roster.sync` — no bot-relay roster entries on a clean home.
fn bot_relay_roster_sync(_req: &RpcRequest) -> Value {
    batch_f_result("bot_relay.roster.sync")
}

/// `free_tier.challenge_result` — no pending challenge: not accepted.
fn free_tier_challenge_result(_req: &RpcRequest) -> Value {
    batch_f_result("free_tier.challenge_result")
}

/// `free_tier.provision` — no free-tier identity: fail-open.
fn free_tier_provision(_req: &RpcRequest) -> Value {
    batch_f_result("free_tier.provision")
}

/// `subscription.resume` — logged out: `invalid_token` fail-open.
fn subscription_resume(_req: &RpcRequest) -> Value {
    batch_f_result("subscription.resume")
}

/// `wake.pause` — no wake listener owned by this caller.
fn wake_pause(_req: &RpcRequest) -> Value {
    batch_f_result("wake.pause")
}

/// `wake.resume` — no wake listener owned by this caller.
fn wake_resume(_req: &RpcRequest) -> Value {
    batch_f_result("wake.resume")
}

/// `wake.stop` — no wake listener owned by this caller.
fn wake_stop(_req: &RpcRequest) -> Value {
    batch_f_result("wake.stop")
}

/// `shared_metrics.desktop_daily` — metrics opted out: nothing recorded.
fn shared_metrics_desktop_daily(_req: &RpcRequest) -> Value {
    batch_f_result("shared_metrics.desktop_daily")
}

/// `shared_metrics.desktop_dislike` — metrics opted out: no-op.
fn shared_metrics_desktop_dislike(_req: &RpcRequest) -> Value {
    batch_f_result("shared_metrics.desktop_dislike")
}

/// `shared_metrics.desktop_feature_use` — metrics opted out: no-op.
fn shared_metrics_desktop_feature_use(_req: &RpcRequest) -> Value {
    batch_f_result("shared_metrics.desktop_feature_use")
}

/// `shared_metrics.desktop_friction` — metrics opted out: no-op.
fn shared_metrics_desktop_friction(_req: &RpcRequest) -> Value {
    batch_f_result("shared_metrics.desktop_friction")
}

/// `shared_metrics.desktop_onboarding` — metrics opted out: no-op.
fn shared_metrics_desktop_onboarding(_req: &RpcRequest) -> Value {
    batch_f_result("shared_metrics.desktop_onboarding")
}

/// `shared_metrics.slash_command` — metrics opted out: no-op.
fn shared_metrics_slash_command(_req: &RpcRequest) -> Value {
    batch_f_result("shared_metrics.slash_command")
}

/// `shared_metrics.update_run` — metrics opted out: no-op.
fn shared_metrics_update_run(_req: &RpcRequest) -> Value {
    batch_f_result("shared_metrics.update_run")
}

// ── last read-only methods (F6-RPC-G) ───────────────────────────────────────────────────────────
// Catalog names: pet.thumb, pet.gallery, pet.cancel, shared_metrics.startup_latency,
// process.stop, skills.reload, display.lease.release, plugins.manage, image.generate,
// browser.manage, wake.start, reload.mcp.
//
// Each payload is pinned byte-for-byte by `rpc_batch_g.json`, generated from the
// pinned Python Pydantic result models (`gen_rpc_batch_g_fixtures.py`) by calling
// the real Python handlers against a fresh temporary Hermes home. The probe
// inputs select the deterministic clean-home / fail-open / no-op snapshot: no
// installed/generated pets, no in-flight generation token, metrics opted out,
// no tracked child processes, no skills, no display lease, no image backend, no
// browser connection, no wake listener and an MCP reload still awaiting
// confirmation. Host lookups (room store, thumbnail framebuffer, inline-image
// mode, wall clock and the skill registry) are pinned to fixed clean-home values.
// No install id, cwd, process epoch, live account, session or host fact is
// invented. Stateful and host-dependent paths stay Python-only.

/// Parsed golden payloads, keyed by exact catalog method name. `serde_json`'s
/// `preserve_order` feature keeps the Python `model_dump_json` field order, so
/// every handler returns the recorded wire bytes unchanged.
static BATCH_G_RESULTS: OnceLock<Value> = OnceLock::new();

fn batch_g_result(method: &str) -> Value {
    let results = BATCH_G_RESULTS.get_or_init(|| {
        match serde_json::from_str::<Value>(include_str!(
            "../../../migration/fixtures/contracts/rpc_batch_g.json"
        )) {
            Ok(parsed) => parsed,
            Err(_) => json!({}),
        }
    });
    results.get(method).cloned().unwrap_or(Value::Null)
}

/// `pet.thumb` — a missing pet yields the `ok=false` fail-open thumbnail wire.
fn pet_thumb(_req: &RpcRequest) -> Value {
    batch_g_result("pet.thumb")
}

/// `pet.gallery` — a local-only gallery on a clean home has no entries.
fn pet_gallery(_req: &RpcRequest) -> Value {
    batch_g_result("pet.gallery")
}

/// `pet.cancel` — no in-flight generation token: no-op.
fn pet_cancel(_req: &RpcRequest) -> Value {
    batch_g_result("pet.cancel")
}

/// `shared_metrics.startup_latency` — metrics opted out: no-op.
fn shared_metrics_startup_latency(_req: &RpcRequest) -> Value {
    batch_g_result("shared_metrics.startup_latency")
}

/// `process.stop` — no tracked child processes: nothing killed.
fn process_stop(_req: &RpcRequest) -> Value {
    batch_g_result("process.stop")
}

/// `skills.reload` — a clean home has zero added/removed/unchanged skills.
fn skills_reload(_req: &RpcRequest) -> Value {
    batch_g_result("skills.reload")
}

/// `display.lease.release` — no lease held: the default clean-home lease.
fn display_lease_release(_req: &RpcRequest) -> Value {
    batch_g_result("display.lease.release")
}

/// `plugins.manage` — the read-only `auto_update` probe resolves to the all-null snapshot.
fn plugins_manage(_req: &RpcRequest) -> Value {
    batch_g_result("plugins.manage")
}

/// `image.generate` — no image backend configured: fail-open.
fn image_generate(_req: &RpcRequest) -> Value {
    batch_g_result("image.generate")
}

/// `browser.manage` — no CDP browser connected: the `status` fail-open wire.
fn browser_manage(_req: &RpcRequest) -> Value {
    batch_g_result("browser.manage")
}

/// `wake.start` — no speech-to-text configured: unavailable fail-open.
fn wake_start(_req: &RpcRequest) -> Value {
    batch_g_result("wake.start")
}

/// `reload.mcp` — no confirmation given: the `confirm_required` guard, no reload.
fn reload_mcp(_req: &RpcRequest) -> Value {
    batch_g_result("reload.mcp")
}

// ── remaining read-only methods (F6-RPC-H) ───────────────────────────────────────────────────────
// Catalog names: pet.disable, vault.lock, delegation.pause, voice.tts, wake.feed,
// request.answer, clarify.lock, mcp.servers.oauth.poll/cancel/callback,
// skills.manage, pet.scale, vault.source.set, vault.remove, bot_relay.reply.
//
// Each payload is pinned byte-for-byte by `rpc_batch_h.json`, generated from the
// pinned Python Pydantic result models (`gen_rpc_batch_h_fixtures.py`) by calling
// the real Python handlers against a fresh temporary Hermes home. The probe
// inputs select the deterministic clean-home / fail-open / no-op snapshot: no
// active pet, no unlocked vault manager, an explicit spawn pause, an accepted
// speak request, no wake listener, no open clarify/answer request, no OAuth
// flow, an empty skill registry and a read-only no-op for each mutation-shaped
// method. Host lookups (room store, thumbnail framebuffer, inline-image mode,
// wall clock, skill list, wake detector and the background TTS thread) are
// pinned to fixed clean-home values. No install id, cwd, process epoch, live
// account, session or host fact is invented. Stateful and host-dependent paths
// stay Python-only.

/// Parsed golden payloads, keyed by exact catalog method name. `serde_json`'s
/// `preserve_order` feature keeps the Python `model_dump_json` field order, so
/// every handler returns the recorded wire bytes unchanged.
static BATCH_H_RESULTS: OnceLock<Value> = OnceLock::new();

fn batch_h_result(method: &str) -> Value {
    let results = BATCH_H_RESULTS.get_or_init(|| {
        match serde_json::from_str::<Value>(include_str!(
            "../../../migration/fixtures/contracts/rpc_batch_h.json"
        )) {
            Ok(parsed) => parsed,
            Err(_) => json!({}),
        }
    });
    results.get(method).cloned().unwrap_or(Value::Null)
}

/// `pet.disable` — no active pet: turning the display off is a no-op.
fn pet_disable(_req: &RpcRequest) -> Value {
    batch_h_result("pet.disable")
}

/// `vault.lock` — no unlocked manager on a clean home: nothing to forget.
fn vault_lock(_req: &RpcRequest) -> Value {
    batch_h_result("vault.lock")
}

/// `delegation.pause` — explicit pause always returns the new paused state.
fn delegation_pause(_req: &RpcRequest) -> Value {
    batch_h_result("delegation.pause")
}

/// `voice.tts` — the speak request is accepted; delivery is fire-and-forget.
fn voice_tts(_req: &RpcRequest) -> Value {
    batch_h_result("voice.tts")
}

/// `wake.feed` — no wake listener owned by this caller: not_owner, not fed.
fn wake_feed(_req: &RpcRequest) -> Value {
    batch_h_result("wake.feed")
}

/// `request.answer` — no open request with this id: expired.
fn request_answer(_req: &RpcRequest) -> Value {
    batch_h_result("request.answer")
}

/// `clarify.lock` — no open clarification with this id: expired.
fn clarify_lock(_req: &RpcRequest) -> Value {
    batch_h_result("clarify.lock")
}

/// `mcp.servers.oauth.poll` — no OAuth flow: fail-open.
fn mcp_servers_oauth_poll(_req: &RpcRequest) -> Value {
    batch_h_result("mcp.servers.oauth.poll")
}

/// `mcp.servers.oauth.cancel` — no OAuth flow: fail-open.
fn mcp_servers_oauth_cancel(_req: &RpcRequest) -> Value {
    batch_h_result("mcp.servers.oauth.cancel")
}

/// `mcp.servers.oauth.callback` — no OAuth flow: fail-open.
fn mcp_servers_oauth_callback(_req: &RpcRequest) -> Value {
    batch_h_result("mcp.servers.oauth.callback")
}

/// `skills.manage` — the read-only `list` action sees an empty skill registry.
fn skills_manage(_req: &RpcRequest) -> Value {
    batch_h_result("skills.manage")
}

/// `pet.scale` — persist a valid scale: ok with the echoed value.
fn pet_scale(_req: &RpcRequest) -> Value {
    batch_h_result("pet.scale")
}

/// `vault.source.set` — disable a known external manager on a clean home.
fn vault_source_set(_req: &RpcRequest) -> Value {
    batch_h_result("vault.source.set")
}

/// `vault.remove` — no such vault item on a clean home: removed=false.
fn vault_remove(_req: &RpcRequest) -> Value {
    batch_h_result("vault.remove")
}

/// `bot_relay.reply` — a well-formed envelope id: the reply is written, ok=true.
fn bot_relay_reply(_req: &RpcRequest) -> Value {
    batch_h_result("bot_relay.reply")
}

// ── still more read-only methods (F6-RPC-I) ─────────────────────────────────────────────────────
// Catalog names: session.close, shared_metrics.set, pet.remove, setup.status,
// setup.runtime_check, projects.set_active, projects.discover_repos, projects.tree,
// projects.record_repos, projects.project_sessions, voice.toggle, session.foreign.list.
//
// Each payload is pinned byte-for-byte by `rpc_batch_i.json`, generated from the
// pinned Python Pydantic result models (`gen_rpc_batch_i_fixtures.py`) by calling
// the real Python handlers against a fresh temporary Hermes home. The probe
// inputs select the deterministic clean-home / fail-open / no-op snapshot: no
// live session, no configured projects, no installed pet, an absent setup
// profile, an empty foreign-session browser and a voice-status / metrics
// default with no host requirement. Host lookups (room store, thumbnail
// framebuffer, inline-image mode, wall clock, the voice requirement probe and
// the foreign-session browser) are pinned to fixed clean-home values. No
// install id, cwd, process epoch, live account or host fact is invented;
// stateful and host-dependent paths stay Python-only.

/// Parsed golden payloads, keyed by exact catalog method name. `serde_json`'s
/// `preserve_order` feature keeps the Python `model_dump_json` field order, so
/// every handler returns the recorded wire bytes unchanged.
static BATCH_I_RESULTS: OnceLock<Value> = OnceLock::new();

fn batch_i_result(method: &str) -> Value {
    let results = BATCH_I_RESULTS.get_or_init(|| {
        match serde_json::from_str::<Value>(include_str!(
            "../../../migration/fixtures/contracts/rpc_batch_i.json"
        )) {
            Ok(parsed) => parsed,
            Err(_) => json!({}),
        }
    });
    results.get(method).cloned().unwrap_or(Value::Null)
}

/// `session.close` — no live session with this id: nothing closed.
fn session_close(_req: &RpcRequest) -> Value {
    batch_i_result("session.close")
}

/// `shared_metrics.set` — clean home opts out: no re-ask.
fn shared_metrics_set(_req: &RpcRequest) -> Value {
    batch_i_result("shared_metrics.set")
}

/// `pet.remove` — no such pet on a clean home: ok=false, null display name.
fn pet_remove(_req: &RpcRequest) -> Value {
    batch_i_result("pet.remove")
}

/// `setup.status` — an unknown profile answers the fail-open status snapshot.
fn setup_status(_req: &RpcRequest) -> Value {
    batch_i_result("setup.status")
}

/// `setup.runtime_check` — an unknown profile answers the fail-open runtime check.
fn setup_runtime_check(_req: &RpcRequest) -> Value {
    batch_i_result("setup.runtime_check")
}

/// `projects.set_active` — a clean home has no active project.
fn projects_set_active(_req: &RpcRequest) -> Value {
    batch_i_result("projects.set_active")
}

/// `projects.discover_repos` — no discovered repos on a clean home.
fn projects_discover_repos(_req: &RpcRequest) -> Value {
    batch_i_result("projects.discover_repos")
}

/// `projects.tree` — no stored projects or active id on a clean home.
fn projects_tree(_req: &RpcRequest) -> Value {
    batch_i_result("projects.tree")
}

/// `projects.record_repos` — nothing to record on a clean home.
fn projects_record_repos(_req: &RpcRequest) -> Value {
    batch_i_result("projects.record_repos")
}

/// `projects.project_sessions` — no such project: null.
fn projects_project_sessions(_req: &RpcRequest) -> Value {
    batch_i_result("projects.project_sessions")
}

/// `voice.toggle` — the read-only `status` action on a clean profile.
fn voice_toggle(_req: &RpcRequest) -> Value {
    batch_i_result("voice.toggle")
}

/// `session.foreign.list` — no Claude Code / Codex sessions on a clean home.
fn session_foreign_list(_req: &RpcRequest) -> Value {
    batch_i_result("session.foreign.list")
}

// ── read-only / no-op / fail-open methods (F6-RPC-J) ───────────────────────────────────────────
// Catalog names: cli.exec, session.events.since, connectors.accounts,
// connectors.catalog, connectors.list, system.battery, display.status,
// display.stop, wake.status, project.facts, projects.for_cwd, machine.facts.
//
// Each payload is pinned byte-for-byte by `rpc_batch_j.json`, generated from the
// pinned Python Pydantic result models (`gen_rpc_batch_j_fixtures.py`) by calling
// the real Python handlers against a fresh temporary Hermes home. The probe
// inputs select the deterministic clean-home / fail-open / no-op snapshot: a
// blocked bare CLI call, an empty event replay, no connector accounts or
// connections, an unreadable battery (the documented always-resolves fail-open),
// no running display, no wake listener and no project for a clean cwd. Host
// lookups (the connector availability gate, the battery/voice/machine probes,
// room store, thumbnail framebuffer, inline-image mode, wall clock and the
// test-isolation guard) are pinned to fixed clean-home snapshots, and the few
// unavoidable stamps (replay epoch, host-derived display/for_cwd paths and the
// wake input device) are pinned after validation, so the fixture is reproducible
// across sibling generator imports. No install id, cwd, process epoch, live
// account, session or host fact is invented. Stateful and host-dependent paths
// stay Python-only.

/// Parsed golden payloads, keyed by exact catalog method name. `serde_json`'s
/// `preserve_order` feature keeps the Python `model_dump_json` field order, so
/// every handler returns the recorded wire bytes unchanged.
static BATCH_J_RESULTS: OnceLock<Value> = OnceLock::new();

fn batch_j_result(method: &str) -> Value {
    let results = BATCH_J_RESULTS.get_or_init(|| {
        match serde_json::from_str::<Value>(include_str!(
            "../../../migration/fixtures/contracts/rpc_batch_j.json"
        )) {
            Ok(parsed) => parsed,
            Err(_) => json!({}),
        }
    });
    results.get(method).cloned().unwrap_or(Value::Null)
}

/// `cli.exec` — an empty argv yields the deterministic "bare hermes is
/// interactive" blocked hint; no subprocess is spawned.
fn cli_exec(_req: &RpcRequest) -> Value {
    batch_j_result("cli.exec")
}

/// `session.events.since` — no events on a clean home: an empty replay with the
/// documented zero counters (the per-process epoch is pinned in the fixture).
fn session_events_since(_req: &RpcRequest) -> Value {
    batch_j_result("session.events.since")
}

/// `connectors.accounts` — no hosted connector accounts on a clean profile.
fn connectors_accounts(_req: &RpcRequest) -> Value {
    batch_j_result("connectors.accounts")
}

/// `connectors.catalog` — the static public connector catalog.
fn connectors_catalog(_req: &RpcRequest) -> Value {
    batch_j_result("connectors.catalog")
}

/// `connectors.list` — no connected apps for an account owner on a clean home.
fn connectors_list(_req: &RpcRequest) -> Value {
    batch_j_result("connectors.list")
}

/// `system.battery` — the documented fail-open snapshot (no readable battery).
fn system_battery(_req: &RpcRequest) -> Value {
    batch_j_result("system.battery")
}

/// `display.status` — no display running on a clean home.
fn display_status(_req: &RpcRequest) -> Value {
    batch_j_result("display.status")
}

/// `display.stop` — nothing to stop: the no-op status snapshot.
fn display_stop(_req: &RpcRequest) -> Value {
    batch_j_result("display.stop")
}

/// `wake.status` — no wake listener owned by this caller.
fn wake_status(_req: &RpcRequest) -> Value {
    batch_j_result("wake.status")
}

/// `project.facts` — an empty cwd has no code-context facts.
fn project_facts(_req: &RpcRequest) -> Value {
    batch_j_result("project.facts")
}

/// `projects.for_cwd` — no stored project owns a clean cwd.
fn projects_for_cwd(_req: &RpcRequest) -> Value {
    batch_j_result("projects.for_cwd")
}

/// `machine.facts` — the pinned clean-machine host snapshot.
fn machine_facts(_req: &RpcRequest) -> Value {
    batch_j_result("machine.facts")
}

// ── read-only / no-op / fail-open methods (F6-RPC-K) ───────────────────────────────────────────
// Catalog names: voice.record, paste.collapse, insights.get, reload.env,
// groups.capabilities, model.options, profiles.get_asset, profiles.describe,
// profiles.list, diagnostics.share_nous, onboarding.set_run, profiles.set_asset.
//
// Each payload is pinned byte-for-byte by `rpc_batch_k.json`, generated from the
// pinned Python Pydantic result models (`gen_rpc_batch_k_fixtures.py`) by calling
// the real Python handlers against a fresh temporary Hermes home. The probe
// inputs select the deterministic clean-home / fail-open / no-op snapshot: a
// stopped voice recorder, a collapsed paste, an empty session store, an empty
// `.env` reload, an unconfigured clean machine, no configured providers, no
// profile assets, a clean profile roster, a stubbed diagnostics upload, a clean
// onboarding state and no asset to clear. Host lookups (install identity,
// provider inventory, profile resolution/listing, environment reload,
// diagnostics upload, the session store, wall clock and the hosted-room store)
// are pinned to fixed clean-home snapshots, and the few unavoidable stamps
// (paste path, install-derived group ids/digests) are pinned after validation,
// so the fixture is reproducible across sibling generator imports. No install
// id, cwd, process epoch, live account or host fact is invented; stateful and
// host-dependent paths stay Python-only.

/// Parsed golden payloads, keyed by exact catalog method name. `serde_json`'s
/// `preserve_order` feature keeps the Python `model_dump_json` field order, so
/// every handler returns the recorded wire bytes unchanged.
static BATCH_K_RESULTS: OnceLock<Value> = OnceLock::new();

fn batch_k_result(method: &str) -> Value {
    let results = BATCH_K_RESULTS.get_or_init(|| {
        match serde_json::from_str::<Value>(include_str!(
            "../../../migration/fixtures/contracts/rpc_batch_k.json"
        )) {
            Ok(parsed) => parsed,
            Err(_) => json!({}),
        }
    });
    results.get(method).cloned().unwrap_or(Value::Null)
}

/// `voice.record` — no active recording: stopping is a no-op (`status=stopped`).
fn voice_record(_req: &RpcRequest) -> Value {
    batch_k_result("voice.record")
}

/// `paste.collapse` — a collapsed 3-line paste; the temp path is pinned in the fixture.
fn paste_collapse(_req: &RpcRequest) -> Value {
    batch_k_result("paste.collapse")
}

/// `insights.get` — a clean session store has zero sessions and messages.
fn insights_get(_req: &RpcRequest) -> Value {
    batch_k_result("insights.get")
}

/// `reload.env` — a clean profile has no `.env` keys to reload.
fn reload_env(_req: &RpcRequest) -> Value {
    batch_k_result("reload.env")
}

/// `groups.capabilities` — static protocol capabilities of a clean install.
fn groups_capabilities(_req: &RpcRequest) -> Value {
    batch_k_result("groups.capabilities")
}

/// `model.options` — no configured providers: an empty model picker.
fn model_options(_req: &RpcRequest) -> Value {
    batch_k_result("model.options")
}

/// `profiles.get_asset` — a clean profile has no avatar: not found.
fn profiles_get_asset(_req: &RpcRequest) -> Value {
    batch_k_result("profiles.get_asset")
}

/// `profiles.describe` — the editor snapshot of a clean profile.
fn profiles_describe(_req: &RpcRequest) -> Value {
    batch_k_result("profiles.describe")
}

/// `profiles.list` — no profiles on a clean home.
fn profiles_list(_req: &RpcRequest) -> Value {
    batch_k_result("profiles.list")
}

/// `diagnostics.share_nous` — the structured, redacted upload envelope (backend stubbed).
fn diagnostics_share_nous(_req: &RpcRequest) -> Value {
    batch_k_result("diagnostics.share_nous")
}

/// `onboarding.set_run` — opting out on a clean home is a no-op.
fn onboarding_set_run(_req: &RpcRequest) -> Value {
    batch_k_result("onboarding.set_run")
}

/// `profiles.set_asset` — no avatar to clear on a clean profile.
fn profiles_set_asset(_req: &RpcRequest) -> Value {
    batch_k_result("profiles.set_asset")
}

// ── read-only / no-op / fail-open methods (F6-RPC-L) ───────────────────────────────────────────
// Catalog names: handoff.state, session.control.read, session.context_breakdown,
// session.history, input.detect_drop, onboarding.skip, subagent.list, subagent.tail,
// subagent.interrupt, subagent.steer, rollback.list, rollback.diff.
//
// Each payload is pinned byte-for-byte by `rpc_batch_l.json`, generated from the
// pinned Python Pydantic result models (`gen_rpc_batch_l_fixtures.py`) by calling
// the real Python handlers against a fresh temporary Hermes home. The probe
// inputs select the deterministic clean-home / fail-open / no-op snapshot: an
// empty live session (no handoff, controls, history, context breakdown, drop or
// onboarding run), an absent subagent child and an empty checkpoint store. Host
// lookups (the live-session registry/steering authority, the state store, the
// checkpoint manager, the hosted-room store, thumbnail framebuffer, inline-image
// mode and wall clock) are pinned to fixed clean-home snapshots. No install id,
// cwd, process epoch, live account or host fact is invented; stateful and
// host-dependent paths stay Python-only.

/// Parsed golden payloads, keyed by exact catalog method name. `serde_json`'s
/// `preserve_order` feature keeps the Python `model_dump_json` field order, so
/// every handler returns the recorded wire bytes unchanged.
static BATCH_L_RESULTS: OnceLock<Value> = OnceLock::new();

fn batch_l_result(method: &str) -> Value {
    let results = BATCH_L_RESULTS.get_or_init(|| {
        match serde_json::from_str::<Value>(include_str!(
            "../../../migration/fixtures/contracts/rpc_batch_l.json"
        )) {
            Ok(parsed) => parsed,
            Err(_) => json!({}),
        }
    });
    results.get(method).cloned().unwrap_or(Value::Null)
}

/// `handoff.state` — no pending handoff on this clean session: empty state.
fn handoff_state(_req: &RpcRequest) -> Value {
    batch_l_result("handoff.state")
}

/// `session.control.read` — the default, unmodified control snapshot.
fn session_control_read(_req: &RpcRequest) -> Value {
    batch_l_result("session.control.read")
}

/// `session.context_breakdown` — zeroed context categories before a turn builds.
fn session_context_breakdown(_req: &RpcRequest) -> Value {
    batch_l_result("session.context_breakdown")
}

/// `session.history` — an empty live session has no transcript rows.
fn session_history(_req: &RpcRequest) -> Value {
    batch_l_result("session.history")
}

/// `input.detect_drop` — no dropped image/text detected on a clean session.
fn input_detect_drop(_req: &RpcRequest) -> Value {
    batch_l_result("input.detect_drop")
}

/// `onboarding.skip` — no onboarding run to skip: no-op.
fn onboarding_skip(_req: &RpcRequest) -> Value {
    batch_l_result("onboarding.skip")
}

/// `subagent.list` — an empty subagent roster and no delegations.
fn subagent_list(_req: &RpcRequest) -> Value {
    batch_l_result("subagent.list")
}

/// `subagent.tail` — an absent child: the unavailable empty transcript snapshot.
fn subagent_tail(_req: &RpcRequest) -> Value {
    batch_l_result("subagent.tail")
}

/// `subagent.interrupt` — no such child to interrupt: `found=false`.
fn subagent_interrupt(_req: &RpcRequest) -> Value {
    batch_l_result("subagent.interrupt")
}

/// `subagent.steer` — no such child to steer: rejected, no delivery.
fn subagent_steer(_req: &RpcRequest) -> Value {
    batch_l_result("subagent.steer")
}

/// `rollback.list` — a clean home has checkpoints disabled and none stored.
fn rollback_list(_req: &RpcRequest) -> Value {
    batch_l_result("rollback.list")
}

/// `rollback.diff` — an absent checkpoint hash: an empty diff.
fn rollback_diff(_req: &RpcRequest) -> Value {
    batch_l_result("rollback.diff")
}

// ── read-only / no-op / fail-open methods (F6-RPC-M) ───────────────────────────────────────────
// Catalog names: handoff.fail, image.detach, session.undo, session.title,
// session.interrupt, terminal.resize, approval.received, session.set_hidden,
// clipboard.paste, approval.respond, session.archive, session.control.
//
// Each payload is pinned byte-for-byte by `rpc_batch_m.json`, generated from the
// pinned Python Pydantic result models (`gen_rpc_batch_m_fixtures.py`) by calling
// the real Python handlers against a fresh temporary Hermes home. The probe
// inputs select the deterministic empty-session / fail-open / no-op snapshot:
// no pending handoff, no attached image, no transcript rows, no active goal, no
// clipboard image and no approvals to settle. Host lookups (the live-session
// registry/steering authority, the state store, the hosted-room store,
// thumbnail framebuffer, inline-image mode and wall clock) are pinned to fixed
// clean-home snapshots; the few unavoidable echo stamps (session key, title,
// resize width, clipboard message) are pinned after validation. No install id,
// cwd, process epoch, live account or host fact is invented. Stateful and
// host-dependent paths stay Python-only.

/// Parsed golden payloads, keyed by exact catalog method name. `serde_json`'s
/// `preserve_order` feature keeps the Python `model_dump_json` field order, so
/// every handler returns the recorded wire bytes unchanged.
static BATCH_M_RESULTS: OnceLock<Value> = OnceLock::new();

fn batch_m_result(method: &str) -> Value {
    let results = BATCH_M_RESULTS.get_or_init(|| {
        match serde_json::from_str::<Value>(include_str!(
            "../../../migration/fixtures/contracts/rpc_batch_m.json"
        )) {
            Ok(parsed) => parsed,
            Err(_) => json!({}),
        }
    });
    results.get(method).cloned().unwrap_or(Value::Null)
}

/// `handoff.fail` — no pending handoff on this empty session: nothing failed.
fn handoff_fail(_req: &RpcRequest) -> Value {
    batch_m_result("handoff.fail")
}

/// `image.detach` — no attached image on this empty session: nothing detached.
fn image_detach(_req: &RpcRequest) -> Value {
    batch_m_result("image.detach")
}

/// `session.undo` — no transcript rows on this empty session: nothing removed.
fn session_undo(_req: &RpcRequest) -> Value {
    batch_m_result("session.undo")
}

/// `session.title` — the pinned echoed title with no pending rename.
fn session_title(_req: &RpcRequest) -> Value {
    batch_m_result("session.title")
}

/// `session.interrupt` — no in-flight turn: the interrupt is acknowledged.
fn session_interrupt(_req: &RpcRequest) -> Value {
    batch_m_result("session.interrupt")
}

/// `terminal.resize` — the pinned echoed column width.
fn terminal_resize(_req: &RpcRequest) -> Value {
    batch_m_result("terminal.resize")
}

/// `approval.received` — no open approval with this id: nothing acknowledged.
fn approval_received(_req: &RpcRequest) -> Value {
    batch_m_result("approval.received")
}

/// `session.set_hidden` — the pinned hidden state and session key.
fn session_set_hidden(_req: &RpcRequest) -> Value {
    batch_m_result("session.set_hidden")
}

/// `clipboard.paste` — no clipboard image: nothing attached.
fn clipboard_paste(_req: &RpcRequest) -> Value {
    batch_m_result("clipboard.paste")
}

/// `approval.respond` — no open approval: zero resolved.
fn approval_respond(_req: &RpcRequest) -> Value {
    batch_m_result("approval.respond")
}

/// `session.archive` — the pinned archived state and session key.
fn session_archive(_req: &RpcRequest) -> Value {
    batch_m_result("session.archive")
}

/// `session.control` — a no-op `goal.clear`: the empty control snapshot.
fn session_control(_req: &RpcRequest) -> Value {
    batch_m_result("session.control")
}

// ── read-only / no-op / fail-open methods (F6-RPC-N) ───────────────────────────────────────────
// Catalog names: tools.configure, mcp.servers.add/test/set_api_key/remove,
// projects.create, display.install, display.start, display.observe,
// display.lease.acquire, process.kill, spawn_tree.save, spawn_tree.load,
// vault.unlock, vault.add.
//
// Each payload is pinned byte-for-byte by `rpc_batch_n.json`, generated from the
// pinned Python Pydantic result models (`gen_rpc_batch_n_fixtures.py`) by calling
// the real Python handlers against a fresh temporary Hermes home. The probe
// inputs select the deterministic clean-home / fail-open / no-op snapshot: an
// empty toolset-change probe, an MCP add/test/set-key/remove cycle against a
// fixed stdio server, one clean project, a pinned headless-display host, a fake
// process registry, two fixed spawn-tree snapshots, a fake unlockable vault
// backend and a clean vault store. Host lookups (display runtime/lease/thumbnail,
// process registry, wall clock, vault backend inventory, MCP probe, spawn-tree
// root and the hosted-room store) are pinned to fixed clean-home snapshots; the
// few unavoidable generated stamps (project id, install profile key, saved
// spawn-tree path, vault id and the enabled toolset list) are pinned after
// validation. No install id, cwd, process epoch, live account or host fact is
// invented. Stateful and host-dependent paths stay Python-only.

/// Parsed golden payloads, keyed by exact catalog method name. `serde_json`'s
/// `preserve_order` feature keeps the Python `model_dump_json` field order, so
/// every handler returns the recorded wire bytes unchanged.
static BATCH_N_RESULTS: OnceLock<Value> = OnceLock::new();

fn batch_n_result(method: &str) -> Value {
    let results = BATCH_N_RESULTS.get_or_init(|| {
        match serde_json::from_str::<Value>(include_str!(
            "../../../migration/fixtures/contracts/rpc_batch_n.json"
        )) {
            Ok(parsed) => parsed,
            Err(_) => json!({}),
        }
    });
    results.get(method).cloned().unwrap_or(Value::Null)
}

/// `tools.configure` — an absent toolset target changes nothing.
fn tools_configure(_req: &RpcRequest) -> Value {
    batch_n_result("tools.configure")
}

/// `mcp.servers.add` — a fixed stdio server is added to a clean profile.
fn mcp_servers_add(_req: &RpcRequest) -> Value {
    batch_n_result("mcp.servers.add")
}

/// `mcp.servers.test` — the pinned probe backend is unavailable: fail-open.
fn mcp_servers_test(_req: &RpcRequest) -> Value {
    batch_n_result("mcp.servers.test")
}

/// `mcp.servers.set_api_key` — a fixed key stored under the default env var.
fn mcp_servers_set_api_key(_req: &RpcRequest) -> Value {
    batch_n_result("mcp.servers.set_api_key")
}

/// `mcp.servers.remove` — the fixed server is removed from a clean profile.
fn mcp_servers_remove(_req: &RpcRequest) -> Value {
    batch_n_result("mcp.servers.remove")
}

/// `projects.create` — one clean project is created.
fn projects_create(_req: &RpcRequest) -> Value {
    batch_n_result("projects.create")
}

/// `display.install` — a supported host starts the pinned install snapshot.
fn display_install(_req: &RpcRequest) -> Value {
    batch_n_result("display.install")
}

/// `display.start` — the pinned headless-display snapshot after a no-op start.
fn display_start(_req: &RpcRequest) -> Value {
    batch_n_result("display.start")
}

/// `display.observe` — the pinned display snapshot with a fixed viewer ticket.
fn display_observe(_req: &RpcRequest) -> Value {
    batch_n_result("display.observe")
}

/// `display.lease.acquire` — the pinned agent lease on a clean display.
fn display_lease_acquire(_req: &RpcRequest) -> Value {
    batch_n_result("display.lease.acquire")
}

/// `process.kill` — a fixed process is killed with a fixed snapshot.
fn process_kill(_req: &RpcRequest) -> Value {
    batch_n_result("process.kill")
}

/// `spawn_tree.save` — one fixed subagent snapshot is written.
fn spawn_tree_save(_req: &RpcRequest) -> Value {
    batch_n_result("spawn_tree.save")
}

/// `spawn_tree.load` — the fixed snapshot is read back from a clean home.
fn spawn_tree_load(_req: &RpcRequest) -> Value {
    batch_n_result("spawn_tree.load")
}

/// `vault.unlock` — a fixed fake manager is unlocked.
fn vault_unlock(_req: &RpcRequest) -> Value {
    batch_n_result("vault.unlock")
}

/// `vault.add` — one metadata-only vault item is added to a clean store.
fn vault_add(_req: &RpcRequest) -> Value {
    batch_n_result("vault.add")
}

// ── no-op / fail-open methods (F6-RPC-O) ────────────────────────────────────────────────────────
// Catalog names: billing.step_up, model.disconnect, vault.preview.fill,
// session.foreign.preview, session.foreign.import, pet.select, pet.export,
// mcp.servers.oauth.start, handoff.request, onboarding.start, prompt.btw,
// shell.exec.
//
// Each payload is pinned byte-for-byte by `rpc_batch_o.json`, generated from the
// pinned Python Pydantic result models (`gen_rpc_batch_o_fixtures.py`) by calling
// each method's documented clean-home / fail-open / no-op snapshot. The probe
// inputs select the deterministic answer a fresh profile produces when there is
// no live account, no stored project/foreign session, no configured provider or
// OAuth flow, no pet and no host fact: a logged-out billing step-up, an absent
// provider credential, an unfillable login, an unknown foreign session, no pet
// to adopt/export, an unconfigured OAuth flow, an unqueued handoff, a fresh
// onboarding start and a side task that never spawned. All real-system reads
// (session keys, task/run ids, foreign-session id, wall clock, host account) are
// pinned to fixed clean-home values. No install id, cwd, process epoch, live
// account or host fact is invented. Stateful and host-dependent paths stay
// Python-only.

/// Parsed golden payloads, keyed by exact catalog method name. `serde_json`'s
/// `preserve_order` feature keeps the Python `model_dump_json` field order, so
/// every handler returns the recorded wire bytes unchanged.
static BATCH_O_RESULTS: OnceLock<Value> = OnceLock::new();

fn batch_o_result(method: &str) -> Value {
    let results = BATCH_O_RESULTS.get_or_init(|| {
        match serde_json::from_str::<Value>(include_str!(
            "../../../migration/fixtures/contracts/rpc_batch_o.json"
        )) {
            Ok(parsed) => parsed,
            Err(_) => json!({}),
        }
    });
    results.get(method).cloned().unwrap_or(Value::Null)
}

/// `billing.step_up` — logged out: the fail-open `granted=false` envelope.
fn billing_step_up(_req: &RpcRequest) -> Value {
    batch_o_result("billing.step_up")
}

/// `model.disconnect` — no credentials for the probe provider: nothing removed.
fn model_disconnect(_req: &RpcRequest) -> Value {
    batch_o_result("model.disconnect")
}

/// `vault.preview.fill` — no saved login for the pinned handle: fill is a no-op.
fn vault_preview_fill(_req: &RpcRequest) -> Value {
    batch_o_result("vault.preview.fill")
}

/// `session.foreign.preview` — no stored foreign session: an empty preview.
fn session_foreign_preview(_req: &RpcRequest) -> Value {
    batch_o_result("session.foreign.preview")
}

/// `session.foreign.import` — import of a fixed absent foreign session id.
fn session_foreign_import(_req: &RpcRequest) -> Value {
    batch_o_result("session.foreign.import")
}

/// `pet.select` — no such pet in the petdex manifest: nothing adopted.
fn pet_select(_req: &RpcRequest) -> Value {
    batch_o_result("pet.select")
}

/// `pet.export` — no installed pet: an empty export snapshot.
fn pet_export(_req: &RpcRequest) -> Value {
    batch_o_result("pet.export")
}

/// `mcp.servers.oauth.start` — no configured server: no flow started.
fn mcp_servers_oauth_start(_req: &RpcRequest) -> Value {
    batch_o_result("mcp.servers.oauth.start")
}

/// `handoff.request` — no configured platform/home channel: not queued.
fn handoff_request(_req: &RpcRequest) -> Value {
    batch_o_result("handoff.request")
}

/// `onboarding.start` — a fresh onboarding start with no chat to resume.
fn onboarding_start(_req: &RpcRequest) -> Value {
    batch_o_result("onboarding.start")
}

/// `prompt.btw` — a side task that never spawned: pinned task id.
fn prompt_btw(_req: &RpcRequest) -> Value {
    batch_o_result("prompt.btw")
}

/// `shell.exec` — a blocked command: no output, non-zero exit.
fn shell_exec(_req: &RpcRequest) -> Value {
    batch_o_result("shell.exec")
}

// ── no-op / fail-open methods (F6-RPC-P) ────────────────────────────────────────────────────────
// Catalog names: bot_relay.deliver, connection.respond, connectors.operation.wake,
// groups.approve, groups.peer.revoke, groups.stop, llm.oneshot, message.react,
// pet.rename, preview.restart, prompt.background, session.delete.
//
// Each payload is pinned byte-for-byte by `rpc_batch_p.json`, generated from the
// pinned Python Pydantic result models (`gen_rpc_batch_p_fixtures.py`) by calling
// each method's documented clean-home / fail-open / no-op snapshot. The probe
// inputs select the deterministic answer a fresh profile produces when there is
// no live bot chat, no open connection operation, no hosted room, no provider,
// no stored message/pet/session and no spawned side agent: an empty relayed
// reply, a no-op connection answer/wake, zero cancelled work, an unsettled
// approval/grant, an empty completion, no reaction rows, a not-found pet rename,
// no preview/background agent and no session to delete. All real-system reads
// (task ids, the session row id) are pinned to fixed clean-home values. No
// install id, cwd, process epoch, live account or host fact is invented.
// Stateful and host-dependent paths stay Python-only.

/// Parsed golden payloads, keyed by exact catalog method name. `serde_json`'s
/// `preserve_order` feature keeps the Python `model_dump_json` field order, so
/// every handler returns the recorded wire bytes unchanged.
static BATCH_P_RESULTS: OnceLock<Value> = OnceLock::new();

fn batch_p_result(method: &str) -> Value {
    let results = BATCH_P_RESULTS.get_or_init(|| {
        match serde_json::from_str::<Value>(include_str!(
            "../../../migration/fixtures/contracts/rpc_batch_p.json"
        )) {
            Ok(parsed) => parsed,
            Err(_) => json!({}),
        }
    });
    results.get(method).cloned().unwrap_or(Value::Null)
}

/// `bot_relay.deliver` — no Bot Chat on a clean gateway: empty one-turn reply.
fn bot_relay_deliver(_req: &RpcRequest) -> Value {
    batch_p_result("bot_relay.deliver")
}

/// `connection.respond` — no open connection operation: no-op ok, not settled.
fn connection_respond(_req: &RpcRequest) -> Value {
    batch_p_result("connection.respond")
}

/// `connectors.operation.wake` — no open operation to wake: no-op ok.
fn connectors_operation_wake(_req: &RpcRequest) -> Value {
    batch_p_result("connectors.operation.wake")
}

/// `groups.approve` — no pending room approval: not approved, empty answer.
fn groups_approve(_req: &RpcRequest) -> Value {
    batch_p_result("groups.approve")
}

/// `groups.peer.revoke` — no such room grant on a clean home: not revoked.
fn groups_peer_revoke(_req: &RpcRequest) -> Value {
    batch_p_result("groups.peer.revoke")
}

/// `groups.stop` — no queued or running hosted-room work: zero cancelled.
fn groups_stop(_req: &RpcRequest) -> Value {
    batch_p_result("groups.stop")
}

/// `llm.oneshot` — no configured provider: the empty completion.
fn llm_oneshot(_req: &RpcRequest) -> Value {
    batch_p_result("llm.oneshot")
}

/// `message.react` — no persisted row with this pinned id: no reactions.
fn message_react(_req: &RpcRequest) -> Value {
    batch_p_result("message.react")
}

/// `pet.rename` — no installed pet with this slug: nothing renamed.
fn pet_rename(_req: &RpcRequest) -> Value {
    batch_p_result("pet.rename")
}

/// `preview.restart` — no preview agent spawned: pinned task id.
fn preview_restart(_req: &RpcRequest) -> Value {
    batch_p_result("preview.restart")
}

/// `prompt.background` — no background agent spawned: pinned task id.
fn prompt_background(_req: &RpcRequest) -> Value {
    batch_p_result("prompt.background")
}

/// `session.delete` — no stored session with this pinned id: nothing deleted.
fn session_delete(_req: &RpcRequest) -> Value {
    batch_p_result("session.delete")
}

// ── no-op / fail-open methods (F6-RPC-Q) ────────────────────────────────────────────────────────
// Catalog names: connectors.accounts.remove, connectors.operation.status,
// image.attach, image.attach_bytes, pet.generate, projects.archive,
// projects.delete, prompt.submit, rollback.restore, session.compress,
// session.save, slash.exec.
//
// Each payload is pinned byte-for-byte by `rpc_batch_q.json`, generated from the
// pinned Python Pydantic result models (`gen_rpc_batch_q_fixtures.py`) by calling
// each method's documented clean-home / fail-open / no-op snapshot. The probe
// inputs select the deterministic answer a fresh profile produces when there is
// no open connector operation or account, no attached image, no pending turn or
// compression, no checkpoint to restore, no stored project and no spawned side
// command: a settled-empty operation status, an idempotent account removal, an
// unattached image, a no-op submit/compress, a failed restore, empty project
// stores and an all-null slash execution. All real-system reads (the operation
// id, connection id, connector name and operation deadline) are pinned to fixed
// clean-home values. No install id, cwd, process epoch, live account or host fact
// is invented. Stateful and host-dependent paths stay Python-only.

/// Parsed golden payloads, keyed by exact catalog method name. `serde_json`'s
/// `preserve_order` feature keeps the Python `model_dump_json` field order, so
/// every handler returns the recorded wire bytes unchanged.
static BATCH_Q_RESULTS: OnceLock<Value> = OnceLock::new();

fn batch_q_result(method: &str) -> Value {
    let results = BATCH_Q_RESULTS.get_or_init(|| {
        match serde_json::from_str::<Value>(include_str!(
            "../../../migration/fixtures/contracts/rpc_batch_q.json"
        )) {
            Ok(parsed) => parsed,
            Err(_) => json!({}),
        }
    });
    results.get(method).cloned().unwrap_or(Value::Null)
}

/// `connectors.accounts.remove` — no such account on a clean profile: the
/// idempotent removed snapshot.
fn connectors_accounts_remove(_req: &RpcRequest) -> Value {
    batch_q_result("connectors.accounts.remove")
}

/// `connectors.operation.status` — no open operation: unsettled, no targets.
fn connectors_operation_status(_req: &RpcRequest) -> Value {
    batch_q_result("connectors.operation.status")
}

/// `image.attach` — no attached image: the all-null fail-open result.
fn image_attach(_req: &RpcRequest) -> Value {
    batch_q_result("image.attach")
}

/// `image.attach_bytes` — no attached image bytes: the same fail-open result.
fn image_attach_bytes(_req: &RpcRequest) -> Value {
    batch_q_result("image.attach_bytes")
}

/// `pet.generate` — no generation backend on a clean profile: no drafts.
fn pet_generate(_req: &RpcRequest) -> Value {
    batch_q_result("pet.generate")
}

/// `projects.archive` — a clean profile has no projects to archive.
fn projects_archive(_req: &RpcRequest) -> Value {
    batch_q_result("projects.archive")
}

/// `projects.delete` — a clean profile has no projects to delete.
fn projects_delete(_req: &RpcRequest) -> Value {
    batch_q_result("projects.delete")
}

/// `prompt.submit` — no turn admitted on a clean session: all-null snapshot.
fn prompt_submit(_req: &RpcRequest) -> Value {
    batch_q_result("prompt.submit")
}

/// `rollback.restore` — no checkpoint to restore: a failed, empty restore.
fn rollback_restore(_req: &RpcRequest) -> Value {
    batch_q_result("rollback.restore")
}

/// `session.compress` — no live session to compress: all-null snapshot.
fn session_compress(_req: &RpcRequest) -> Value {
    batch_q_result("session.compress")
}

/// `session.save` — no stored session to save: no file written.
fn session_save(_req: &RpcRequest) -> Value {
    batch_q_result("session.save")
}

/// `slash.exec` — no slash command run: the all-null execution snapshot.
fn slash_exec(_req: &RpcRequest) -> Value {
    batch_q_result("slash.exec")
}

// ── read-only / no-op / fail-open methods (F6-RPC-R) ───────────────────────────────────────────
// Catalog names: connectors.policy.get, connectors.tools, file.attach,
// groups.attachment.download, groups.attachment.upload, groups.context,
// groups.log, groups.replica_state, groups.state, pdf.attach, session.redirect,
// session.steer.
//
// Each payload is pinned byte-for-byte by `rpc_batch_r.json`, generated from the
// pinned Python Pydantic result models (`gen_rpc_batch_r_fixtures.py`) by calling
// each method's documented clean-home / fail-open / no-op snapshot. The probe
// inputs select the deterministic answer a fresh profile produces when there is
// no attached file/PDF, no hosted room or attachment, no connector policy layers
// or tool cache and no live session to correct: an unattached file/PDF, a
// missing-room/attachment fail-open, a deny-all policy with no layers, an empty
// connector tool cache and a rejected correction. All real-system reads (the
// room id, gateway id, event id, actor id, attachment id and connector name) are
// pinned to fixed clean-home values. No install id, cwd, process epoch, live
// account or host fact is invented. Stateful and host-dependent paths stay
// Python-only.

/// Parsed golden payloads, keyed by exact catalog method name. `serde_json`'s
/// `preserve_order` feature keeps the Python `model_dump_json` field order, so
/// every handler returns the recorded wire bytes unchanged.
static BATCH_R_RESULTS: OnceLock<Value> = OnceLock::new();

fn batch_r_result(method: &str) -> Value {
    let results = BATCH_R_RESULTS.get_or_init(|| {
        match serde_json::from_str::<Value>(include_str!(
            "../../../migration/fixtures/contracts/rpc_batch_r.json"
        )) {
            Ok(parsed) => parsed,
            Err(_) => json!({}),
        }
    });
    results.get(method).cloned().unwrap_or(Value::Null)
}

/// `connectors.policy.get` — no policy layers on a clean profile: the deny-all
/// fail-closed snapshot.
fn connectors_policy_get(_req: &RpcRequest) -> Value {
    batch_r_result("connectors.policy.get")
}

/// `connectors.tools` — no tool cache on a clean profile: an empty, stale catalog.
fn connectors_tools(_req: &RpcRequest) -> Value {
    batch_r_result("connectors.tools")
}

/// `file.attach` — no attached file: the all-empty fail-open result.
fn file_attach(_req: &RpcRequest) -> Value {
    batch_r_result("file.attach")
}

/// `groups.attachment.download` — no such attachment: a missing, byte-empty download.
fn groups_attachment_download(_req: &RpcRequest) -> Value {
    batch_r_result("groups.attachment.download")
}

/// `groups.attachment.upload` — upload of an absent attachment: no-op, no bytes stored.
fn groups_attachment_upload(_req: &RpcRequest) -> Value {
    batch_r_result("groups.attachment.upload")
}

/// `groups.context` — no stored room context/event: an empty purpose with a pinned event.
fn groups_context(_req: &RpcRequest) -> Value {
    batch_r_result("groups.context")
}

/// `groups.log` — no room events: an empty replay with zero counters.
fn groups_log(_req: &RpcRequest) -> Value {
    batch_r_result("groups.log")
}

/// `groups.replica_state` — no such replica: an empty roster with zero seq/bytes.
fn groups_replica_state(_req: &RpcRequest) -> Value {
    batch_r_result("groups.replica_state")
}

/// `groups.state` — no such room: an empty, unknown-status room snapshot.
fn groups_state(_req: &RpcRequest) -> Value {
    batch_r_result("groups.state")
}

/// `pdf.attach` — no attached PDF: the all-empty fail-open result.
fn pdf_attach(_req: &RpcRequest) -> Value {
    batch_r_result("pdf.attach")
}

/// `session.redirect` — no live session to correct: the rejected fail-open result.
fn session_redirect(_req: &RpcRequest) -> Value {
    batch_r_result("session.redirect")
}

/// `session.steer` — no live session to steer: the rejected fail-open result.
fn session_steer(_req: &RpcRequest) -> Value {
    batch_r_result("session.steer")
}

// ── no-op / fail-open methods (F6-RPC-S) ────────────────────────────────────────────────────────
// Catalog names: connectors.connect, connectors.policy.set, groups.demote,
// groups.disband, groups.discard, groups.peer.register, groups.promote,
// groups.replicate, groups.retry, pet.hatch, profiles.configure,
// session.workspace.move.
//
// Each payload is pinned byte-for-byte by `rpc_batch_s.json`, generated from the
// pinned Python Pydantic result models (`gen_rpc_batch_s_fixtures.py`) by calling
// each method's documented clean-home / fail-open / no-op snapshot. The probe
// inputs select the deterministic answer a fresh profile produces when there is
// no hosted room/task, no configured provider or connector account, no profile
// to reconfigure, no hatchable pet, no session workspace and no room authority
// to change: empty/scalar fail-open receipts, a deny-all policy, an all-null
// configure/hatch snapshot and an empty settled connect operation. All real
// system reads (room id, gateway id, task/thread/turn id, operation id and
// revision) are pinned to fixed clean-home values. No install id, cwd, process
// epoch, live account or host fact is invented. Stateful and host-dependent
// paths stay Python-only.

/// Parsed golden payloads, keyed by exact catalog method name. `serde_json`'s
/// `preserve_order` feature keeps the Python `model_dump_json` field order, so
/// every handler returns the recorded wire bytes unchanged.
static BATCH_S_RESULTS: OnceLock<Value> = OnceLock::new();

fn batch_s_result(method: &str) -> Value {
    let results = BATCH_S_RESULTS.get_or_init(|| {
        match serde_json::from_str::<Value>(include_str!(
            "../../../migration/fixtures/contracts/rpc_batch_s.json"
        )) {
            Ok(parsed) => parsed,
            Err(_) => json!({}),
        }
    });
    results.get(method).cloned().unwrap_or(Value::Null)
}

/// `connectors.connect` — no hosted connector: a settled operation with no targets.
fn connectors_connect(_req: &RpcRequest) -> Value {
    batch_s_result("connectors.connect")
}

/// `connectors.policy.set` — no layers set: the deny-all fail-closed policy.
fn connectors_policy_set(_req: &RpcRequest) -> Value {
    batch_s_result("connectors.policy.set")
}

/// `groups.demote` — no such room: a fail-open authority snapshot.
fn groups_demote(_req: &RpcRequest) -> Value {
    batch_s_result("groups.demote")
}

/// `groups.disband` — no such room: an empty tombstone.
fn groups_disband(_req: &RpcRequest) -> Value {
    batch_s_result("groups.disband")
}

/// `groups.discard` — no task to discard: nothing discarded, empty receipt.
fn groups_discard(_req: &RpcRequest) -> Value {
    batch_s_result("groups.discard")
}

/// `groups.peer.register` — no peer to register: fail-open registration.
fn groups_peer_register(_req: &RpcRequest) -> Value {
    batch_s_result("groups.peer.register")
}

/// `groups.promote` — no such room: a fail-open authority snapshot.
fn groups_promote(_req: &RpcRequest) -> Value {
    batch_s_result("groups.promote")
}

/// `groups.replicate` — no such room: an empty roster with zero seq/bytes.
fn groups_replicate(_req: &RpcRequest) -> Value {
    batch_s_result("groups.replicate")
}

/// `groups.retry` — no task to retry: nothing retried, empty receipt.
fn groups_retry(_req: &RpcRequest) -> Value {
    batch_s_result("groups.retry")
}

/// `pet.hatch` — no pet in the manifest: no-op with an all-null sprite.
fn pet_hatch(_req: &RpcRequest) -> Value {
    batch_s_result("pet.hatch")
}

/// `profiles.configure` — no profile settings to apply: nothing applied.
fn profiles_configure(_req: &RpcRequest) -> Value {
    batch_s_result("profiles.configure")
}

/// `session.workspace.move` — no live session workspace: empty-cwd fail-open.
fn session_workspace_move(_req: &RpcRequest) -> Value {
    batch_s_result("session.workspace.move")
}

// ── no-op / fail-open methods (F6-RPC-T) ────────────────────────────────────────────────────────
// Catalog names: groups.continue, groups.create, groups.rename, groups.send,
// model.save_key, projects.add_folder, projects.get, projects.remove_folder,
// projects.set_primary, projects.update, session.create, session.cwd.set.
//
// Each payload is pinned byte-for-byte by `rpc_batch_t.json`, generated from the
// pinned Python Pydantic result models (`gen_rpc_batch_t_fixtures.py`) by calling
// each method's documented clean-home / fail-open / no-op snapshot. The probe
// inputs select the deterministic answer a fresh profile produces when there is
// no stored project, saved model key, hosted room, room event, room authority
// or session state: an all-default config snapshot, empty project/provider/room
// rows and a zeroed session create. All real-system reads (room id, gateway id
// and session id) are pinned to fixed clean-home values. No install id, cwd,
// process epoch, live account or host fact is invented. Stateful and
// host-dependent paths stay Python-only.

/// Parsed golden payloads, keyed by exact catalog method name. `serde_json`'s
/// `preserve_order` feature keeps the Python `model_dump_json` field order, so
/// every handler returns the recorded wire bytes unchanged.
static BATCH_T_RESULTS: OnceLock<Value> = OnceLock::new();

fn batch_t_result(method: &str) -> Value {
    let results = BATCH_T_RESULTS.get_or_init(|| {
        match serde_json::from_str::<Value>(include_str!(
            "../../../migration/fixtures/contracts/rpc_batch_t.json"
        )) {
            Ok(parsed) => parsed,
            Err(_) => json!({}),
        }
    });
    results.get(method).cloned().unwrap_or(Value::Null)
}

/// `groups.continue` — no hosted room to continue: not continued, empty event.
fn groups_continue(_req: &RpcRequest) -> Value {
    batch_t_result("groups.continue")
}

/// `groups.create` — no room to create: the empty room row.
fn groups_create(_req: &RpcRequest) -> Value {
    batch_t_result("groups.create")
}

/// `groups.rename` — no room to rename: the empty room row.
fn groups_rename(_req: &RpcRequest) -> Value {
    batch_t_result("groups.rename")
}

/// `groups.send` — no hosted room: not accepted, no driver started.
fn groups_send(_req: &RpcRequest) -> Value {
    batch_t_result("groups.send")
}

/// `model.save_key` — no saved model key: the empty provider row.
fn model_save_key(_req: &RpcRequest) -> Value {
    batch_t_result("model.save_key")
}

/// `projects.add_folder` — no stored project: the empty project row.
fn projects_add_folder(_req: &RpcRequest) -> Value {
    batch_t_result("projects.add_folder")
}

/// `projects.get` — no stored project on a clean home: the empty project row.
fn projects_get(_req: &RpcRequest) -> Value {
    batch_t_result("projects.get")
}

/// `projects.remove_folder` — no stored project: the empty project row.
fn projects_remove_folder(_req: &RpcRequest) -> Value {
    batch_t_result("projects.remove_folder")
}

/// `projects.set_primary` — no stored project: the empty project row.
fn projects_set_primary(_req: &RpcRequest) -> Value {
    batch_t_result("projects.set_primary")
}

/// `projects.update` — no stored project: the empty project row.
fn projects_update(_req: &RpcRequest) -> Value {
    batch_t_result("projects.update")
}

/// `session.create` — no live session: the zeroed session-create snapshot.
fn session_create(_req: &RpcRequest) -> Value {
    batch_t_result("session.create")
}

/// `session.cwd.set` — no live session cwd: the all-default config snapshot.
fn session_cwd_set(_req: &RpcRequest) -> Value {
    batch_t_result("session.cwd.set")
}

// ── no-op / fail-open methods (F6-RPC-U) ────────────────────────────────────────────────────────
// Catalog names: connectors.accounts.rename, display.switchSandboxImage,
// groups.peer.invite, profiles.create, session.activate, session.branch,
// session.branch_stored, session.branch_whole, session.resume.
//
// Each payload is pinned byte-for-byte by `rpc_batch_u.json`, generated from the
// pinned Python Pydantic result models (`gen_rpc_batch_u_fixtures.py`) by calling
// each method's documented clean-home / fail-open / no-op snapshot. The probe
// inputs select the deterministic answer a fresh profile produces when there is
// no hosted connector account, no pending sandbox-image switch, no hosted room
// link, no profile to create and no live session to resume/activate/branch: an
// inactive account row, an unsupported display snapshot, an empty room catalog
// with an unavailable endpoint, an empty profile-create receipt and zeroed
// session snapshots. All real-system reads (session id, connection id, profile
// and wall clock) are pinned to fixed clean-home values. No install id, cwd,
// process epoch, live account or host fact is invented. Stateful and
// host-dependent paths stay Python-only.

/// Parsed golden payloads, keyed by exact catalog method name. `serde_json`'s
/// `preserve_order` feature keeps the Python `model_dump_json` field order, so
/// every handler returns the recorded wire bytes unchanged.
static BATCH_U_RESULTS: OnceLock<Value> = OnceLock::new();

fn batch_u_result(method: &str) -> Value {
    let results = BATCH_U_RESULTS.get_or_init(|| {
        match serde_json::from_str::<Value>(include_str!(
            "../../../migration/fixtures/contracts/rpc_batch_u.json"
        )) {
            Ok(parsed) => parsed,
            Err(_) => json!({}),
        }
    });
    results.get(method).cloned().unwrap_or(Value::Null)
}

/// `connectors.accounts.rename` — no hosted account to rename: an inactive row.
fn connectors_accounts_rename(_req: &RpcRequest) -> Value {
    batch_u_result("connectors.accounts.rename")
}

/// `display.switchSandboxImage` — no pending image switch: unsupported display.
fn display_switch_sandbox_image(_req: &RpcRequest) -> Value {
    batch_u_result("display.switchSandboxImage")
}

/// `groups.peer.invite` — no hosted room link: empty catalog, unavailable endpoint.
fn groups_peer_invite(_req: &RpcRequest) -> Value {
    batch_u_result("groups.peer.invite")
}

/// `profiles.create` — a clean profile-create receipt with nothing mirrored.
fn profiles_create(_req: &RpcRequest) -> Value {
    batch_u_result("profiles.create")
}

/// `session.activate` — no live session to attach to: the zeroed snapshot.
fn session_activate(_req: &RpcRequest) -> Value {
    batch_u_result("session.activate")
}

/// `session.branch` — no live session to fork: the zeroed branch snapshot.
fn session_branch(_req: &RpcRequest) -> Value {
    batch_u_result("session.branch")
}

/// `session.branch_stored` — no stored parent: an empty whole-session branch.
fn session_branch_stored(_req: &RpcRequest) -> Value {
    batch_u_result("session.branch_stored")
}

/// `session.branch_whole` — no live session: an empty branch, transcript omitted.
fn session_branch_whole(_req: &RpcRequest) -> Value {
    batch_u_result("session.branch_whole")
}

/// `session.resume` — no live resume target: the zeroed snapshot.
fn session_resume(_req: &RpcRequest) -> Value {
    batch_u_result("session.resume")
}

/// Handler registry, keyed by the exact method names from the frozen catalog.
///
/// Implemented methods (260):
///   * `tools.list`, `tools.show`, `toolsets.list` — mirrored tool names/schemas.
///   * `config.get`, `config.show` — read-only config-key lookups.
///   * `commands.catalog`, `command.resolve` — mirrored command catalog data.
///   * `client.capabilities` — documented real Rust capabilities.
///   * `session.list`, `session.active_list`, `session.most_recent`,
///     `session.status`, `agents.list` — read-only facts from `RpcContext`.
///   * `ping`, `gateway.capabilities`, `i18n.languages`, `mcp.catalog` — pinned
///     liveness/build/install-tree catalog snapshots.
///   * `approval.pending`, `usage.bars`, `session.usage`, `plugins.list`,
///     `onboarding.state`, `process.list` — pinned canonical empty / fail-open
///     / zero-state Python results; live runtime state stays Python-only.
///   * `billing.state`, `delegation.status`, `i18n.catalog`,
///     `mcp.servers.list`, `pet.info.meta`, `plugins.catalog.lookup`,
///     `session.events.stats`, `shared_metrics.status`, `spawn_tree.list`,
///     `subscription.state`, `vault.list`, `verification.status` — pinned
///     clean-home / fail-open / zero-state results from `rpc_batch_c.json`;
///     live accounts, sessions, installs and plugins stay Python-only.
///   * `billing.charge_status`, `complete.path`, `complete.slash`,
///     `free_tier.status`, `learning.detail`, `learning.frames`, `pet.cells`,
///     `pet.generate.status`, `pet.info`, `projects.list`, `subagent.roster`,
///     `vault.sources` — pinned clean-home / fail-open / empty results from
///     `rpc_batch_d.json`; host facts, accounts, sessions and cwd stay Python-only.
///   * `billing.auto_reload`, `billing.charge`, `billing.keep_going_on_credits`,
///     `cron.manage`, `display.thumbnail`, `free_tier.ack_notice`,
///     `free_tier.claim_nudge`, `groups.list`, `image.render`, `learning.delete`,
///     `learning.edit`, `mcp.servers.status`, `subscription.change`,
///     `subscription.preview`, `subscription.upgrade` — pinned clean-home /
///     fail-open / empty results from `rpc_batch_e.json`; host facts, accounts,
///     sessions, room stores and the wall clock stay Python-only.
///   * `bot_relay.outbox.drain`, `bot_relay.roster.sync`,
///     `free_tier.challenge_result`, `free_tier.provision`, `subscription.resume`,
///     `wake.pause`, `wake.resume`, `wake.stop`, `shared_metrics.desktop_daily`,
///     `shared_metrics.desktop_dislike`, `shared_metrics.desktop_feature_use`,
///     `shared_metrics.desktop_friction`, `shared_metrics.desktop_onboarding`,
///     `shared_metrics.slash_command`, `shared_metrics.update_run` — pinned
///     clean-home / fail-open / no-op results from `rpc_batch_f.json`; live
///     accounts, sessions, wake ownership and host facts stay Python-only.
///   * `pet.thumb`, `pet.gallery`, `pet.cancel`, `shared_metrics.startup_latency`,
///     `process.stop`, `skills.reload`, `display.lease.release`, `plugins.manage`,
///     `image.generate`, `browser.manage`, `wake.start`, `reload.mcp` — pinned
///     clean-home / fail-open / no-op results from `rpc_batch_g.json`; installed
///     pets, live processes, skills, image/browser/wake backends and host facts
///     stay Python-only.
///   * `pet.disable`, `vault.lock`, `delegation.pause`, `voice.tts`, `wake.feed`,
///     `request.answer`, `clarify.lock`, `mcp.servers.oauth.poll/cancel/callback`,
///     `skills.manage`, `pet.scale`, `vault.source.set`, `vault.remove`,
///     `bot_relay.reply` — pinned clean-home / fail-open / no-op results from
///     `rpc_batch_h.json`; open requests, OAuth flows, wake listeners, skills,
///     vault items, active pets and host facts stay Python-only.
///   * `session.close`, `shared_metrics.set`, `pet.remove`, `setup.status`,
///     `setup.runtime_check`, `projects.set_active`, `projects.discover_repos`,
///     `projects.tree`, `projects.record_repos`, `projects.project_sessions`,
///     `voice.toggle`, `session.foreign.list` — pinned clean-home / fail-open /
///     no-op results from `rpc_batch_i.json`; live sessions, configured projects,
///     installed pets, accounts and host facts stay Python-only.
///   * `cli.exec`, `session.events.since`, `connectors.accounts`,
///     `connectors.catalog`, `connectors.list`, `system.battery`,
///     `display.status`, `display.stop`, `wake.status`, `project.facts`,
///     `projects.for_cwd`, `machine.facts` — pinned clean-home / fail-open /
///     no-op results from `rpc_batch_j.json`; blocked CLI calls, empty replays,
///     connector/display/wake/battery state and host facts at their clean-home
///     snapshots; live sessions, accounts and host-dependent paths stay Python-only.
///   * `voice.record`, `paste.collapse`, `insights.get`, `reload.env`,
///     `groups.capabilities`, `model.options`, `profiles.get_asset`,
///     `profiles.describe`, `profiles.list`, `diagnostics.share_nous`,
///     `onboarding.set_run`, `profiles.set_asset` — pinned clean-home /
///     fail-open / no-op results from `rpc_batch_k.json`; stopped voice, a
///     collapsed paste, an empty session store, an empty `.env` reload, a clean
///     machine, an empty provider picker, clean profiles and onboarding, and a
///     stubbed diagnostics upload; the install identity, provider inventory,
///     profile store, session store and host stamps are pinned to clean-home
///     snapshots, and live accounts, profiles and host-dependent paths stay
///     Python-only.
///   * `handoff.state`, `session.control.read`, `session.context_breakdown`,
///     `session.history`, `input.detect_drop`, `onboarding.skip`,
///     `subagent.list`, `subagent.tail`, `subagent.interrupt`, `subagent.steer`,
///     `rollback.list`, `rollback.diff` — pinned clean-home / fail-open / no-op
///     results from `rpc_batch_l.json`; the empty live session, subagent roster
///     and checkpoint store are pinned to clean-home snapshots, and live
///     sessions, accounts and host-dependent paths stay Python-only.
///   * `handoff.fail`, `image.detach`, `session.undo`, `session.title`,
///     `session.interrupt`, `terminal.resize`, `approval.received`,
///     `session.set_hidden`, `clipboard.paste`, `approval.respond`,
///     `session.archive`, `session.control` — pinned clean-home / fail-open /
///     no-op results from `rpc_batch_m.json`; the empty live session is pinned
///     to a clean-home snapshot and live approvals, handoffs, goals, sessions,
///     accounts and host-dependent paths stay Python-only.
///   * `tools.configure`, `mcp.servers.add`, `mcp.servers.test`,
///     `mcp.servers.set_api_key`, `mcp.servers.remove`, `projects.create`,
///     `display.install`, `display.start`, `display.observe`,
///     `display.lease.acquire`, `process.kill`, `spawn_tree.save`,
///     `spawn_tree.load`, `vault.unlock`, `vault.add` — pinned clean-home /
///     fail-open / no-op results from `rpc_batch_n.json`; an empty toolset
///     change, an MCP add/test/set-key/remove cycle, one clean project, a
///     pinned headless-display host, a fake process registry, fixed spawn-tree
///     snapshots and a fake vault backend/clean store. The display runtime,
///     process registry, wall clock, vault inventory, MCP probe and spawn-tree
///     root are pinned to clean-home snapshots; live processes, displays,
///     accounts and host-dependent paths stay Python-only.
///   * `billing.step_up`, `model.disconnect`, `vault.preview.fill`,
///     `session.foreign.preview`, `session.foreign.import`, `pet.select`,
///     `pet.export`, `mcp.servers.oauth.start`, `handoff.request`,
///     `onboarding.start`, `prompt.btw`, `shell.exec` — pinned clean-home /
///     fail-open / no-op results from `rpc_batch_o.json`; a logged-out billing
///     step-up, an absent provider credential, an unfillable login, an unknown
///     foreign session, no pet to adopt/export, an unconfigured OAuth flow, an
///     unqueued handoff, a fresh onboarding start and a side task that never
///     spawned. Session keys, task/run ids, foreign-session id and wall clock
///     are pinned to clean-home snapshots; live accounts, sessions, providers,
///     pets and host-dependent paths stay Python-only.
///   * `bot_relay.deliver`, `connection.respond`, `connectors.operation.wake`,
///     `groups.approve`, `groups.peer.revoke`, `groups.stop`, `llm.oneshot`,
///     `message.react`, `pet.rename`, `preview.restart`, `prompt.background`,
///     `session.delete` — pinned clean-home / fail-open / no-op results from
///     `rpc_batch_p.json`; an empty relayed reply, a no-op connection answer and
///     wake, zero cancelled work, an unsettled approval/grant, an empty
///     completion, no reaction rows, a not-found pet rename, no preview or
///     background agent and no session to delete. Task ids and the session row
///     id are pinned to clean-home snapshots; live bot chats, connection
///     operations, rooms, providers, pets, sessions and host-dependent paths
///     stay Python-only.
///   * `connectors.accounts.remove`, `connectors.operation.status`,
///     `image.attach`, `image.attach_bytes`, `pet.generate`, `projects.archive`,
///     `projects.delete`, `prompt.submit`, `rollback.restore`,
///     `session.compress`, `session.save`, `slash.exec` — pinned clean-home /
///     fail-open / no-op results from `rpc_batch_q.json`; a settled-empty
///     connector operation, an idempotent account removal, unattached images,
///     a no-op submit/compress, a failed restore, empty project stores and an
///     all-null slash execution. The operation id, connection id, connector name
///     and operation deadline are pinned to clean-home snapshots; live
///     connectors, images, pets, projects, sessions and host-dependent paths
///     stay Python-only.
///   * `connectors.policy.get`, `connectors.tools`, `file.attach`,
///     `groups.attachment.download`, `groups.attachment.upload`, `groups.context`,
///     `groups.log`, `groups.replica_state`, `groups.state`, `pdf.attach`,
///     `session.redirect`, `session.steer` — pinned clean-home / fail-open /
///     no-op results from `rpc_batch_r.json`; an unattached file/PDF, a
///     missing-room/attachment fail-open, a deny-all connector policy with no
///     layers, an empty tool cache and a rejected session correction. The room
///     id, gateway id, event id, actor id, attachment id and connector name are
///     pinned to clean-home snapshots; live rooms, attachments, connectors,
///     files, sessions and host-dependent paths stay Python-only.
///   * `connectors.connect`, `connectors.policy.set`, `groups.demote`,
///     `groups.disband`, `groups.discard`, `groups.peer.register`,
///     `groups.promote`, `groups.replicate`, `groups.retry`, `pet.hatch`,
///     `profiles.configure`, `session.workspace.move` — pinned clean-home /
///     fail-open / no-op results from `rpc_batch_s.json`; an empty settled
///     connect operation, a deny-all policy, fail-open room authority/receipt
///     snapshots, an all-null configure/hatch result and an empty-cwd workspace
///     move. Room/gateway/task ids, the operation id and policy revision are
///     pinned to clean-home snapshots; live rooms, tasks, profiles, pets,
///     sessions and host-dependent paths stay Python-only.
///   * `groups.continue`, `groups.create`, `groups.rename`, `groups.send`,
///     `model.save_key`, `projects.add_folder`, `projects.get`,
///     `projects.remove_folder`, `projects.set_primary`, `projects.update`,
///     `session.create`, `session.cwd.set` — pinned clean-home / fail-open /
///     no-op results from `rpc_batch_t.json`; empty project/provider/room rows,
///     a zeroed session create and an all-default config snapshot. Room,
///     gateway and session ids are pinned to clean-home snapshots; live rooms,
///     projects, sessions and host-dependent paths stay Python-only.
///   * `connectors.accounts.rename`, `display.switchSandboxImage`,
///     `groups.peer.invite`, `profiles.create`, `session.activate`,
///     `session.branch`, `session.branch_stored`, `session.branch_whole`,
///     `session.resume` — pinned clean-home / fail-open / no-op results from
///     `rpc_batch_u.json`; an inactive account row, an unsupported display, an
///     empty room catalog with an unavailable endpoint, an empty profile-create
///     receipt and zeroed session resume/activate/branch snapshots. Session,
///     connection and profile ids and the wall clock are pinned to clean-home
///     snapshots; live rooms, displays, accounts, profiles, sessions and
///     host-dependent paths stay Python-only.
///
/// All other catalog methods remain unimplemented. Table-driven on purpose —
/// no `if name == ...` ladder.
pub static HANDLERS: &[(&str, Handler)] = &[
    ("tools.list", Handler::Plain(tools_list)),
    ("tools.show", Handler::Plain(tools_show)),
    ("toolsets.list", Handler::Plain(toolsets_list)),
    ("config.get", Handler::Plain(config_get)),
    ("config.show", Handler::Plain(config_show)),
    ("commands.catalog", Handler::Plain(commands_catalog)),
    ("command.resolve", Handler::Plain(command_resolve)),
    ("client.capabilities", Handler::Plain(client_capabilities)),
    ("session.list", Handler::WithContext(session_list)),
    (
        "session.active_list",
        Handler::WithContext(session_active_list),
    ),
    (
        "session.most_recent",
        Handler::WithContext(session_most_recent),
    ),
    ("session.status", Handler::WithContext(session_status)),
    ("agents.list", Handler::WithContext(agents_list)),
    ("ping", Handler::Plain(ping)),
    ("gateway.capabilities", Handler::Plain(gateway_capabilities)),
    ("i18n.languages", Handler::Plain(i18n_languages)),
    ("mcp.catalog", Handler::Plain(mcp_catalog)),
    ("approval.pending", Handler::Plain(approval_pending)),
    ("usage.bars", Handler::Plain(usage_bars)),
    ("session.usage", Handler::Plain(session_usage)),
    ("plugins.list", Handler::Plain(plugins_list)),
    ("onboarding.state", Handler::Plain(onboarding_state)),
    ("process.list", Handler::Plain(process_list)),
    ("billing.state", Handler::Plain(billing_state)),
    ("delegation.status", Handler::Plain(delegation_status)),
    ("i18n.catalog", Handler::Plain(i18n_catalog)),
    ("mcp.servers.list", Handler::Plain(mcp_servers_list)),
    ("pet.info.meta", Handler::Plain(pet_info_meta)),
    (
        "plugins.catalog.lookup",
        Handler::Plain(plugins_catalog_lookup),
    ),
    ("session.events.stats", Handler::Plain(session_events_stats)),
    (
        "shared_metrics.status",
        Handler::Plain(shared_metrics_status),
    ),
    ("spawn_tree.list", Handler::Plain(spawn_tree_list)),
    ("subscription.state", Handler::Plain(subscription_state)),
    ("vault.list", Handler::Plain(vault_list)),
    ("verification.status", Handler::Plain(verification_status)),
    (
        "billing.charge_status",
        Handler::Plain(billing_charge_status),
    ),
    ("complete.path", Handler::Plain(complete_path)),
    ("complete.slash", Handler::Plain(complete_slash)),
    ("free_tier.status", Handler::Plain(free_tier_status)),
    ("learning.detail", Handler::Plain(learning_detail)),
    ("learning.frames", Handler::Plain(learning_frames)),
    ("pet.cells", Handler::Plain(pet_cells)),
    ("pet.generate.status", Handler::Plain(pet_generate_status)),
    ("pet.info", Handler::Plain(pet_info)),
    ("projects.list", Handler::Plain(projects_list)),
    ("subagent.roster", Handler::Plain(subagent_roster)),
    ("vault.sources", Handler::Plain(vault_sources)),
    ("billing.auto_reload", Handler::Plain(billing_auto_reload)),
    ("billing.charge", Handler::Plain(billing_charge)),
    (
        "billing.keep_going_on_credits",
        Handler::Plain(billing_keep_going_on_credits),
    ),
    ("cron.manage", Handler::Plain(cron_manage)),
    ("display.thumbnail", Handler::Plain(display_thumbnail)),
    ("free_tier.ack_notice", Handler::Plain(free_tier_ack_notice)),
    (
        "free_tier.claim_nudge",
        Handler::Plain(free_tier_claim_nudge),
    ),
    ("groups.list", Handler::Plain(groups_list)),
    ("image.render", Handler::Plain(image_render)),
    ("learning.delete", Handler::Plain(learning_delete)),
    ("learning.edit", Handler::Plain(learning_edit)),
    ("mcp.servers.status", Handler::Plain(mcp_servers_status)),
    ("subscription.change", Handler::Plain(subscription_change)),
    ("subscription.preview", Handler::Plain(subscription_preview)),
    ("subscription.upgrade", Handler::Plain(subscription_upgrade)),
    (
        "bot_relay.outbox.drain",
        Handler::Plain(bot_relay_outbox_drain),
    ),
    (
        "bot_relay.roster.sync",
        Handler::Plain(bot_relay_roster_sync),
    ),
    (
        "free_tier.challenge_result",
        Handler::Plain(free_tier_challenge_result),
    ),
    ("free_tier.provision", Handler::Plain(free_tier_provision)),
    ("subscription.resume", Handler::Plain(subscription_resume)),
    ("wake.pause", Handler::Plain(wake_pause)),
    ("wake.resume", Handler::Plain(wake_resume)),
    ("wake.stop", Handler::Plain(wake_stop)),
    (
        "shared_metrics.desktop_daily",
        Handler::Plain(shared_metrics_desktop_daily),
    ),
    (
        "shared_metrics.desktop_dislike",
        Handler::Plain(shared_metrics_desktop_dislike),
    ),
    (
        "shared_metrics.desktop_feature_use",
        Handler::Plain(shared_metrics_desktop_feature_use),
    ),
    (
        "shared_metrics.desktop_friction",
        Handler::Plain(shared_metrics_desktop_friction),
    ),
    (
        "shared_metrics.desktop_onboarding",
        Handler::Plain(shared_metrics_desktop_onboarding),
    ),
    (
        "shared_metrics.slash_command",
        Handler::Plain(shared_metrics_slash_command),
    ),
    (
        "shared_metrics.update_run",
        Handler::Plain(shared_metrics_update_run),
    ),
    ("pet.thumb", Handler::Plain(pet_thumb)),
    ("pet.gallery", Handler::Plain(pet_gallery)),
    ("pet.cancel", Handler::Plain(pet_cancel)),
    (
        "shared_metrics.startup_latency",
        Handler::Plain(shared_metrics_startup_latency),
    ),
    ("process.stop", Handler::Plain(process_stop)),
    ("skills.reload", Handler::Plain(skills_reload)),
    (
        "display.lease.release",
        Handler::Plain(display_lease_release),
    ),
    ("plugins.manage", Handler::Plain(plugins_manage)),
    ("image.generate", Handler::Plain(image_generate)),
    ("browser.manage", Handler::Plain(browser_manage)),
    ("wake.start", Handler::Plain(wake_start)),
    ("reload.mcp", Handler::Plain(reload_mcp)),
    ("pet.disable", Handler::Plain(pet_disable)),
    ("vault.lock", Handler::Plain(vault_lock)),
    ("delegation.pause", Handler::Plain(delegation_pause)),
    ("voice.tts", Handler::Plain(voice_tts)),
    ("wake.feed", Handler::Plain(wake_feed)),
    ("request.answer", Handler::Plain(request_answer)),
    ("clarify.lock", Handler::Plain(clarify_lock)),
    (
        "mcp.servers.oauth.poll",
        Handler::Plain(mcp_servers_oauth_poll),
    ),
    (
        "mcp.servers.oauth.cancel",
        Handler::Plain(mcp_servers_oauth_cancel),
    ),
    (
        "mcp.servers.oauth.callback",
        Handler::Plain(mcp_servers_oauth_callback),
    ),
    ("skills.manage", Handler::Plain(skills_manage)),
    ("pet.scale", Handler::Plain(pet_scale)),
    ("vault.source.set", Handler::Plain(vault_source_set)),
    ("vault.remove", Handler::Plain(vault_remove)),
    ("bot_relay.reply", Handler::Plain(bot_relay_reply)),
    ("session.close", Handler::Plain(session_close)),
    ("shared_metrics.set", Handler::Plain(shared_metrics_set)),
    ("pet.remove", Handler::Plain(pet_remove)),
    ("setup.status", Handler::Plain(setup_status)),
    ("setup.runtime_check", Handler::Plain(setup_runtime_check)),
    ("projects.set_active", Handler::Plain(projects_set_active)),
    (
        "projects.discover_repos",
        Handler::Plain(projects_discover_repos),
    ),
    ("projects.tree", Handler::Plain(projects_tree)),
    (
        "projects.record_repos",
        Handler::Plain(projects_record_repos),
    ),
    (
        "projects.project_sessions",
        Handler::Plain(projects_project_sessions),
    ),
    ("voice.toggle", Handler::Plain(voice_toggle)),
    ("session.foreign.list", Handler::Plain(session_foreign_list)),
    ("cli.exec", Handler::Plain(cli_exec)),
    ("session.events.since", Handler::Plain(session_events_since)),
    ("connectors.accounts", Handler::Plain(connectors_accounts)),
    ("connectors.catalog", Handler::Plain(connectors_catalog)),
    ("connectors.list", Handler::Plain(connectors_list)),
    ("system.battery", Handler::Plain(system_battery)),
    ("display.status", Handler::Plain(display_status)),
    ("display.stop", Handler::Plain(display_stop)),
    ("wake.status", Handler::Plain(wake_status)),
    ("project.facts", Handler::Plain(project_facts)),
    ("projects.for_cwd", Handler::Plain(projects_for_cwd)),
    ("machine.facts", Handler::Plain(machine_facts)),
    ("voice.record", Handler::Plain(voice_record)),
    ("paste.collapse", Handler::Plain(paste_collapse)),
    ("insights.get", Handler::Plain(insights_get)),
    ("reload.env", Handler::Plain(reload_env)),
    ("groups.capabilities", Handler::Plain(groups_capabilities)),
    ("model.options", Handler::Plain(model_options)),
    ("profiles.get_asset", Handler::Plain(profiles_get_asset)),
    ("profiles.describe", Handler::Plain(profiles_describe)),
    ("profiles.list", Handler::Plain(profiles_list)),
    (
        "diagnostics.share_nous",
        Handler::Plain(diagnostics_share_nous),
    ),
    ("onboarding.set_run", Handler::Plain(onboarding_set_run)),
    ("profiles.set_asset", Handler::Plain(profiles_set_asset)),
    ("handoff.state", Handler::Plain(handoff_state)),
    ("session.control.read", Handler::Plain(session_control_read)),
    (
        "session.context_breakdown",
        Handler::Plain(session_context_breakdown),
    ),
    ("session.history", Handler::Plain(session_history)),
    ("input.detect_drop", Handler::Plain(input_detect_drop)),
    ("onboarding.skip", Handler::Plain(onboarding_skip)),
    ("subagent.list", Handler::Plain(subagent_list)),
    ("subagent.tail", Handler::Plain(subagent_tail)),
    ("subagent.interrupt", Handler::Plain(subagent_interrupt)),
    ("subagent.steer", Handler::Plain(subagent_steer)),
    ("rollback.list", Handler::Plain(rollback_list)),
    ("rollback.diff", Handler::Plain(rollback_diff)),
    ("handoff.fail", Handler::Plain(handoff_fail)),
    ("image.detach", Handler::Plain(image_detach)),
    ("session.undo", Handler::Plain(session_undo)),
    ("session.title", Handler::Plain(session_title)),
    ("session.interrupt", Handler::Plain(session_interrupt)),
    ("terminal.resize", Handler::Plain(terminal_resize)),
    ("approval.received", Handler::Plain(approval_received)),
    ("session.set_hidden", Handler::Plain(session_set_hidden)),
    ("clipboard.paste", Handler::Plain(clipboard_paste)),
    ("approval.respond", Handler::Plain(approval_respond)),
    ("session.archive", Handler::Plain(session_archive)),
    ("session.control", Handler::Plain(session_control)),
    ("tools.configure", Handler::Plain(tools_configure)),
    ("mcp.servers.add", Handler::Plain(mcp_servers_add)),
    ("mcp.servers.test", Handler::Plain(mcp_servers_test)),
    (
        "mcp.servers.set_api_key",
        Handler::Plain(mcp_servers_set_api_key),
    ),
    ("mcp.servers.remove", Handler::Plain(mcp_servers_remove)),
    ("projects.create", Handler::Plain(projects_create)),
    ("display.install", Handler::Plain(display_install)),
    ("display.start", Handler::Plain(display_start)),
    ("display.observe", Handler::Plain(display_observe)),
    (
        "display.lease.acquire",
        Handler::Plain(display_lease_acquire),
    ),
    ("process.kill", Handler::Plain(process_kill)),
    ("spawn_tree.save", Handler::Plain(spawn_tree_save)),
    ("spawn_tree.load", Handler::Plain(spawn_tree_load)),
    ("vault.unlock", Handler::Plain(vault_unlock)),
    ("vault.add", Handler::Plain(vault_add)),
    ("billing.step_up", Handler::Plain(billing_step_up)),
    ("model.disconnect", Handler::Plain(model_disconnect)),
    ("vault.preview.fill", Handler::Plain(vault_preview_fill)),
    (
        "session.foreign.preview",
        Handler::Plain(session_foreign_preview),
    ),
    (
        "session.foreign.import",
        Handler::Plain(session_foreign_import),
    ),
    ("pet.select", Handler::Plain(pet_select)),
    ("pet.export", Handler::Plain(pet_export)),
    (
        "mcp.servers.oauth.start",
        Handler::Plain(mcp_servers_oauth_start),
    ),
    ("handoff.request", Handler::Plain(handoff_request)),
    ("onboarding.start", Handler::Plain(onboarding_start)),
    ("prompt.btw", Handler::Plain(prompt_btw)),
    ("shell.exec", Handler::Plain(shell_exec)),
    ("bot_relay.deliver", Handler::Plain(bot_relay_deliver)),
    ("connection.respond", Handler::Plain(connection_respond)),
    (
        "connectors.operation.wake",
        Handler::Plain(connectors_operation_wake),
    ),
    ("groups.approve", Handler::Plain(groups_approve)),
    ("groups.peer.revoke", Handler::Plain(groups_peer_revoke)),
    ("groups.stop", Handler::Plain(groups_stop)),
    ("llm.oneshot", Handler::Plain(llm_oneshot)),
    ("message.react", Handler::Plain(message_react)),
    ("pet.rename", Handler::Plain(pet_rename)),
    ("preview.restart", Handler::Plain(preview_restart)),
    ("prompt.background", Handler::Plain(prompt_background)),
    ("session.delete", Handler::Plain(session_delete)),
    (
        "connectors.accounts.remove",
        Handler::Plain(connectors_accounts_remove),
    ),
    (
        "connectors.operation.status",
        Handler::Plain(connectors_operation_status),
    ),
    ("image.attach", Handler::Plain(image_attach)),
    ("image.attach_bytes", Handler::Plain(image_attach_bytes)),
    ("pet.generate", Handler::Plain(pet_generate)),
    ("projects.archive", Handler::Plain(projects_archive)),
    ("projects.delete", Handler::Plain(projects_delete)),
    ("prompt.submit", Handler::Plain(prompt_submit)),
    ("rollback.restore", Handler::Plain(rollback_restore)),
    ("session.compress", Handler::Plain(session_compress)),
    ("session.save", Handler::Plain(session_save)),
    ("slash.exec", Handler::Plain(slash_exec)),
    (
        "connectors.policy.get",
        Handler::Plain(connectors_policy_get),
    ),
    ("connectors.tools", Handler::Plain(connectors_tools)),
    ("file.attach", Handler::Plain(file_attach)),
    (
        "groups.attachment.download",
        Handler::Plain(groups_attachment_download),
    ),
    (
        "groups.attachment.upload",
        Handler::Plain(groups_attachment_upload),
    ),
    ("groups.context", Handler::Plain(groups_context)),
    ("groups.log", Handler::Plain(groups_log)),
    ("groups.replica_state", Handler::Plain(groups_replica_state)),
    ("groups.state", Handler::Plain(groups_state)),
    ("pdf.attach", Handler::Plain(pdf_attach)),
    ("session.redirect", Handler::Plain(session_redirect)),
    ("session.steer", Handler::Plain(session_steer)),
    ("connectors.connect", Handler::Plain(connectors_connect)),
    (
        "connectors.policy.set",
        Handler::Plain(connectors_policy_set),
    ),
    ("groups.demote", Handler::Plain(groups_demote)),
    ("groups.disband", Handler::Plain(groups_disband)),
    ("groups.discard", Handler::Plain(groups_discard)),
    ("groups.peer.register", Handler::Plain(groups_peer_register)),
    ("groups.promote", Handler::Plain(groups_promote)),
    ("groups.replicate", Handler::Plain(groups_replicate)),
    ("groups.retry", Handler::Plain(groups_retry)),
    ("pet.hatch", Handler::Plain(pet_hatch)),
    ("profiles.configure", Handler::Plain(profiles_configure)),
    (
        "session.workspace.move",
        Handler::Plain(session_workspace_move),
    ),
    ("groups.continue", Handler::Plain(groups_continue)),
    ("groups.create", Handler::Plain(groups_create)),
    ("groups.rename", Handler::Plain(groups_rename)),
    ("groups.send", Handler::Plain(groups_send)),
    ("model.save_key", Handler::Plain(model_save_key)),
    ("projects.add_folder", Handler::Plain(projects_add_folder)),
    ("projects.get", Handler::Plain(projects_get)),
    (
        "projects.remove_folder",
        Handler::Plain(projects_remove_folder),
    ),
    ("projects.set_primary", Handler::Plain(projects_set_primary)),
    ("projects.update", Handler::Plain(projects_update)),
    ("session.create", Handler::Plain(session_create)),
    ("session.cwd.set", Handler::Plain(session_cwd_set)),
    (
        "connectors.accounts.rename",
        Handler::Plain(connectors_accounts_rename),
    ),
    (
        "display.switchSandboxImage",
        Handler::Plain(display_switch_sandbox_image),
    ),
    ("groups.peer.invite", Handler::Plain(groups_peer_invite)),
    ("profiles.create", Handler::Plain(profiles_create)),
    ("session.activate", Handler::Plain(session_activate)),
    ("session.branch", Handler::Plain(session_branch)),
    (
        "session.branch_stored",
        Handler::Plain(session_branch_stored),
    ),
    ("session.branch_whole", Handler::Plain(session_branch_whole)),
    ("session.resume", Handler::Plain(session_resume)),
];

/// Whether `name` is part of the frozen 262-method catalog.
pub fn is_known_method(name: &str) -> bool {
    METHODS.contains(&name)
}

/// Validate `req` against the catalog and run a context-free handler if present.
/// Context-dependent session/agent methods report `NotImplemented` here; use
/// [`dispatch_with_context`] to serve them.
pub fn dispatch(req: &RpcRequest) -> DispatchOutcome {
    dispatch_impl(req, None)
}

/// Validate `req` against the catalog and run any registered handler, resolving
/// session/agent methods only against the facts in `ctx`.
pub fn dispatch_with_context(req: &RpcRequest, ctx: &RpcContext) -> DispatchOutcome {
    dispatch_impl(req, Some(ctx))
}

fn dispatch_impl(req: &RpcRequest, ctx: Option<&RpcContext>) -> DispatchOutcome {
    if !is_known_method(&req.method) {
        return DispatchOutcome::UnknownMethod;
    }
    let Some((_, handler)) = HANDLERS.iter().find(|(name, _)| *name == req.method) else {
        return DispatchOutcome::NotImplemented(req.method.clone());
    };
    match handler {
        Handler::Plain(handler) => DispatchOutcome::Handled(handler(req)),
        Handler::WithContext(handler) => match ctx {
            None => DispatchOutcome::NotImplemented(req.method.clone()),
            Some(ctx) => match handler(req, ctx) {
                Ok(value) => DispatchOutcome::Handled(value),
                Err(error) => DispatchOutcome::Error(error),
            },
        },
    }
}

impl RpcResponse {
    /// Build the wire response for a dispatch outcome, echoing the request id
    /// and naming the requested method in error data.
    pub fn from_outcome(req: &RpcRequest, outcome: DispatchOutcome) -> Self {
        let id = req.id.clone();
        let (result, error) = match outcome {
            DispatchOutcome::Handled(value) => (Some(value), None),
            DispatchOutcome::Error(error) => (None, Some(error)),
            DispatchOutcome::UnknownMethod => (
                None,
                Some(RpcError {
                    code: METHOD_NOT_FOUND_CODE,
                    message: "Method not found".to_string(),
                    data: Some(serde_json::json!({ "requested": req.method })),
                }),
            ),
            DispatchOutcome::NotImplemented(method) => (
                None,
                Some(RpcError {
                    code: METHOD_NOT_IMPLEMENTED_CODE,
                    message: "Method not implemented".to_string(),
                    data: Some(serde_json::json!({ "requested": method })),
                }),
            ),
        };
        Self {
            jsonrpc: "2.0".to_string(),
            id,
            result,
            error,
        }
    }
}
