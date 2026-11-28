//! Pure decision core for the SUBAGENT / DELEGATION LIFECYCLE shared by the CLI and every
//! gateway transport (TUI, Desktop, dashboard). It is the decision *layer* whose facts a live
//! caller injects from the owning session; it never spawns a child, reads a clock/env var, opens
//! a socket/store, builds an env block or touches the user's home.
//!
//! Rust port of the pinned Python decisions (generator
//! `migration/gen_gateway_delegation_fixtures.py`, fixture `migration/fixtures/gateway_delegation.json`,
//! Python freshness guard `migration/test_gateway_delegation_parity.py`):
//!
//! * [`spawn_authorization`] — `tools/delegate_tool.py::delegate_task`'s depth gate,
//!   `delegate_tool_config.py::_get_max_spawn_depth` (floor 1) and depth-derived role in
//!   `_build_child_agent`, plus the per-profile/one-shot gates and the distinct-slot capacity
//!   rule of `async_delegation.py::_dispatch_admitted`. Fails closed on slot exhaustion or an
//!   unbound profile route.
//! * [`select_run_mode`] — `delegate_tool_dispatch.py::_run_batch` / `_dispatch_background` /
//!   `_resolve_async_wake_sid` and `delegate_tool_config.py::gateway_delegation_inline`:
//!   `inline` (joined in-turn, including depth>0 and finite/no-async or at-capacity fallbacks),
//!   `async` (detached unit), or `external` (a routed provider owns the child run).
//! * [`resolve_lineage`] — `delegate_tool_registry.py::_owns_subagent_record` /
//!   `_subagent_transport_matches` and the shared snapshots in `tui_gateway/methods_subagents.py`
//!   + `gateway/session_ancillary.py`: `list` follows the durable lineage spine
//!     (`owner_agent_session_id` → compression tip) while `tail`/`steer`/`interrupt` stay pinned to
//!     the exact live session record and transport. No stored transport pointer: authority is read
//!     from injected live generation facts, so a foreign/retired generation fails closed. Async
//!     completion units are NOT agents and `delegations` is always empty.
//! * [`stall_verdict`] — `async_delegation.py::_sweep_stale_locked`'s newly-stalling / grace /
//!   force-finalize verdict. This COMPLEMENTS (never duplicates) [`crate::delegation_runtime::
//!   heartbeat_tick`], which owns the per-tick due/emit decision; here the focus is the
//!   quiet-time threshold (idle vs in-tool) and the grace window before a forced `stalled` event.
//! * [`adopt_child_result`] — `delegate_tool_child_run.py::_build_result_entry` / `_run_single_child`:
//!   the parent-visible `status` / `exit_reason` / `truncated` contract for a child's terminal
//!   entry re-entering the parent transcript (a structured failure beats the summary heuristic).
//! * [`credential_scope`] — `tools/environments/local.py::served_profile_child_env` /
//!   `strip_launch_profile_env` and `delegate_tool_config.py::_resolve_child_credential_pool`:
//!   launch-profile residue is stripped for routed homes, credentials scrubbed, target secrets
//!   overlaid, and the parent pool shared only on an exact provider/endpoint match. Fails closed
//!   on an unbound multiplexed profile with `inherit_credentials`.
//!
//! # Deliberately PARTIAL (documented, never faked)
//!
//! The six decisions are pure and injectable; the live wiring (RPC handlers, registry locks,
//! transport slots, child processes, durable stores, credential providers) stays in Python /
//! the backend's adapters. Every verdict reports only a decision — no side effect is performed.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// `tools/delegate_tool_config.py::_DEFAULT_MAX_CONCURRENT_CHILDREN`.
pub const DEFAULT_MAX_CONCURRENT_CHILDREN: usize = 10;
/// `tools/delegate_tool_config.py::MAX_DEPTH` (flat by default).
pub const DEFAULT_MAX_SPAWN_DEPTH: usize = 1;
/// `tools/delegate_tool_config.py::_MIN_SPAWN_DEPTH`.
pub const MIN_SPAWN_DEPTH: usize = 1;
/// `tools/delegate_tool_child_run.py::_HEARTBEAT_INTERVAL` (seconds).
pub const HEARTBEAT_INTERVAL_S: i64 = 30;
/// `tools/delegate_tool_child_run.py::_HEARTBEAT_STALE_CYCLES_IDLE`.
pub const STALE_CYCLES_IDLE: i64 = 15;
/// `tools/delegate_tool_child_run.py::_HEARTBEAT_STALE_CYCLES_IN_TOOL`.
pub const STALE_CYCLES_IN_TOOL: i64 = 40;
/// `tools/async_delegation.py::_STALE_IDLE_SECONDS` (= `STALE_CYCLES_IDLE * HEARTBEAT_INTERVAL_S`).
pub const STALE_IDLE_SECONDS: f64 = 450.0;
/// `tools/async_delegation.py::_STALE_IN_TOOL_SECONDS` (= `STALE_CYCLES_IN_TOOL * HEARTBEAT_INTERVAL_S`).
pub const STALE_IN_TOOL_SECONDS: f64 = 1200.0;
/// `tools/async_delegation.py::_STALL_GRACE_SECONDS`.
pub const STALL_GRACE_SECONDS: f64 = 120.0;
/// `tui_gateway/methods_subagents.py::_SUBAGENT_TAIL_BYTES` (16 KiB).
pub const TAIL_BYTES: usize = 16_384;
/// `agent/delegation_context.py::DELEGATED_CHILD_ENV_MARKER`.
pub const DELEGATED_CHILD_ENV_MARKER: &str = "HERMES_DELEGATED_CHILD_CONTEXT";
/// `tools/delegate_tool_registry.py::_CONTROL_ACTIONS`.
pub const CONTROL_ACTIONS: [&str; 3] = ["list", "steer", "interrupt"];
/// `tui_gateway/methods_subagents.py::_SUBAGENT_SNAPSHOT_FIELDS` (no private registry keys).
pub const SUBAGENT_SNAPSHOT_FIELDS: [&str; 11] = [
    "subagent_id",
    "parent_id",
    "depth",
    "goal",
    "delegation_id",
    "model",
    "started_at",
    "status",
    "tool_count",
    "last_tool",
    "accepting_steer",
];

