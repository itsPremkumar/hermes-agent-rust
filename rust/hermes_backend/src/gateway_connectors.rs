//! Pure decision core for CONNECTORS / the LIVE TOOL REGISTRY.
//!
//! Ported from the real Python sources, with every observable value injected:
//!
//! * `tools/connectors/contract.py` — `TargetState`, `Actor`, `SettleReason`,
//!   `KINDS`, `RESOLVED_STATES`, the `TRANSITIONS` table and `resolves()` /
//!   `allowed()`. A `plugin`/`skill` row inherits the `mcp` edges, and counts
//!   `failed` as resolved, so a failed install does not hold the tool thread.
//! * `tools/connectors/live.py` + `operation.py` + `run.py` — one open operation
//!   per `(profile_key, session_key)`; `op_id` is the correlation id; the card
//!   never parks the tool thread (`connection.respond` only transitions + wakes).
//! * `tui_gateway/methods_connectors.py` — `connectors.list` / `connectors.connect`
//!   / `connection.respond` / `connectors.operation.status`; ownership is checked
//!   against the LIVE session record and the captured RPC origin; a compute-host
//!   session is refused (5033) before any connector work.
//! * `apps/desktop/src/store/connection-request.ts` — a `connection.update` /
//!   status frame is ignored when its `op_id` differs or its `seq` is not newer;
//!   a settled cache never takes another frame.
//! * `tools/connectors/gateway/names.py` — connector tool names are owned by the
//!   `connectors__` prefix; `connectors__execute` is a planner sentinel, not a
//!   callable tool. `tui_gateway/connector_payload.py` preserves `connect_url`
//!   but masks secret-shaped keys, so no secret value ever leaves this core.
//! * `hermes_cli/config_env_routing.py` + `hermes_cli/AGENTS.md` — an env key is
//!   decided by its UPPER_SNAKE shape (or by an injected registered-name set),
//!   and secrets belong in `.env`, never in `config.yaml`.
//!
//! # Purity
//!
//! No environment, clock, filesystem, config, store, socket or thread read.
//! Every fact (row status, profile stamps, op ids, key names, booleans) is
//! supplied by the caller. The redaction verdict carries only a key and an
//! action — never a value — so a host cannot accidentally emit a credential.
//!
//! # Deliberate hardening vs. Python
//!
//! An unbound caller profile stamp is refused here even in single-profile mode:
//! connector operations are always minted under a session's bound home, so an
//! unbound read can only be a launch-profile leak. Findings are structured
//! decisions, not composed prose; the host renders them.

use std::collections::BTreeSet;

use serde::Serialize;
use serde_json::Value;

/// `tools.connectors.gateway.names.CONNECTOR_NAME_PREFIX`.
pub const CONNECTOR_NAME_PREFIX: &str = "connectors__";
/// `tools.connectors.gateway.names.CONNECTOR_BATCH_SENTINEL` (not callable).
pub const CONNECTOR_BATCH_SENTINEL: &str = "connectors__execute";
/// `tools.connectors.operation.OPERATION_DEADLINE_SECONDS` (seconds).
pub const OPERATION_DEADLINE_SECONDS: i64 = 600;
/// `tools.connectors.run.WATCH_INTERVAL_SECONDS` (seconds).
pub const WATCH_INTERVAL_SECONDS: i64 = 5;
/// `tools.connectors.gateway.config.MAX_CALLS_PER_DISPATCH`.
pub const MAX_CALLS_PER_DISPATCH: usize = 10;
/// `tui_gateway.contracts.connectors.ConnectorSlug` pattern.
pub const CONNECTOR_NAME_PATTERN: &str = r"^[a-z0-9][a-z0-9_-]*$";
/// `tools.connectors.targets.ALIAS_PATTERN`.
pub const ALIAS_PATTERN: &str = r"^[a-z0-9][a-z0-9-]{0,31}$";
/// `hermes_cli.config_env_routing._ENV_SHAPE_RE.pattern`.
pub const ENV_SHAPE_PATTERN: &str = r"^[A-Z][A-Z0-9_]*$";
/// Python's `"default"` alias: the launch home, not `~/.hermes`.
pub const DEFAULT_PROFILE: &str = "default";