// --------------------------------------------------------------------------- #
// Shared typed enums
// --------------------------------------------------------------------------- #

/// Depth-derived capability of a spawned child (`_build_child_agent`'s `effective_role`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    #[default]
    Leaf,
    Orchestrator,
}

/// `delegation.gateway_mode` as resolved by `gateway_delegation_inline`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GatewayMode {
    #[default]
    Auto,
    Inline,
    Background,
    Async,
}

/// The control action being decided. Mirrors `_CONTROL_ACTIONS` (plus the read-only `tail`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlAction {
    #[default]
    List,
    Tail,
    Steer,
    Interrupt,
}

/// Lifecycle status of a running async unit as seen by the stale monitor.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StallStatus {
    #[default]
    Running,
    Stalling,
    Finalizing,
    Done,
}

// --------------------------------------------------------------------------- #
// 1. Spawn authorization
// --------------------------------------------------------------------------- #

/// Every fact the spawn gate reads. Flat with Python defaults so a fixture or a live caller can
/// inject only what it knows; `active_slots` is a sorted set, never a count of completion units.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpawnFacts {
    pub depth: usize,
    pub max_spawn_depth: usize,
    pub max_concurrent_children: usize,
    pub active_slots: BTreeSet<String>,
    pub slot_key: String,
    pub spawn_paused: bool,
    pub oneshot_session: bool,
    pub oneshot_spent: usize,
    pub oneshot_max_children: usize,
    pub orchestrator_enabled: bool,
    /// `Some(non-empty)` for a profile route; `None` inherits the parent's own (bound) profile.
    pub profile_home: Option<String>,
    /// Whether the owning profile scope is actually bound (a half-bound home is not bound).
    pub profile_bound: bool,
    pub requested_children: usize,
}

/// Fail-closed reasons for refusing a spawn, in the order the gate checks them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpawnRefusal {
    Paused,
    DepthExhausted,
    ProfileUnbound,
    OneshotExhausted,
    SlotExhausted,
}

/// Outcome of [`spawn_authorization`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpawnVerdict {
    pub allowed: bool,
    pub reason: Option<SpawnRefusal>,
    pub effective_role: Role,
    pub child_depth: usize,
    /// Sorted active slot keys at decision time (deterministic ordering).
    pub active_slots: Vec<String>,
}

/// Decide whether a `delegate_task` spawn is admitted and which role the child gets.
///
/// A slot already active is shared (the units of one call queue behind it); a brand-new slot at
/// capacity is rejected, never queued. A named profile route without a bound scope fails closed.
pub fn spawn_authorization(facts: &SpawnFacts) -> SpawnVerdict {
    let child_depth = facts.depth + 1;
    let max_spawn = facts.max_spawn_depth.max(MIN_SPAWN_DEPTH);
    let cap = facts.max_concurrent_children.max(1);
    let effective_role = if facts.orchestrator_enabled && child_depth < max_spawn {
        Role::Orchestrator
    } else {
        Role::Leaf
    };
    let active: Vec<String> = facts.active_slots.iter().cloned().collect();
    let profile_named = matches!(facts.profile_home.as_deref(), Some(home) if !home.is_empty());
    let reason = if facts.spawn_paused {
        Some(SpawnRefusal::Paused)
    } else if facts.depth >= max_spawn {
        Some(SpawnRefusal::DepthExhausted)
    } else if profile_named && !facts.profile_bound {
        Some(SpawnRefusal::ProfileUnbound)
    } else if facts.oneshot_session
        && facts.oneshot_max_children > 0
        && facts.oneshot_spent.saturating_add(facts.requested_children) > facts.oneshot_max_children
    {
        Some(SpawnRefusal::OneshotExhausted)
    } else if !facts.active_slots.contains(&facts.slot_key) && active.len() >= cap {
        Some(SpawnRefusal::SlotExhausted)
    } else {
        None
    };
    SpawnVerdict {
        allowed: reason.is_none(),
        reason,
        effective_role,
        child_depth,
        active_slots: active,
    }
}

// --------------------------------------------------------------------------- #
// 2. Child run mode selection
// --------------------------------------------------------------------------- #

/// Facts for `_run_batch`'s inline/background choice.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RunModeFacts {
    pub depth: usize,
    pub background_requested: bool,
    pub gateway_mode: GatewayMode,
    /// The session's resolved `display.interim_assistant_messages`.
    pub interim_enabled: bool,
    /// Platform key in `NON_MESSAGING_SESSION_SURFACES` (API/local/webhook/cron/kanban).
    pub non_messaging_surface: bool,
    /// `gateway.session_context.async_delivery_supported()`.
    pub async_delivery_supported: bool,
    pub oneshot_session: bool,
    /// `finite_turn_required()` — `None` means "unset, fall back to the env marker".
    pub finite_turn: Option<bool>,
    pub session_env_single_query: bool,
    pub pool_at_capacity: bool,
    /// A routed provider (non-default backend / profile route) owns the child run.
    pub external_backend: bool,
}

/// Why a background request had to run inline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModeNote {
    NoAsync,
    AtCapacity,
}

/// How the child is run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunMode {
    Inline,
    Async,
    External,
}

/// Outcome of [`select_run_mode`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunModeVerdict {
    pub mode: RunMode,
    pub note: Option<ModeNote>,
}

/// Select the child run mode.
///
/// An external route wins first (the core only authorizes it). Nested (depth>0) delegations are
/// always synchronous. A background request joins inline on a gateway session carrying the joined
/// variant, on a finite/no-async consumer, or when the async pool is at capacity (with a note).
pub fn select_run_mode(facts: &RunModeFacts) -> RunModeVerdict {
    let joins = match facts.gateway_mode {
        GatewayMode::Inline => true,
        GatewayMode::Background | GatewayMode::Async => false,
        GatewayMode::Auto => !facts.interim_enabled && !facts.non_messaging_surface,
    };
    if facts.external_backend {
        return RunModeVerdict {
            mode: RunMode::External,
            note: None,
        };
    }
    if facts.depth > 0 || !facts.background_requested || joins {
        return RunModeVerdict {
            mode: RunMode::Inline,
            note: None,
        };
    }
    let finite_inline = facts.oneshot_session
        || facts.finite_turn == Some(true)
        || (facts.finite_turn.is_none() && facts.session_env_single_query);
    if finite_inline || !facts.async_delivery_supported {
        return RunModeVerdict {
            mode: RunMode::Inline,
            note: Some(ModeNote::NoAsync),
        };
    }
    if facts.pool_at_capacity {
        return RunModeVerdict {
            mode: RunMode::Inline,
            note: Some(ModeNote::AtCapacity),
        };
    }
    RunModeVerdict {
        mode: RunMode::Async,
        note: None,
    }
}