/// `tools.connectors.contract.TargetState` values, in Python declaration order.
pub const TARGET_STATES: [&str; 7] = [
    "pending",
    "initiated",
    "connected",
    "skipped",
    "failed",
    "expired",
    "not_connected",
];
/// `tools.connectors.contract.RESOLVED_STATES`.
pub const RESOLVED_STATES: [&str; 2] = ["connected", "skipped"];
/// `tools.connectors.contract.KINDS`.
pub const CONNECTOR_KINDS: [&str; 4] = ["connector", "mcp", "plugin", "skill"];
pub const CONNECTOR_RETURN_TARGETS: [&str; 3] = ["hermes-desktop", "hermes-desktop-dev", "portal"];
pub const CONNECTOR_INITIATORS: [&str; 3] = ["agent_tool", "desktop_page", "card_retry"];
/// `tools.connectors.contract.Actor` values.
pub const ACTORS: [&str; 3] = ["user", "backend_watcher", "clock"];
/// `tools.connectors.contract.SettleReason` values.
pub const SETTLE_REASONS: [&str; 4] = ["all_resolved", "continue", "deadline", "interrupt"];
/// `tools.connectors.targets.CONNECTOR_ACTIONS`.
pub const CONNECTOR_ACTIONS: [&str; 5] = ["display", "status", "connect", "reconnect", "rename"];
/// `tools.connectors.targets.MCP_ACTIONS`.
pub const MCP_ACTIONS: [&str; 3] = ["install", "enable", "authorize"];
/// `tools.connectors.gateway.wire.ConnectionStatus` (the gateway's six states).
pub const CONNECTION_STATUSES: [&str; 6] = [
    "pending", "active", "failed", "expired", "revoked", "inactive",
];
/// `tui_gateway.connector_payload` mask-always keys (lower-cased, sorted).
pub const REDACT_EXACT_KEYS: [&str; 5] = [
    "authorization",
    "cookie",
    "credentials",
    "proxy-authorization",
    "set-cookie",
];
/// The only key allowed to carry a link through the redactor.
pub const CONNECT_URL_KEY: &str = "connect_url";
/// `tui_gateway.methods_connectors._CONNECTOR_RPC_METHODS` (a frozenset; sorted).
pub const RPC_METHODS: [&str; 3] = [
    "connection.respond",
    "connectors.connect",
    "connectors.list",
];
/// `tools.connectors.run` reissue refusal reasons, in declaration order.
pub const REISSUE_REASONS: [&str; 6] = [
    "unknown_target",
    "mixed_kinds",
    "link_still_valid",
    "settled",
    "not_allowed",
    "refused",
];
/// Wire error codes from `tui_gateway.methods_connectors` / `connector_refusals`.
pub const ERROR_INVALID_PARAMS: i64 = 4000;
pub const ERROR_NOT_OWNER: i64 = 4001;
pub const ERROR_INVALID_ANSWER: i64 = 4002;
pub const ERROR_UNKNOWN_OPERATION: i64 = 4004;
pub const ERROR_CONNECTORS_UNAVAILABLE: i64 = 4031;
pub const ERROR_UNSUPPORTED_RUNTIME: i64 = 5033;
pub const ERROR_REQUEST_FAILED: i64 = 5034;

// --------------------------------------------------------------------------- #
// Wire helpers
// --------------------------------------------------------------------------- #