// --------------------------------------------------------------------------- #
// 3. Lineage spine resolution (list / tail / steer / interrupt)
// --------------------------------------------------------------------------- #

/// One injected live-child record. The private transport pointer is NOT stored here: authority
/// is decided from the injected live generation facts at RPC time.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LineageRecord {
    pub subagent_id: String,
    /// Exact `owner_session_id` captured at spawn (reminted on reconnect/resume).
    pub exact_owner_session_id: String,
    /// Whether the owning session's LIVE transport slot matches this request.
    pub transport_matches: bool,
    pub record_is_owner: bool,
    /// The `_delegate_parent_ref` weakref chain reaches the caller (subtree member).
    pub is_descendant: bool,
    /// Durable `owner_agent_session_id` marker (the compression-lineage spine).
    pub owner_agent_session_id: String,
    /// An async completion unit is not an agent and has no exact generation authority.
    pub is_completion_unit: bool,
    pub accepting_steer: bool,
    pub exists: bool,
}

/// Facts for the shared subagent snapshot / control decision.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LineageFacts {
    pub action: ControlAction,
    pub session_id: String,
    pub requested_session_id: String,
    pub requested_generation: String,
    pub live_session_id: String,
    pub live_generation: String,
    pub owner_agent_session_id: String,
    pub extra_owner_ids: Vec<String>,
    /// Best-effort `lineage.resolve_resume_target` map (id → compression tip).
    pub lineage: BTreeMap<String, String>,
    pub subagent_id: String,
    pub empty_steer: bool,
    pub records: Vec<LineageRecord>,
}

/// Fail-closed reasons for a lineage/control decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineageRefusal {
    NoAuthority,
    ForeignGeneration,
    NotFound,
    CompletionUnit,
    EmptySteer,
    SteerClosed,
}

/// The decision for one control action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlDecision {
    Rejected,
    Listed,
    Available,
    Queued,
    Interrupted,
    Unavailable,
}

/// Outcome of [`resolve_lineage`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LineageVerdict {
    pub decision: ControlDecision,
    pub reason: Option<LineageRefusal>,
    /// Sorted `subagent_id`s for `list` (first-appearance order is resolved by the caller).
    pub visible: Vec<String>,
    /// Always empty: async completion units are not agents (wire compatibility).
    pub delegations: Vec<String>,
    pub target: Option<String>,
    pub spine_tip: String,
}

/// Best-effort compression-tip resolution; unchanged when the map has no answer.
fn resolve_tip(sid: &str, lineage: &BTreeMap<String, String>) -> String {
    lineage.get(sid).cloned().unwrap_or_else(|| sid.to_string())
}

/// A live child belongs to the roster when it follows the conversation's durable spine.
fn record_visible(
    record: &LineageRecord,
    sid: &str,
    tips: &BTreeSet<String>,
    lineage: &BTreeMap<String, String>,
) -> bool {
    if record.is_completion_unit {
        return false;
    }
    if record.exact_owner_session_id == sid && record.transport_matches && record.record_is_owner {
        return true;
    }
    if record.is_descendant {
        return true;
    }
    tips.contains(&resolve_tip(&record.owner_agent_session_id, lineage))
}

/// Resolve the `list` roster or a `tail`/`steer`/`interrupt` target.
///
/// `list` is read-only and follows the durable lineage (owner id → compression tip), so a
/// reconnect/resume that remints the UI session id or a compression key rotation cannot hide a
/// still-running child. Control stays pinned to the exact live session/transport/generation (a
/// subtree member is reachable only through the caller's own generation authority). Foreign or
/// retired generations fail closed; completion units are never controllable agents.
pub fn resolve_lineage(facts: &LineageFacts) -> LineageVerdict {
    let mut verdict = LineageVerdict {
        decision: ControlDecision::Rejected,
        reason: None,
        visible: Vec::new(),
        delegations: Vec::new(),
        target: None,
        spine_tip: resolve_tip(&facts.session_id, &facts.lineage),
    };
    let gen_ok = !facts.live_session_id.is_empty()
        && !facts.live_generation.is_empty()
        && facts.requested_session_id == facts.live_session_id
        && facts.requested_generation == facts.live_generation;

    let mut tips = BTreeSet::new();
    let mut ids = Vec::with_capacity(facts.extra_owner_ids.len() + 2);
    ids.push(facts.session_id.as_str());
    ids.push(facts.owner_agent_session_id.as_str());
    for id in &facts.extra_owner_ids {
        ids.push(id.as_str());
    }
    for id in ids {
        if !id.is_empty() {
            tips.insert(resolve_tip(id, &facts.lineage));
        }
    }

    if facts.action == ControlAction::List {
        if !gen_ok {
            verdict.reason = Some(LineageRefusal::NoAuthority);
            return verdict;
        }
        let mut visible: Vec<String> = facts
            .records
            .iter()
            .filter(|record| record_visible(record, &facts.session_id, &tips, &facts.lineage))
            .map(|record| record.subagent_id.clone())
            .collect();
        visible.sort();
        verdict.decision = ControlDecision::Listed;
        verdict.visible = visible;
        return verdict;
    }

    let candidate = match facts
        .records
        .iter()
        .find(|record| record.subagent_id == facts.subagent_id)
    {
        Some(record) => record,
        None => {
            verdict.reason = Some(LineageRefusal::NotFound);
            return verdict;
        }
    };
    verdict.target = Some(candidate.subagent_id.clone());
    if candidate.is_completion_unit {
        verdict.decision = ControlDecision::Unavailable;
        verdict.reason = Some(LineageRefusal::CompletionUnit);
        return verdict;
    }
    if !gen_ok {
        verdict.decision = ControlDecision::Unavailable;
        verdict.reason = Some(LineageRefusal::ForeignGeneration);
        return verdict;
    }
    let owned = (candidate.exact_owner_session_id == facts.session_id
        && candidate.transport_matches
        && candidate.record_is_owner)
        || candidate.is_descendant;
    if !owned {
        verdict.decision = ControlDecision::Unavailable;
        verdict.reason = Some(LineageRefusal::NoAuthority);
        return verdict;
    }
    match facts.action {
        ControlAction::Tail => {
            verdict.decision = ControlDecision::Available;
        }
        ControlAction::Steer => {
            if facts.empty_steer {
                verdict.reason = Some(LineageRefusal::EmptySteer);
            } else if !candidate.accepting_steer {
                verdict.reason = Some(LineageRefusal::SteerClosed);
            } else {
                verdict.decision = ControlDecision::Queued;
            }
        }
        ControlAction::Interrupt => {
            verdict.decision = ControlDecision::Interrupted;
        }
        ControlAction::List => {
            unreachable!("list handled above")
        }
    }
    verdict
}

// --------------------------------------------------------------------------- #
// 4. Heartbeat / stall verdict (complements delegation_runtime::heartbeat_tick)
// --------------------------------------------------------------------------- #

/// Every fact the async stale monitor reads for one record (no clock read here).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StallFacts {
    pub status: StallStatus,
    /// A unit queued behind a full pool has not started; its clock is not armed.
    pub started: bool,
    pub token_changed: bool,
    pub in_tool: bool,
    pub quiet_for_s: f64,
    pub interrupted_for_s: f64,
    pub grace_s: f64,
    pub idle_threshold_s: f64,
    pub in_tool_threshold_s: f64,
    /// Threshold recorded when the stall began (for an already-`stalling` record).
    pub threshold_s: f64,
    pub phase: StallPhase,
}

/// The monitor's next action for one record.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StallAction {
    #[default]
    None,
    Interrupt,
    ForceFinalize,
}

/// Which quiet-time threshold applies.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StallPhase {
    #[default]
    None,
    Idle,
    InTool,
}

/// Outcome of [`stall_verdict`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StallVerdict {
    pub next: StallStatus,
    pub action: StallAction,
    pub quiet_for_s: f64,
    pub threshold_s: f64,
    pub phase: StallPhase,
}