fn string_field(raw: &Value, key: &str) -> String {
    raw.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn opt_string_field(raw: &Value, key: &str) -> Option<String> {
    raw.get(key).and_then(Value::as_str).map(str::to_string)
}

fn bool_field(raw: &Value, key: &str) -> bool {
    raw.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn u64_field(raw: &Value, key: &str) -> u64 {
    raw.get(key).and_then(Value::as_u64).unwrap_or(0)
}

fn usize_field(raw: &Value, key: &str) -> usize {
    raw.get(key)
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(0)
}

fn string_vec(raw: &Value, key: &str) -> Vec<String> {
    raw.get(key)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn value_vec<'a>(raw: &'a Value, key: &str) -> Vec<&'a Value> {
    raw.get(key)
        .and_then(Value::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default()
}

// --------------------------------------------------------------------------- #
// Contract predicates
// --------------------------------------------------------------------------- #

/// `tools.connectors.contract.resolves`. `plugin`/`skill` rows also resolve on
/// `failed`, so a failed catalog row does not park the tool thread.
fn resolves(kind: &str, state: &str) -> bool {
    if RESOLVED_STATES.contains(&state) {
        return true;
    }
    (kind == "plugin" || kind == "skill") && state == "failed"
}

/// `tools.connectors.contract.allowed` — the only actor permitted to drive one
/// edge, or `"none"` when the edge does not exist. The `plugin`/`skill` rows are
/// copies of the `mcp` rows (see the loop at the foot of `contract.py`).
fn transition_actor(kind: &str, from: &str, to: &str) -> &'static str {
    let kind = if kind == "plugin" || kind == "skill" {
        "mcp"
    } else {
        kind
    };
    match (kind, from, to) {
        ("connector", "pending", "initiated") => "backend_watcher",
        ("connector", "pending", "failed") => "backend_watcher",
        ("connector", "pending", "skipped") => "user",
        ("connector", "initiated", "connected") => "backend_watcher",
        ("connector", "initiated", "failed") => "backend_watcher",
        ("connector", "initiated", "expired") => "clock",
        ("connector", "initiated", "skipped") => "user",
        ("connector", "failed", "initiated") => "user",
        ("connector", "failed", "skipped") => "user",
        ("connector", "expired", "initiated") => "user",
        ("connector", "expired", "skipped") => "user",
        ("mcp", "pending", "initiated") => "backend_watcher",
        ("mcp", "pending", "failed") => "backend_watcher",
        ("mcp", "pending", "skipped") => "user",
        ("mcp", "initiated", "connected") => "backend_watcher",
        ("mcp", "initiated", "failed") => "backend_watcher",
        ("mcp", "initiated", "skipped") => "user",
        ("mcp", "failed", "initiated") => "user",
        ("mcp", "failed", "skipped") => "user",
        _ => "none",
    }
}

/// Mirror of `hermes_cli.config_env_routing.is_env_setting_key` for the shape
/// half of the rule; `registered` supplies the injected enumeration half.
fn is_env_setting_key(key: &str, registered: &BTreeSet<String>) -> bool {
    if key.contains('.') {
        return false;
    }
    let shape = !key.is_empty()
        && key.starts_with(|c: char| c.is_ascii_uppercase())
        && key
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
    shape || registered.contains(&key.to_uppercase())
}

// --------------------------------------------------------------------------- #
// Family 1 — connector discovery / credential-status projection
// --------------------------------------------------------------------------- #

/// One gateway `ConnectorListItem` row as observed by the host. No value here
/// is a credential; `status_reason` is vendor prose, never a token.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ConnectorRowFact {
    pub connector: String,
    pub enabled: bool,
    pub connected: bool,
    /// `connector_ui_payload` validates this against the six gateway states.
    pub connection_status: Option<String>,
    pub status_reason: Option<String>,
    /// Tools the gateway policy has disabled for this member.
    pub gateway_disabled_tools: Vec<String>,
    /// Callable tool names before the disabled set is removed.
    pub tools: Vec<String>,
}

impl ConnectorRowFact {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            connector: string_field(raw, "connector"),
            enabled: bool_field(raw, "enabled"),
            connected: bool_field(raw, "connected"),
            connection_status: opt_string_field(raw, "connection_status"),
            status_reason: opt_string_field(raw, "status_reason"),
            gateway_disabled_tools: string_vec(raw, "gateway_disabled_tools"),
            tools: string_vec(raw, "tools"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ConnectorDiscoveryFacts {
    /// The fail-closed surface gate (`gateway.config.connectors_available`).
    pub available: bool,
    /// Optional slug filter; empty means every row.
    pub requested: Vec<String>,
    pub rows: Vec<ConnectorRowFact>,
}

impl ConnectorDiscoveryFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            available: bool_field(raw, "available"),
            requested: string_vec(raw, "requested"),
            rows: value_vec(raw, "rows")
                .iter()
                .map(|row| ConnectorRowFact::from_value(row))
                .collect(),
        }
    }
}

/// The projected credential state of one connector. `unbound` means the session
/// has not bound an account; `invalid` is never emitted (the whole list is
/// refused instead).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConnectorProjection {
    pub connector: String,
    pub enabled: bool,
    pub credential_status: String,
    pub connected: bool,
    /// Sorted, deduplicated, and stripped of gateway-disabled tools.
    pub available_tools: Vec<String>,
    /// Vendor prose is carried only while the account is not healthy.
    pub status_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConnectorDiscoveryVerdict {
    /// `ok | unavailable | invalid_response`.
    pub decision: &'static str,
    pub code: i64,
    /// Empty on every refusal: a gated list cannot be treated as a source.
    pub connectors: Vec<ConnectorProjection>,
    pub count: usize,
}