/// Decide the stale/stall verdict for one sampled async unit.
///
/// A changed progress token refreshes the clock; a queued unit is not stalled. Past the idle
/// (450 s) or in-tool (1200 s) threshold the record goes `stalling` and its children are
/// interrupted; a `stalling` record still unreturned after the grace window is force-finalized.
pub fn stall_verdict(facts: &StallFacts) -> StallVerdict {
    if facts.status == StallStatus::Stalling {
        let expired = facts.interrupted_for_s >= facts.grace_s;
        return StallVerdict {
            next: StallStatus::Stalling,
            action: if expired {
                StallAction::ForceFinalize
            } else {
                StallAction::None
            },
            quiet_for_s: facts.quiet_for_s,
            threshold_s: facts.threshold_s,
            phase: facts.phase,
        };
    }
    if facts.status != StallStatus::Running || !facts.started || facts.token_changed {
        return StallVerdict {
            next: facts.status,
            action: StallAction::None,
            quiet_for_s: facts.quiet_for_s,
            threshold_s: 0.0,
            phase: StallPhase::None,
        };
    }
    let limit = if facts.in_tool {
        facts.in_tool_threshold_s
    } else {
        facts.idle_threshold_s
    };
    if facts.quiet_for_s >= limit {
        return StallVerdict {
            next: StallStatus::Stalling,
            action: StallAction::Interrupt,
            quiet_for_s: facts.quiet_for_s,
            threshold_s: limit,
            phase: if facts.in_tool {
                StallPhase::InTool
            } else {
                StallPhase::Idle
            },
        };
    }
    StallVerdict {
        next: facts.status,
        action: StallAction::None,
        quiet_for_s: facts.quiet_for_s,
        threshold_s: 0.0,
        phase: StallPhase::None,
    }
}

// --------------------------------------------------------------------------- #
// 5. Child result adoption into the parent transcript
// --------------------------------------------------------------------------- #

/// Structured fields of a child's terminal result, as the loop reports them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AdoptionFacts {
    pub interrupted: bool,
    /// The heartbeat's stale verdict stopped it (reported as a timeout).
    pub stale_stop: bool,
    pub failed: bool,
    pub completed: bool,
    /// Non-empty final text that is not the `(empty)` give-up sentinel.
    pub usable_summary: bool,
    pub missed_steer: Option<String>,
}

/// Additive note on an adopted entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdoptionNote {
    SteerMissed,
}

/// The parent-visible terminal entry contract.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdoptionVerdict {
    pub status: String,
    pub exit_reason: String,
    pub truncated: bool,
    /// A child's terminal entry always re-enters; it is never silently dropped.
    pub adopt: bool,
    pub note: Option<AdoptionNote>,
}

/// Derive the parent-visible `status` / `exit_reason` / `truncated` contract.
///
/// A structured failure (or an interrupt) beats the summary-presence heuristic: an error text is
/// never reported as `completed`, and `max_iterations` is reserved for genuine budget exhaustion.
pub fn adopt_child_result(facts: &AdoptionFacts) -> AdoptionVerdict {
    let (status, exit_reason) = if facts.interrupted {
        if facts.stale_stop {
            ("timeout", "timeout")
        } else {
            ("interrupted", "interrupted")
        }
    } else if facts.failed {
        ("failed", "error")
    } else {
        let exit = if facts.completed {
            "completed"
        } else {
            "max_iterations"
        };
        let status = if facts.usable_summary {
            "completed"
        } else {
            "failed"
        };
        (status, exit)
    };
    AdoptionVerdict {
        status: status.to_string(),
        exit_reason: exit_reason.to_string(),
        truncated: exit_reason == "max_iterations",
        adopt: true,
        note: if matches!(facts.missed_steer.as_deref(), Some(text) if !text.is_empty()) {
            Some(AdoptionNote::SteerMissed)
        } else {
            None
        },
    }
}

// --------------------------------------------------------------------------- #
// 6. Credential scoping for child workers
// --------------------------------------------------------------------------- #