/// Pure `connectors.list` projection. Deterministic: rows are sorted by slug
/// and tool lists are sorted/deduplicated, like the generated UI payload.
pub fn connector_discovery(facts: &ConnectorDiscoveryFacts) -> ConnectorDiscoveryVerdict {
    let refuse = |decision: &'static str, code: i64| ConnectorDiscoveryVerdict {
        decision,
        code,
        connectors: Vec::new(),
        count: 0,
    };
    if !facts.available {
        return refuse("unavailable", ERROR_CONNECTORS_UNAVAILABLE);
    }
    if facts.rows.iter().any(|row| {
        row.connection_status
            .as_deref()
            .is_some_and(|status| !CONNECTION_STATUSES.contains(&status))
    }) {
        // An out-of-contract status is a gateway contract break; fail closed.
        return refuse("invalid_response", ERROR_REQUEST_FAILED);
    }

    let filter: BTreeSet<&str> = facts.requested.iter().map(String::as_str).collect();
    let mut rows: Vec<&ConnectorRowFact> = facts
        .rows
        .iter()
        .filter(|row| filter.is_empty() || filter.contains(row.connector.as_str()))
        .collect();
    rows.sort_by(|a, b| a.connector.cmp(&b.connector));
    rows.dedup_by(|a, b| a.connector == b.connector);

    let connectors: Vec<ConnectorProjection> = rows
        .into_iter()
        .map(|row| {
            let status = match row.connection_status.as_deref() {
                Some(status) => status,
                None if row.connected => "active",
                None => "unbound",
            };
            let connected = row.enabled && status == "active";
            let disabled: BTreeSet<&str> = row
                .gateway_disabled_tools
                .iter()
                .map(String::as_str)
                .collect();
            let available_tools: Vec<String> = row
                .tools
                .iter()
                .filter(|tool| !disabled.contains(tool.as_str()))
                .map(|tool| tool.to_string())
                .collect::<BTreeSet<String>>()
                .into_iter()
                .collect();
            let status_reason = if matches!(status, "failed" | "expired" | "revoked") {
                row.status_reason.clone()
            } else {
                None
            };
            ConnectorProjection {
                connector: row.connector.clone(),
                enabled: row.enabled,
                credential_status: status.to_string(),
                connected,
                available_tools,
                status_reason,
            }
        })
        .collect();
    let count = connectors.len();
    ConnectorDiscoveryVerdict {
        decision: "ok",
        code: 0,
        connectors,
        count,
    }
}

// --------------------------------------------------------------------------- #
// Family 2 — allowed verbs / actor and settle decision
// --------------------------------------------------------------------------- #

/// One target of an operation as the pure core sees it.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ConnectorTargetFact {
    pub name: String,
    pub kind: String,
    pub state: String,
}