/// Facts for the child-worker environment / credential-pool decision.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CredentialFacts {
    /// `Some(home)` for a routed profile; `None` inherits the parent's own (bound) profile.
    pub profile_home: Option<String>,
    /// Whether the target home is the process's own launch home.
    pub target_is_launch_profile: bool,
    /// Whether a profile scope (or an explicit target home) is actually bound at the spawn site.
    pub profile_bound: bool,
    pub multiplex_active: bool,
    /// The child runs the agent / mints its token, so it needs the target profile's secrets.
    pub inherit_credentials: bool,
    pub provider: bool,
    pub parent_pool_exists: bool,
    pub same_provider: bool,
    pub endpoint_matches: bool,
    pub custom_endpoint: bool,
    pub custom_endpoint_registered: bool,
    pub delegated_context_marker: bool,
}

/// Fail-closed reason for a child credential decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialRefusal {
    UnboundProfile,
}

/// Outcome of [`credential_scope`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CredentialVerdict {
    pub allowed: bool,
    pub reason: Option<CredentialRefusal>,
    /// Pinned `HERMES_HOME` for the child (`""` = inherit the parent's home).
    pub home: String,
    pub strip_launch_env: bool,
    pub scrub_credentials: bool,
    pub overlay_target_secrets: bool,
    pub share_parent_pool: bool,
    /// Name of the marker that fences the child's Kanban board; never the bare value `"1"`.
    pub marker: String,
    pub fenced: bool,
}

/// Decide the child worker's credential scope.
///
/// A routed home drops launch-profile residue and scrubs every provider/tool credential before
/// overlaying only that target's own secrets. Sharing the parent pool requires an exact
/// provider/endpoint match; an unregistered custom endpoint keeps the child's fixed credential.
/// With `inherit_credentials` under multiplexing and no bound scope, the decision fails closed
/// rather than donating the launch profile's credentials.
pub fn credential_scope(facts: &CredentialFacts) -> CredentialVerdict {
    let home = facts.profile_home.clone().unwrap_or_default();
    let named = matches!(facts.profile_home.as_deref(), Some(target) if !target.is_empty());
    let routed = named && !facts.target_is_launch_profile;
    let reason = if facts.inherit_credentials && !facts.profile_bound && facts.multiplex_active {
        Some(CredentialRefusal::UnboundProfile)
    } else {
        None
    };
    let share = if !facts.provider {
        facts.parent_pool_exists
    } else if facts.custom_endpoint {
        facts.custom_endpoint_registered
            && facts.parent_pool_exists
            && facts.same_provider
            && facts.endpoint_matches
    } else {
        facts.same_provider && facts.parent_pool_exists && facts.endpoint_matches
    };
    CredentialVerdict {
        allowed: reason.is_none(),
        reason,
        home,
        strip_launch_env: routed,
        scrub_credentials: routed,
        overlay_target_secrets: facts.inherit_credentials
            && facts.profile_bound
            && reason.is_none(),
        share_parent_pool: share,
        marker: DELEGATED_CHILD_ENV_MARKER.to_string(),
        fenced: facts.delegated_context_marker,
    }
}

// --------------------------------------------------------------------------- #
// Aggregate decision (one call site for a fully-injected lifecycle step)
// --------------------------------------------------------------------------- #

/// All six decision bundles in one injected value.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DelegationFacts {
    pub spawn: SpawnFacts,
    pub run_mode: RunModeFacts,
    pub lineage: LineageFacts,
    pub stall: StallFacts,
    pub adoption: AdoptionFacts,
    pub credential: CredentialFacts,
}

/// All six pure verdicts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DelegationVerdict {
    pub spawn: SpawnVerdict,
    pub run_mode: RunModeVerdict,
    pub lineage: LineageVerdict,
    pub stall: StallVerdict,
    pub adoption: AdoptionVerdict,
    pub credential: CredentialVerdict,
}

/// Run the six pure decisions over one fully-injected fact bundle.
pub fn decide(facts: &DelegationFacts) -> DelegationVerdict {
    DelegationVerdict {
        spawn: spawn_authorization(&facts.spawn),
        run_mode: select_run_mode(&facts.run_mode),
        lineage: resolve_lineage(&facts.lineage),
        stall: stall_verdict(&facts.stall),
        adoption: adopt_child_result(&facts.adoption),
        credential: credential_scope(&facts.credential),
    }
}