impl ConnectorTargetFact {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            name: string_field(raw, "name"),
            kind: string_field(raw, "kind"),
            state: string_field(raw, "state"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ConnectorTransitionFacts {
    pub kind: String,
    pub from: String,
    pub to: String,
    pub actor: String,
    /// Injected answer "the connect link's deadline has passed".
    pub deadline_reached: bool,
    pub targets: Vec<ConnectorTargetFact>,
}

impl ConnectorTransitionFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            kind: string_field(raw, "kind"),
            from: string_field(raw, "from"),
            to: string_field(raw, "to"),
            actor: string_field(raw, "actor"),
            deadline_reached: bool_field(raw, "deadline_reached"),
            targets: value_vec(raw, "targets")
                .iter()
                .map(|target| ConnectorTargetFact::from_value(target))
                .collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConnectorTransitionVerdict {
    /// `user | backend_watcher | clock | none`.
    pub allowed_actor: &'static str,
    pub permitted: bool,
    pub from_resolved: bool,
    pub to_resolved: bool,
    pub all_resolved: bool,
    /// `none | all_resolved | deadline`.
    pub settle: &'static str,
}

/// Pure `allowed()` + `resolves()` + the watcher's settle guard. The card can
/// only skip or retry; only the backend witnesses `connected`.
pub fn connector_transition(facts: &ConnectorTransitionFacts) -> ConnectorTransitionVerdict {
    let allowed_actor = transition_actor(&facts.kind, &facts.from, &facts.to);
    let all_resolved = !facts.targets.is_empty()
        && facts
            .targets
            .iter()
            .all(|target| resolves(&target.kind, &target.state));
    let settle = if all_resolved {
        "all_resolved"
    } else if facts.deadline_reached {
        "deadline"
    } else {
        "none"
    };
    ConnectorTransitionVerdict {
        allowed_actor,
        permitted: allowed_actor != "none" && allowed_actor == facts.actor,
        from_resolved: resolves(&facts.kind, &facts.from),
        to_resolved: resolves(&facts.kind, &facts.to),
        all_resolved,
        settle,
    }
}

// --------------------------------------------------------------------------- #
// Family 3 — op_id correlation and frame ordering
// --------------------------------------------------------------------------- #

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ConnectorFrameFacts {
    /// `request | update | respond | status`.
    pub action: String,
    pub current_op_id: String,
    pub current_seq: u64,
    pub settled: bool,
    pub frame_op_id: String,
    pub frame_seq: u64,
    /// A `connection.request` must carry an op id and a tool-call id.
    pub has_op_id: bool,
    pub has_tool_call_id: bool,
    /// Server-owned deadline; zero makes a request unusable.
    pub deadline_at: u64,
    pub target_count: usize,
    pub has_display: bool,
}

impl ConnectorFrameFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            action: string_field(raw, "action"),
            current_op_id: string_field(raw, "current_op_id"),
            current_seq: u64_field(raw, "current_seq"),
            settled: bool_field(raw, "settled"),
            frame_op_id: string_field(raw, "frame_op_id"),
            frame_seq: u64_field(raw, "frame_seq"),
            has_op_id: bool_field(raw, "has_op_id"),
            has_tool_call_id: bool_field(raw, "has_tool_call_id"),
            deadline_at: u64_field(raw, "deadline_at"),
            target_count: usize_field(raw, "target_count"),
            has_display: bool_field(raw, "has_display"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConnectorFrameVerdict {
    /// `accepted | ignored | refused`.
    pub decision: &'static str,
    /// `ok | foreign_operation | stale_frame | settled | missing_fields |
    /// unknown_action`.
    pub reason: &'static str,
    pub effective_seq: u64,
}

/// Pure mirror of the desktop store's frame gate plus the RPC op lookup. A
/// `respond` that names a foreign op is refused outright; an `update`/`status`
/// frame that is foreign, stale or arrives after settlement is ignored (the
/// renderer keeps its newer cache).
pub fn connector_frame(facts: &ConnectorFrameFacts) -> ConnectorFrameVerdict {
    let ignored = |reason: &'static str| ConnectorFrameVerdict {
        decision: "ignored",
        reason,
        effective_seq: facts.current_seq,
    };
    let refused = |reason: &'static str| ConnectorFrameVerdict {
        decision: "refused",
        reason,
        effective_seq: facts.current_seq,
    };

    match facts.action.as_str() {
        "request" => {
            if !facts.has_op_id
                || !facts.has_tool_call_id
                || facts.deadline_at == 0
                || (facts.target_count == 0 && !facts.has_display)
            {
                return refused("missing_fields");
            }
            ConnectorFrameVerdict {
                decision: "accepted",
                reason: "ok",
                effective_seq: facts.frame_seq,
            }
        }
        "update" | "status" => {
            if facts.settled {
                return ignored("settled");
            }
            if facts.frame_op_id != facts.current_op_id {
                return ignored("foreign_operation");
            }
            if facts.frame_seq <= facts.current_seq {
                return ignored("stale_frame");
            }
            ConnectorFrameVerdict {
                decision: "accepted",
                reason: "ok",
                effective_seq: facts.frame_seq,
            }
        }
        "respond" => {
            if facts.settled {
                return refused("settled");
            }
            if facts.frame_op_id != facts.current_op_id {
                return refused("foreign_operation");
            }
            ConnectorFrameVerdict {
                decision: "accepted",
                reason: "ok",
                effective_seq: facts.current_seq,
            }
        }
        _ => refused("unknown_action"),
    }
}

// --------------------------------------------------------------------------- #
// Family 4 — owner / profile binding and fail-closed refusal
// --------------------------------------------------------------------------- #

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ConnectorOwnershipFacts {
    /// `gateway.config.connectors_available` gate for this session.
    pub connectors_available: bool,
    /// `_session_uses_compute_host(session)` — connectors need the local host.
    pub compute_host: bool,
    pub owner_finalized: bool,
    pub owner_session_id: String,
    pub caller_session_id: String,
    /// Captured `connector_rpc_origin` still matches the live session+home.
    pub origin_matches: bool,
    /// `hermes_home_key` stamp on the operation (`live.Operation.profile_key`).
    pub owner_profile_key: String,
    /// Stamp of the calling session; `None` means no scope was bound at all.
    pub caller_profile_key: Option<String>,
}

impl ConnectorOwnershipFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            connectors_available: bool_field(raw, "connectors_available"),
            compute_host: bool_field(raw, "compute_host"),
            owner_finalized: bool_field(raw, "owner_finalized"),
            owner_session_id: string_field(raw, "owner_session_id"),
            caller_session_id: string_field(raw, "caller_session_id"),
            origin_matches: bool_field(raw, "origin_matches"),
            owner_profile_key: string_field(raw, "owner_profile_key"),
            caller_profile_key: opt_string_field(raw, "caller_profile_key"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConnectorOwnershipVerdict {
    /// `bound | refused`.
    pub decision: &'static str,
    /// `ok | unavailable | unsupported_runtime | not_owner | unbound_profile |
    /// foreign_profile`.
    pub reason: &'static str,
    pub code: i64,
    /// Empty on every refusal: a denied caller must not learn an owner home.
    pub bound_profile_key: String,
}

/// Pure `_session_owner` + `_connector_owner_matches` + profile-key check.
/// Order is fail-closed: surface gate, runtime, session ownership, origin, then
/// profile binding. An unbound or foreign home is refused with 4001.
pub fn connector_ownership(facts: &ConnectorOwnershipFacts) -> ConnectorOwnershipVerdict {
    let refuse = |reason: &'static str, code: i64| ConnectorOwnershipVerdict {
        decision: "refused",
        reason,
        code,
        bound_profile_key: String::new(),
    };
    if !facts.connectors_available {
        return refuse("unavailable", ERROR_CONNECTORS_UNAVAILABLE);
    }
    if facts.compute_host {
        return refuse("unsupported_runtime", ERROR_UNSUPPORTED_RUNTIME);
    }
    if facts.owner_finalized || facts.caller_session_id != facts.owner_session_id {
        return refuse("not_owner", ERROR_NOT_OWNER);
    }
    if !facts.origin_matches {
        return refuse("not_owner", ERROR_NOT_OWNER);
    }
    let Some(caller) = facts.caller_profile_key.as_deref() else {
        // No bound scope: under a multiplexer this would resolve the launch
        // profile's credentials for a secondary session.
        return refuse("unbound_profile", ERROR_NOT_OWNER);
    };
    if caller != facts.owner_profile_key {
        return refuse("foreign_profile", ERROR_NOT_OWNER);
    }
    ConnectorOwnershipVerdict {
        decision: "bound",
        reason: "ok",
        code: 0,
        bound_profile_key: caller.to_string(),
    }
}

// --------------------------------------------------------------------------- #
// Family 5 — connector tool-name codec (prefix ownership / strip)
// --------------------------------------------------------------------------- #

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ConnectorNameFacts {
    pub names: Vec<String>,
    pub connector: String,
    pub tool: String,
}

impl ConnectorNameFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            names: string_vec(raw, "names"),
            connector: string_field(raw, "connector"),
            tool: string_field(raw, "tool"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConnectorNameClass {
    pub name: String,
    /// `is_connector_name`: prefix match only.
    pub is_connector: bool,
    pub parsed_connector: String,
    pub parsed_tool: String,
    /// `parse_connector_name` succeeded (the batch sentinel does not).
    pub valid: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConnectorNameVerdict {
    pub classified: Vec<ConnectorNameClass>,
    pub formatted: String,
    pub vendor_candidates: Vec<String>,
    pub batch_sentinel: String,
}

/// Pure mirror of `gateway.names`: a name is owned by the `connectors__` prefix,
/// parsed with a bounded split (tool slugs keep internal underscores), and the
/// vendor prefix is stripped when formatting. `connectors__execute` stays a
/// non-callable sentinel.
pub fn connector_name(facts: &ConnectorNameFacts) -> ConnectorNameVerdict {
    let classified = facts
        .names
        .iter()
        .map(|name| {
            let is_connector = name.starts_with(CONNECTOR_NAME_PREFIX);
            let parts: Vec<&str> = name.splitn(3, "__").collect();
            let first = parts.first().copied().unwrap_or_default();
            let connector = parts.get(1).copied().unwrap_or_default();
            let tool = parts.get(2).copied().unwrap_or_default();
            let valid = parts.len() == 3
                && first == "connectors"
                && !connector.is_empty()
                && !tool.is_empty();
            ConnectorNameClass {
                name: name.clone(),
                is_connector,
                parsed_connector: if valid {
                    connector.to_string()
                } else {
                    String::new()
                },
                parsed_tool: if valid {
                    tool.to_string()
                } else {
                    String::new()
                },
                valid,
            }
        })
        .collect();

    let vendor_prefix = format!("{}_", facts.connector.to_uppercase());
    let stripped = facts
        .tool
        .strip_prefix(&vendor_prefix)
        .unwrap_or(&facts.tool);
    ConnectorNameVerdict {
        classified,
        formatted: format!("{}{}__{}", CONNECTOR_NAME_PREFIX, facts.connector, stripped),
        vendor_candidates: vec![
            format!("{}{}", vendor_prefix, facts.tool),
            facts.tool.clone(),
        ],
        batch_sentinel: CONNECTOR_BATCH_SENTINEL.to_string(),
    }
}

// --------------------------------------------------------------------------- #
// Family 6 — payload redaction / env-key projection (no secret values)
// --------------------------------------------------------------------------- #

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ConnectorFieldFact {
    pub key: String,
    /// A boolean is never masked by `connector_ui_payload`.
    pub is_bool: bool,
    /// Host-computed `agent.redact._key_has_secret_keyword(key)` answer.
    pub has_secret_keyword: bool,
}

impl ConnectorFieldFact {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            key: string_field(raw, "key"),
            is_bool: bool_field(raw, "is_bool"),
            has_secret_keyword: bool_field(raw, "has_secret_keyword"),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ConnectorRedactionFacts {
    pub fields: Vec<ConnectorFieldFact>,
    /// Injected `OPTIONAL_ENV_VARS` / `_EXTRA_ENV_KEYS` / setup-suffix names.
    pub registered_env_names: Vec<String>,
    pub env_keys: Vec<String>,
}

impl ConnectorRedactionFacts {
    pub fn from_value(raw: &Value) -> Self {
        Self {
            fields: value_vec(raw, "fields")
                .iter()
                .map(|field| ConnectorFieldFact::from_value(field))
                .collect(),
            registered_env_names: string_vec(raw, "registered_env_names"),
            env_keys: string_vec(raw, "env_keys"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConnectorFieldDecision {
    pub key: String,
    /// `redacted | kept_url | kept`. Never carries the field's value.
    pub action: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConnectorRedactionVerdict {
    pub decisions: Vec<ConnectorFieldDecision>,
    pub env_settings: Vec<String>,
}

/// Pure `connector_ui_payload` key gate + `is_env_setting_key`. The verdict
/// never contains a value: the host substitutes `[REDACTED]` itself from the
/// `action`, so a secret cannot be echoed through this decision core.
pub fn connector_redaction(facts: &ConnectorRedactionFacts) -> ConnectorRedactionVerdict {
    let decisions = facts
        .fields
        .iter()
        .map(|field| {
            let action = if field.is_bool {
                "kept"
            } else if field.has_secret_keyword
                || REDACT_EXACT_KEYS.contains(&field.key.to_lowercase().as_str())
            {
                "redacted"
            } else if field.key == CONNECT_URL_KEY {
                "kept_url"
            } else {
                "kept"
            };
            ConnectorFieldDecision {
                key: field.key.clone(),
                action,
            }
        })
        .collect();
    let registered: BTreeSet<String> = facts
        .registered_env_names
        .iter()
        .map(|name| name.to_uppercase())
        .collect();
    let env_settings = facts
        .env_keys
        .iter()
        .filter(|key| is_env_setting_key(key, &registered))
        .cloned()
        .collect();
    ConnectorRedactionVerdict {
        decisions,
        env_settings,
    }
}

// --------------------------------------------------------------------------- #
// Unit tests
// --------------------------------------------------------------------------- #

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn connector_names_own_the_prefix_and_strip_the_vendor_prefix() {
        let verdict = connector_name(&ConnectorNameFacts {
            names: vec![
                "connectors__gmail__send_mail".to_string(),
                "connectors__gmail__send__mail".to_string(),
                CONNECTOR_BATCH_SENTINEL.to_string(),
                "execute_code".to_string(),
            ],
            connector: "gmail".to_string(),
            tool: "GMAIL_SEND_MAIL".to_string(),
        });
        assert!(verdict.classified[0].valid);
        assert_eq!(verdict.classified[0].parsed_tool, "send_mail");
        assert_eq!(verdict.classified[1].parsed_tool, "send__mail");
        assert!(verdict.classified[2].is_connector);
        assert!(!verdict.classified[2].valid);
        assert!(!verdict.classified[3].is_connector);
        assert_eq!(verdict.formatted, "connectors__gmail__SEND_MAIL");
        assert_eq!(verdict.vendor_candidates[0], "GMAIL_GMAIL_SEND_MAIL");
    }

    #[test]
    fn a_failed_catalog_row_does_not_hold_the_operation() {
        let facts = ConnectorTransitionFacts {
            kind: "plugin".to_string(),
            from: "failed".to_string(),
            to: "skipped".to_string(),
            actor: "user".to_string(),
            targets: vec![ConnectorTargetFact {
                name: "demo".to_string(),
                kind: "plugin".to_string(),
                state: "failed".to_string(),
            }],
            ..ConnectorTransitionFacts::default()
        };
        let verdict = connector_transition(&facts);
        assert!(verdict.permitted);
        assert!(verdict.from_resolved);
        assert!(verdict.all_resolved);
        assert_eq!(verdict.settle, "all_resolved");
    }

    #[test]
    fn only_the_backend_witnesses_a_connection() {
        let facts = ConnectorTransitionFacts {
            kind: "connector".to_string(),
            from: "initiated".to_string(),
            to: "connected".to_string(),
            actor: "user".to_string(),
            ..ConnectorTransitionFacts::default()
        };
        let verdict = connector_transition(&facts);
        assert_eq!(verdict.allowed_actor, "backend_watcher");
        assert!(!verdict.permitted);
    }

    #[test]
    fn foreign_and_stale_frames_are_ignored() {
        let base = ConnectorFrameFacts {
            action: "update".to_string(),
            current_op_id: "abc".to_string(),
            current_seq: 4,
            frame_op_id: "other".to_string(),
            frame_seq: 9,
            ..ConnectorFrameFacts::default()
        };
        assert_eq!(connector_frame(&base).reason, "foreign_operation");
        let mut stale = base;
        stale.frame_op_id = "abc".to_string();
        stale.frame_seq = 3;
        assert_eq!(connector_frame(&stale).reason, "stale_frame");
    }

    #[test]
    fn unbound_and_foreign_profiles_are_refused() {
        let mut facts = ConnectorOwnershipFacts {
            connectors_available: true,
            owner_session_id: "s1".to_string(),
            caller_session_id: "s1".to_string(),
            origin_matches: true,
            owner_profile_key: "h_one".to_string(),
            ..ConnectorOwnershipFacts::default()
        };
        assert_eq!(connector_ownership(&facts).reason, "unbound_profile");
        facts.caller_profile_key = Some("h_two".to_string());
        let verdict = connector_ownership(&facts);
        assert_eq!(verdict.reason, "foreign_profile");
        assert!(verdict.bound_profile_key.is_empty());
        facts.caller_profile_key = Some("h_one".to_string());
        assert!(connector_ownership(&facts).decision == "bound");
    }

    #[test]
    fn redaction_never_carries_a_value() {
        let facts = ConnectorRedactionFacts::from_value(&json!({
            "fields": [
                {"key": "access_token", "is_bool": false, "has_secret_keyword": true},
                {"key": "Authorization", "is_bool": false, "has_secret_keyword": false},
                {"key": "connect_url", "is_bool": false, "has_secret_keyword": false},
                {"key": "connected", "is_bool": true, "has_secret_keyword": false}
            ],
            "registered_env_names": ["DISCORD_HOME_CHANNEL"],
            "env_keys": ["TELEGRAM_GROUP_ALLOWED_USERS", "my_flag", "discord_home_channel",
                         "tools.connectors"]
        }));
        let verdict = connector_redaction(&facts);
        assert_eq!(verdict.decisions[0].action, "redacted");
        assert_eq!(verdict.decisions[1].action, "redacted");
        assert_eq!(verdict.decisions[2].action, "kept_url");
        assert_eq!(verdict.decisions[3].action, "kept");
        assert_eq!(
            verdict.env_settings,
            vec!["TELEGRAM_GROUP_ALLOWED_USERS", "discord_home_channel"]
        );
        let encoded = serde_json::to_string(&verdict).expect("serialize");
        assert!(!encoded.contains("access_token="));
    }

    #[test]
    fn an_unknown_connection_status_refuses_the_whole_list() {
        let facts = ConnectorDiscoveryFacts::from_value(&json!({
            "available": true,
            "requested": [],
            "rows": [{
                "connector": "gmail", "enabled": true, "connected": true,
                "connection_status": "bogus", "status_reason": null,
                "gateway_disabled_tools": [], "tools": []
            }]
        }));
        let verdict = connector_discovery(&facts);
        assert_eq!(verdict.decision, "invalid_response");
        assert_eq!(verdict.code, ERROR_REQUEST_FAILED);
        assert!(verdict.connectors.is_empty());
    }

    #[test]
    fn wire_helpers_default_missing_fields() {
        let facts = ConnectorFrameFacts::from_value(&json!({"action": "bogus"}));
        assert_eq!(connector_frame(&facts).reason, "unknown_action");
    }
}
