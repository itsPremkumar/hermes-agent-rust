//! F9 Kanban **store / dispatcher pure decision core**: CRUD preconditions, column transitions,
//! owner identity and worker-slot gating, claim/dispatch ordering, watcher subscription rules,
//! task lineage resolution and field redaction — all over injected facts.
//!
//! This is the decision layer that sits beside (and does NOT duplicate)
//! [`crate::kanban_policy`]. Where that module owns board eligibility, owner-reclaim admission
//! and resume fencing, this module owns the *store-side* and *dispatcher-side* decisions:
//!
//! * [`create_verdict`] mirrors `hermes_cli/kanban_db.py::_validate_model_override` /
//!   `_normalize_task_skills` and `hermes_cli/kanban_db_graph.py::initial_task_state`.
//! * [`transition_verdict`] mirrors the guard/routing decisions of
//!   `hermes_cli/kanban_db.py::complete_task` / `block_task` / `_route_block` / `request_review` /
//!   `request_changes` / `unblock_task` / `reopen_review_task` / `schedule_task` / `claim_task` /
//!   `promote_task`, including `_parents_satisfied`, `_claim_is_live`, `_resume_status_from_events`
//!   and `_landing_status_after_parents`.
//! * [`ownership_verdict`], [`visible_to_worker`], [`orchestrator_verdict`] and
//!   [`board_mutation_allowed`] mirror `tools/kanban_tools.py::_worker_guard`,
//!   `_require_task_id`, `_enforce_worker_task_ownership`, `_reject_inherited_task_mutation`,
//!   `_visible`, `_require_orchestrator_tool` and
//!   `agent/delegation_context.py::kanban_path_is_fenced`. Failure is fail-closed: a foreign
//!   owner, an inherited-but-unowned task or an unprovable run id refuses the mutation.
//! * [`dispatch_order`] / [`claim_eligible`] mirror the canonical `list_tasks` order
//!   (`VALID_SORT_ORDERS["priority"]`) and the `claim_task` compare-and-swap preconditions.
//! * [`subscription_verdict`] mirrors `hermes_cli/kanban_db_notify.py::_notify_profile_filter` /
//!   `add_notify_sub`, `hermes_cli/kanban_db.py::_inherit_notify_subs` and
//!   `gateway/kanban_watchers_notifier.py::TERMINAL_KINDS` / `_WAKE_KINDS` / `diagnostic_event` /
//!   `MAX_SEND_FAILURES`.
//! * [`lineage_verdict`] / [`link_verdict`] mirror `kanban_db_graph.py::inherit_creator_origin`
//!   and `kanban_db.py::link_tasks` (origin inheritance, tenant tie-break, cycle/self-link
//!   refusal, ready -> todo demotion).
//! * [`redaction_verdict`] mirrors `kanban_db.py::redact_review_value`,
//!   `tools/kanban_tools.py::redact_metadata` field selection and
//!   `gateway/kanban_watchers_notifier.py::_safe_review_reason`.
//!
//! No clock, environment, filesystem, socket, SQLite handle, thread or send is used here. A real
//! Rust caller binds the owning profile scope before collecting the facts (see `cron/AGENTS.md`,
//! `gateway/AGENTS.md` § Profile scope). Fixtures:
//! `migration/fixtures/gateway_kanban.json` (generator `migration/gen_gateway_kanban_fixtures.py`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Default `kanban_db.DEFAULT_FAILURE_LIMIT` used by the auto-block circuit breaker.
pub const DEFAULT_FAILURE_LIMIT: i64 = 2;
/// `kanban_db.BLOCK_RECURRENCE_LIMIT` — same-kind re-blocks before routing to `triage`.
pub const BLOCK_RECURRENCE_LIMIT: i64 = 2;
/// `gateway/kanban_watchers_notifier.py::MAX_SEND_FAILURES`.
pub const MAX_SEND_FAILURES: i32 = 12;
/// `tools/kanban_tools.py::KANBAN_LIST_DEFAULT_LIMIT` / `KANBAN_LIST_MAX_LIMIT`.
pub const KANBAN_LIST_DEFAULT_LIMIT: i64 = 50;
pub const KANBAN_LIST_MAX_LIMIT: i64 = 200;

/// `kanban_db.VALID_BLOCK_KINDS`, sorted for deterministic messages.
pub const VALID_BLOCK_KINDS: [&str; 4] = ["capability", "dependency", "needs_input", "transient"];
/// `tools/kanban_tools.py::_GOAL_MODE_BLOCK_ALLOWED_KINDS`.
pub const GOAL_MODE_BLOCK_ALLOWED_KINDS: [&str; 2] = ["dependency", "needs_input"];
/// `tools/kanban_tools.py::_RUN_LIFECYCLE_TOOLS` (run-ownership-terminating mutations).
pub const RUN_LIFECYCLE_TOOLS: [&str; 5] = [
    "kanban_complete",
    "kanban_block",
    "kanban_schedule",
    "kanban_request_review",
    "kanban_request_changes",
];

/// Field sets a worker-facing summary vs. a full `kanban_show` view contains (the real
/// `tools/kanban_tools.py::_TASK_SUMMARY_FIELDS` / `_TASK_FIELDS`).
pub const TASK_SUMMARY_FIELDS: [&str; 16] = [
    "id",
    "title",
    "assignee",
    "status",
    "priority",
    "tenant",
    "workspace_kind",
    "workspace_path",
    "project_id",
    "created_by",
    "created_at",
    "started_at",
    "completed_at",
    "current_run_id",
    "model_override",
    "provider_override",
];
pub const TASK_DETAIL_FIELDS: [&str; 19] = [
    "id",
    "title",
    "body",
    "assignee",
    "status",
    "tenant",
    "priority",
    "workspace_kind",
    "workspace_path",
    "created_by",
    "created_at",
    "started_at",
    "completed_at",
    "result",
    "current_run_id",
    "model_override",
    "provider_override",
    "completion_contract",
    "last_failure_error",
];

// --------------------------------------------------------------------------- create ------------

/// Preconditions of `create_task`: title, model/provider pairing, skill names and parent state.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CreateFacts {
    pub title: String,
    pub model_override: Option<String>,
    pub provider_override: Option<String>,
    /// Skills after the caller's input, before normalization.
    pub skills: Vec<String>,
    /// `KNOWN_TOOLSET_NAMES` (casefolded) injected by the caller.
    pub known_toolsets: Vec<String>,
    pub initial_status: String,
    pub triage: bool,
    pub parents: Vec<ParentRef>,
    pub explicit_tenant: Option<String>,
}

/// A parent row as seen by `initial_task_state`: `(id, status, tenant)`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ParentRef {
    pub id: String,
    pub status: String,
    pub tenant: Option<String>,
}

/// Outcome of [`create_verdict`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CreateOutcome {
    Allowed,
    MissingTitle,
    ProviderNeedsModel,
    SkillHasComma,
    ToolsetAsSkill,
    UnknownParent,
}

impl CreateOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::MissingTitle => "missing_title",
            Self::ProviderNeedsModel => "provider_needs_model",
            Self::SkillHasComma => "skill_has_comma",
            Self::ToolsetAsSkill => "toolset_as_skill",
            Self::UnknownParent => "unknown_parent",
        }
    }
}

/// The resolved creation decision: initial status, tenant, normalized skills and refusal text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateVerdict {
    pub outcome: CreateOutcome,
    pub status: String,
    pub tenant: Option<String>,
    pub skills: Vec<String>,
    pub message: String,
}

fn trimmed(value: Option<&str>) -> Option<String> {
    value
        .map(|raw| raw.trim().to_string())
        .filter(|text| !text.is_empty())
}

/// Port of `kanban_db._normalize_task_skills`: drop blanks, refuse commas, refuse toolset names,
/// dedupe by exact string in first-seen order.
pub fn normalize_skills(
    skills: &[String],
    known_toolsets: &[String],
) -> Result<Vec<String>, String> {
    let mut cleaned: Vec<String> = Vec::new();
    let mut toolset_typos: Vec<String> = Vec::new();
    let lowered: Vec<String> = known_toolsets
        .iter()
        .map(|name| name.to_lowercase())
        .collect();
    for raw in skills {
        let name = raw.trim();
        if name.is_empty() {
            continue;
        }
        if name.contains(',') {
            return Err(format!("skill name cannot contain comma: {name}"));
        }
        if lowered.iter().any(|known| known == &name.to_lowercase()) {
            toolset_typos.push(name.to_string());
            continue;
        }
        if !cleaned.iter().any(|seen| seen == name) {
            cleaned.push(name.to_string());
        }
    }
    if !toolset_typos.is_empty() {
        return Err(format!(
            "toolset name(s) used as skill(s): {}",
            toolset_typos.join(", ")
        ));
    }
    Ok(cleaned)
}

/// Port of `kanban_db_graph.initial_task_state` composed with the two creation validators.
pub fn create_verdict(facts: &CreateFacts) -> CreateVerdict {
    let empty = CreateVerdict {
        outcome: CreateOutcome::Allowed,
        status: String::new(),
        tenant: None,
        skills: Vec::new(),
        message: String::new(),
    };
    if trimmed(Some(&facts.title)).is_none() {
        return CreateVerdict {
            outcome: CreateOutcome::MissingTitle,
            message: "title is required".to_string(),
            ..empty
        };
    }
    let model = trimmed(facts.model_override.as_deref());
    let provider = trimmed(facts.provider_override.as_deref());
    if provider.is_some() && model.is_none() {
        return CreateVerdict {
            outcome: CreateOutcome::ProviderNeedsModel,
            message: "provider_override requires a model_override".to_string(),
            ..empty
        };
    }
    let skills = match normalize_skills(&facts.skills, &facts.known_toolsets) {
        Ok(value) => value,
        Err(message) => {
            let outcome = if message.contains("comma") {
                CreateOutcome::SkillHasComma
            } else {
                CreateOutcome::ToolsetAsSkill
            };
            return CreateVerdict {
                outcome,
                message,
                ..empty
            };
        }
    };
    if facts
        .parents
        .iter()
        .any(|parent| parent.id.trim().is_empty())
    {
        return CreateVerdict {
            outcome: CreateOutcome::UnknownParent,
            message: "unknown parent task(s)".to_string(),
            ..empty
        };
    }
    let tenant = facts.explicit_tenant.clone().or_else(|| {
        facts
            .parents
            .iter()
            .find_map(|parent| trimmed(parent.tenant.as_deref()))
    });
    let status = if facts.initial_status == "blocked" {
        "blocked"
    } else if facts.triage {
        "triage"
    } else if facts.parents.iter().any(|parent| parent.status != "done") {
        "todo"
    } else {
        "ready"
    };
    CreateVerdict {
        outcome: CreateOutcome::Allowed,
        status: status.to_string(),
        tenant,
        skills,
        message: String::new(),
    }
}

// ------------------------------------------------------------------------ transitions ----------

/// The mutation being decided. Mirrors the store verbs that share the run-ownership CAS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransitionAction {
    Complete,
    Block,
    Schedule,
    RequestReview,
    RequestChanges,
    Unblock,
    Reopen,
    Claim,
    Promote,
}

impl TransitionAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Block => "block",
            Self::Schedule => "schedule",
            Self::RequestReview => "request_review",
            Self::RequestChanges => "request_changes",
            Self::Unblock => "unblock",
            Self::Reopen => "reopen",
            Self::Claim => "claim",
            Self::Promote => "promote",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "complete" => Some(Self::Complete),
            "block" => Some(Self::Block),
            "schedule" => Some(Self::Schedule),
            "request_review" => Some(Self::RequestReview),
            "request_changes" => Some(Self::RequestChanges),
            "unblock" => Some(Self::Unblock),
            "reopen" => Some(Self::Reopen),
            "claim" => Some(Self::Claim),
            "promote" => Some(Self::Promote),
            _ => None,
        }
    }
}

/// Every fact a column-transition decision reads. All are injected; no store is opened.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TransitionFacts {
    pub action: String,
    pub current_status: String,
    pub parents_satisfied: bool,
    /// `kanban_db._claim_is_live`: a running claim backed by a live `(pid, fingerprint)` worker.
    pub live_claim: bool,
    pub expected_run_id: Option<i64>,
    pub current_run_id: Option<i64>,
    /// Explicit operator override (`force=True`).
    pub force: bool,
    pub block_kind: Option<String>,
    pub block_recurrences: i64,
    pub goal_mode: bool,
    pub kind: Option<String>,
    /// `_resume_status_from_events`: `review` or `ready`.
    pub resume_status: String,
    /// The requested reviewer resolves to an installed profile.
    pub reviewer_valid: bool,
    /// A prior `changes_requested` event carries a usable reviewer/implementer provenance.
    pub prior_reviewer_available: bool,
    /// The active run's `claimed` event says `source_status=review`.
    pub claim_source_status: String,
    /// A summary/result/reason with non-blank content.
    pub has_evidence: bool,
    /// The caller's `expected_run_id` matches the task's `current_run_id`.
    pub run_id_matches: bool,
    /// The claim target still matches `expected_assignee`.
    pub assignee_matches: bool,
}

/// The outcome of a column-transition decision. `target_status` and `event_kind` are the values
/// the real store would write; on a refusal both are empty and `refusal` names the reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransitionVerdict {
    pub action: TransitionAction,
    pub allowed: bool,
    pub target_status: String,
    pub event_kind: String,
    pub refusal: String,
    /// Set when a `dependency` block with no open parent was re-kinded to `needs_input`.
    pub rekind_reason: String,
}

fn refuse(action: TransitionAction, reason: &str) -> TransitionVerdict {
    TransitionVerdict {
        action,
        allowed: false,
        target_status: String::new(),
        event_kind: String::new(),
        refusal: reason.to_string(),
        rekind_reason: String::new(),
    }
}

fn landed(action: TransitionAction, status: &str, event: &str) -> TransitionVerdict {
    TransitionVerdict {
        action,
        allowed: true,
        target_status: status.to_string(),
        event_kind: event.to_string(),
        refusal: String::new(),
        rekind_reason: String::new(),
    }
}

/// Port of `kanban_db._route_block`'s recurrence routing (the `dependency` re-kind is applied by
/// [`transition_verdict`] before this is consulted, matching `block_task`).
pub fn block_route(
    kind: Option<&str>,
    prev_kind: Option<&str>,
    prev_recurrences: i64,
) -> (String, String, i64) {
    if kind == Some("dependency") {
        return ("todo".to_string(), "dependency_wait".to_string(), 0);
    }
    let recurrences = if prev_kind == kind {
        prev_recurrences + 1
    } else {
        1
    };
    if recurrences >= BLOCK_RECURRENCE_LIMIT {
        (
            "triage".to_string(),
            "block_loop_detected".to_string(),
            recurrences,
        )
    } else {
        ("blocked".to_string(), "blocked".to_string(), recurrences)
    }
}

/// Port of `kanban_db._landing_status_after_parents` composed with `_resume_status_from_events`.
pub fn landing_status(parents_satisfied: bool, resume_status: &str, review_source: bool) -> String {
    if !parents_satisfied {
        return "todo".to_string();
    }
    if review_source && resume_status == "review" {
        "review".to_string()
    } else {
        "ready".to_string()
    }
}

/// Decide one Kanban column transition, fail-closed on a foreign/live claim or invalid source.
pub fn transition_verdict(facts: &TransitionFacts) -> TransitionVerdict {
    let Some(action) = TransitionAction::parse(&facts.action) else {
        return TransitionVerdict {
            action: TransitionAction::Promote,
            allowed: false,
            target_status: String::new(),
            event_kind: String::new(),
            refusal: "unknown_action".to_string(),
            rekind_reason: String::new(),
        };
    };
    let source = facts.current_status.as_str();
    let ownership_proof = facts.force || !facts.live_claim || facts.expected_run_id.is_some();
    match action {
        TransitionAction::Complete => {
            if !facts.parents_satisfied {
                return refuse(action, "parents_not_satisfied");
            }
            if !matches!(source, "running" | "ready" | "blocked" | "review") {
                return refuse(action, "bad_status");
            }
            if !ownership_proof {
                return refuse(action, "live_claim");
            }
            if source != "review" && !facts.has_evidence {
                return refuse(action, "empty_completion");
            }
            // The goal-mode acceptance-judge gate lives in the tool layer (`_goal_gate`), which
            // fails open when no judge is reachable; it is not a store precondition.
            landed(action, "done", "completed")
        }
        TransitionAction::Block => {
            if let Some(kind) = facts.kind.as_deref() {
                if !VALID_BLOCK_KINDS.contains(&kind) {
                    return refuse(action, "invalid_kind");
                }
            }
            if facts.goal_mode
                && !facts
                    .kind
                    .as_deref()
                    .is_some_and(|kind| GOAL_MODE_BLOCK_ALLOWED_KINDS.contains(&kind))
            {
                return refuse(action, "goal_block_kind");
            }
            if source == "blocked" {
                // Classify a breaker-parked untyped block in place; a stale worker cannot own it.
                if facts.kind.is_none()
                    || facts.expected_run_id.is_some()
                    || facts.block_kind.is_some()
                {
                    return refuse(action, "already_blocked");
                }
                return landed(action, "blocked", "blocked");
            }
            if !matches!(source, "running" | "ready") {
                return refuse(action, "bad_status");
            }
            let mut kind = facts.kind.clone();
            let mut rekind_reason = String::new();
            if facts.kind.as_deref() == Some("dependency") && facts.parents_satisfied {
                kind = Some("needs_input".to_string());
                rekind_reason = "no_open_parent".to_string();
            }
            let (status, event, _) = block_route(
                kind.as_deref(),
                facts.block_kind.as_deref(),
                facts.block_recurrences,
            );
            let mut verdict = landed(action, &status, &event);
            verdict.rekind_reason = rekind_reason;
            verdict
        }
        TransitionAction::Schedule => {
            if facts.goal_mode {
                return refuse(action, "goal_schedule");
            }
            if !matches!(source, "todo" | "ready" | "running" | "blocked") {
                return refuse(action, "bad_status");
            }
            if !ownership_proof {
                return refuse(action, "live_claim");
            }
            landed(action, "scheduled", "scheduled")
        }
        TransitionAction::RequestReview => {
            if !facts.parents_satisfied {
                return refuse(action, "parents_not_satisfied");
            }
            if !matches!(source, "running" | "ready") {
                return refuse(action, "bad_status");
            }
            if !ownership_proof {
                return refuse(action, "live_claim");
            }
            if !facts.reviewer_valid && !facts.prior_reviewer_available {
                return refuse(action, "reviewer");
            }
            landed(action, "review", "review_requested")
        }
        TransitionAction::RequestChanges => {
            if source != "running" {
                return refuse(action, "not_review_run");
            }
            if facts.claim_source_status != "review" {
                return refuse(action, "not_review_claim");
            }
            if !facts.run_id_matches {
                return refuse(action, "run_id_mismatch");
            }
            if !facts.prior_reviewer_available {
                return refuse(action, "no_implementer");
            }
            if !facts.has_evidence {
                return refuse(action, "reason_required");
            }
            landed(
                action,
                &landing_status(facts.parents_satisfied, "ready", false),
                "changes_requested",
            )
        }
        TransitionAction::Unblock => {
            if !matches!(source, "blocked" | "scheduled") {
                return refuse(action, "bad_status");
            }
            let status = landing_status(
                facts.parents_satisfied,
                &facts.resume_status,
                source == "blocked",
            );
            landed(action, &status, "unblocked")
        }
        TransitionAction::Reopen => {
            if source != "review" {
                return refuse(action, "bad_status");
            }
            landed(
                action,
                &landing_status(facts.parents_satisfied, "ready", false),
                "review_reopened",
            )
        }
        TransitionAction::Claim => {
            if source != "ready" {
                return refuse(action, "bad_status");
            }
            if !facts.parents_satisfied {
                return refuse(action, "parents_not_done");
            }
            if facts.live_claim || !facts.assignee_matches {
                return refuse(action, "claim_lost");
            }
            landed(action, "running", "claimed")
        }
        TransitionAction::Promote => {
            if !matches!(source, "todo" | "blocked") {
                return refuse(action, "bad_status");
            }
            if !facts.parents_satisfied {
                return refuse(action, "parents_not_satisfied");
            }
            landed(action, "ready", "promoted_manual")
        }
    }
}

// ------------------------------------------------------------------------ ownership ------------

/// Identity facts for one Kanban tool call. Each is injected; nothing is read from `os.environ`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OwnershipFacts {
    /// The explicit `task_id` argument, if the caller supplied one.
    pub explicit_task_id: Option<String>,
    /// The inherited `HERMES_KANBAN_TASK` value.
    pub env_task_id: Option<String>,
    /// `agent.delegation_context.owned_kanban_task()` — non-empty only for the owning worker.
    pub owned_task_id: String,
    pub delegated_child_context: bool,
    pub delegated_child_process: bool,
    pub dispatcher_owned: bool,
    /// `non_dispatcher_owned_context` (a cron run fired beside a worker).
    pub non_dispatcher_owned: bool,
    pub toolset_enabled: bool,
    /// `_worker_run_id()` could resolve this worker's `HERMES_KANBAN_RUN_ID`.
    pub run_id_resolvable: bool,
    /// The mutation target is the dispatcher-pinned DB or under the fenced board root.
    pub board_fenced: bool,
    pub tool: String,
    pub is_orchestrator_tool: bool,
}

/// Ownership outcome: a resolved task id on success, a refusal reason on failure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnershipVerdict {
    pub allowed: bool,
    pub task_id: String,
    pub refusal: String,
}

fn ownership_refuse(reason: &str) -> OwnershipVerdict {
    OwnershipVerdict {
        allowed: false,
        task_id: String::new(),
        refusal: reason.to_string(),
    }
}

fn run_lifecycle_tool(tool: &str) -> bool {
    RUN_LIFECYCLE_TOOLS.contains(&tool)
}

/// Port of `_worker_guard`: delegate-child rejection, task-id resolution, scope ownership, then
/// the run-identity proof. Refuses foreign owners and inherited-but-unowned cards fail-closed.
pub fn ownership_verdict(facts: &OwnershipFacts) -> OwnershipVerdict {
    if facts.delegated_child_process {
        return ownership_refuse("delegated_child");
    }
    let tid = trimmed(facts.explicit_task_id.as_deref()).or_else(|| {
        if facts.delegated_child_context || !facts.dispatcher_owned {
            None
        } else {
            trimmed(facts.env_task_id.as_deref())
        }
    });
    let Some(tid) = tid else {
        if trimmed(facts.env_task_id.as_deref()).is_some() {
            return ownership_refuse("inherited_task_required");
        }
        return ownership_refuse("task_required");
    };
    if facts.board_fenced {
        return OwnershipVerdict {
            allowed: false,
            task_id: tid,
            refusal: "board_fenced".to_string(),
        };
    }
    let env_tid = trimmed(facts.env_task_id.as_deref()).unwrap_or_default();
    let owned = trimmed(Some(&facts.owned_task_id)).unwrap_or_default();
    if !env_tid.is_empty() && owned.is_empty() {
        if tid == env_tid {
            return ownership_refuse("inherited_not_owned");
        }
    } else if !owned.is_empty() && tid != owned {
        return ownership_refuse("foreign_task");
    }
    if run_lifecycle_tool(&facts.tool) && !owned.is_empty() && !facts.run_id_resolvable {
        return ownership_refuse("run_id_unproven");
    }
    OwnershipVerdict {
        allowed: true,
        task_id: tid,
        refusal: String::new(),
    }
}

/// Port of `kanban_tools._visible` (the schema `check_fn` core).
pub fn visible_to_worker(facts: &OwnershipFacts, to_env_worker: bool) -> bool {
    if facts.delegated_child_context || facts.delegated_child_process {
        return false;
    }
    if trimmed(facts.env_task_id.as_deref()).is_some()
        && facts.dispatcher_owned
        && !facts.non_dispatcher_owned
    {
        return to_env_worker;
    }
    facts.toolset_enabled
}

/// Port of `_require_orchestrator_tool`: a dispatcher worker must not enter board-routing tools.
pub fn orchestrator_verdict(facts: &OwnershipFacts) -> OwnershipVerdict {
    if trimmed(facts.env_task_id.as_deref()).is_some() {
        return ownership_refuse("orchestrator_only");
    }
    OwnershipVerdict {
        allowed: true,
        task_id: String::new(),
        refusal: String::new(),
    }
}

/// Port of `agent.delegation_context.kanban_path_is_fenced`.
pub fn board_mutation_allowed(facts: &OwnershipFacts) -> bool {
    if facts.delegated_child_context || facts.delegated_child_process {
        return false;
    }
    !facts.board_fenced
}

// ------------------------------------------------------------------------ dispatch -------------

/// One candidate row for dispatcher ordering. The fields are the exact CAS preconditions.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskCandidate {
    pub id: String,
    pub status: String,
    pub priority: i64,
    pub created_at: i64,
    pub parents_satisfied: bool,
    pub claim_lock_free: bool,
    pub assignee_matches: bool,
}

/// Whether `claim_task`'s compare-and-swap would accept this row.
pub fn claim_eligible(task: &TaskCandidate) -> bool {
    task.status == "ready"
        && task.parents_satisfied
        && task.claim_lock_free
        && task.assignee_matches
}

/// Facts for a dispatcher tick: the candidate rows and the canonical sort key name.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DispatchFacts {
    pub tasks: Vec<TaskCandidate>,
    /// `VALID_SORT_ORDERS` key; `priority` is the dispatcher default.
    pub order_by: String,
    pub limit: i64,
}

/// Deterministic ordering of dispatchable task ids: eligible rows only, sorted by
/// `VALID_SORT_ORDERS["priority"]` (`priority DESC, created_at ASC`) with an `id` tie-break so two
/// same-instant cards still have one stable order on every host.
pub fn dispatch_order(facts: &DispatchFacts) -> Vec<String> {
    let mut eligible: Vec<&TaskCandidate> = facts
        .tasks
        .iter()
        .filter(|task| claim_eligible(task))
        .collect();
    if facts.order_by == "created" {
        eligible.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
    } else {
        eligible.sort_by(|a, b| {
            b.priority
                .cmp(&a.priority)
                .then_with(|| a.created_at.cmp(&b.created_at))
                .then_with(|| a.id.cmp(&b.id))
        });
    }
    let limit = if facts.limit <= 0 {
        KANBAN_LIST_MAX_LIMIT
    } else {
        facts.limit
    };
    eligible
        .into_iter()
        .take(limit as usize)
        .map(|task| task.id.clone())
        .collect()
}

// ------------------------------------------------------------------------ subscription --------

/// Facts for a watcher-subscription decision (registration, ownership filter, event routing).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SubscriptionFacts {
    pub platform: String,
    pub notifier_profile: Option<String>,
    /// Profiles this notifier serves; when `profile_filter_active`, others are skipped.
    pub owned_profiles: Vec<String>,
    pub profile_filter_active: bool,
    /// The dispatcher-lock owner covers legacy rows without a stamp.
    pub include_unowned: bool,
    pub delivery_mode: Option<String>,
    pub chat_type: Option<String>,
    pub thread_id: Option<String>,
    pub event_kind: String,
    pub event_status: String,
    /// `payload["kind"]` on a `blocked` / `block_loop_detected` event.
    pub event_block_kind: Option<String>,
    pub consecutive_send_failures: i32,
    pub archived: bool,
}

/// Canonical terminal / wake / diagnostic classification from `kanban_watchers_notifier.py`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscriptionVerdict {
    pub selected: bool,
    pub delivery_mode: String,
    pub chat_type: String,
    pub terminal: bool,
    pub wake: bool,
    pub diagnostic: bool,
    pub drop_sub: bool,
    pub remove_on_archive: bool,
    pub refusal: String,
}

pub fn terminal_event(kind: &str) -> bool {
    matches!(
        kind,
        "completed"
            | "blocked"
            | "gave_up"
            | "crashed"
            | "timed_out"
            | "status"
            | "archived"
            | "unblocked"
            | "block_loop_detected"
            | "review_requested"
            | "changes_requested"
    )
}

pub fn wake_event(kind: &str) -> bool {
    matches!(
        kind,
        "completed"
            | "gave_up"
            | "crashed"
            | "timed_out"
            | "blocked"
            | "review_requested"
            | "changes_requested"
            | "block_loop_detected"
    )
}

/// Port of `kanban_watchers_notifier.diagnostic_event`.
pub fn diagnostic_event(kind: &str, block_kind: Option<&str>, status: &str) -> bool {
    if matches!(kind, "crashed" | "timed_out" | "gave_up") {
        return true;
    }
    if matches!(kind, "blocked" | "block_loop_detected") {
        return block_kind != Some("needs_input");
    }
    kind == "status" && matches!(status, "blocked" | "triage")
}

/// Resolve the effective delivery mode like `add_notify_sub`: valid explicit modes win; an
/// `api_server` subscription defaults to `notify+wake`, everything else to `notify`.
pub fn delivery_mode(platform: &str, requested: Option<&str>) -> String {
    if let Some(mode) = requested {
        if matches!(mode, "notify" | "notify+wake" | "wake") {
            return mode.to_string();
        }
    }
    if platform == "api_server" {
        "notify+wake".to_string()
    } else {
        "notify".to_string()
    }
}

/// Port of `_notify_profile_filter` plus `add_notify_sub` defaults and the notifier's
/// send-failure / archive lifecycle rules.
pub fn subscription_verdict(facts: &SubscriptionFacts) -> SubscriptionVerdict {
    let mut selected = true;
    let mut refusal = String::new();
    if facts.profile_filter_active {
        let stamp = trimmed(facts.notifier_profile.as_deref()).unwrap_or_default();
        let owned = facts
            .owned_profiles
            .iter()
            .any(|profile| trimmed(Some(profile)).as_deref() == Some(stamp.as_str()));
        let unowned = facts.include_unowned && stamp.is_empty();
        if !owned && !unowned {
            selected = false;
            refusal = "notifier_profile outside this gateway's ownership".to_string();
        }
    }
    SubscriptionVerdict {
        selected,
        delivery_mode: delivery_mode(&facts.platform, facts.delivery_mode.as_deref()),
        chat_type: trimmed(facts.chat_type.as_deref()).unwrap_or_else(|| "dm".to_string()),
        terminal: terminal_event(&facts.event_kind),
        wake: wake_event(&facts.event_kind),
        diagnostic: diagnostic_event(
            &facts.event_kind,
            facts.event_block_kind.as_deref(),
            &facts.event_status,
        ),
        drop_sub: facts.consecutive_send_failures >= MAX_SEND_FAILURES,
        // Subscriptions are removed only on the irreversible `archived` status, never on a
        // terminal event: `done` is reversible and a crash/respawn must keep notifying.
        remove_on_archive: facts.archived,
        refusal,
    }
}

// ------------------------------------------------------------------------ lineage --------------

/// A parent row used by lineage resolution.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LineageParent {
    pub id: String,
    pub status: String,
    pub tenant: Option<String>,
}

/// Facts for creator-origin inheritance and link edge validation.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LineageFacts {
    pub parents: Vec<LineageParent>,
    pub explicit_tenant: Option<String>,
    pub initial_status: String,
    pub triage: bool,
    /// The creator task's durable `session_id` (empty when it has none).
    pub creator_session_id: String,
    /// The child's own `session_id` (an explicit one always wins).
    pub child_session_id: String,
    /// `MAX(task_events.id)` on the child, used to catch inherited subscriptions up.
    pub child_max_event_id: i64,
    /// Link edge inputs; empty when only creation lineage is being decided.
    pub parent_id: String,
    pub child_id: String,
    pub child_status: String,
    pub child_current_run_id: Option<i64>,
    pub expected_child_run_id: Option<i64>,
    pub would_cycle: bool,
    pub parent_present: bool,
    pub child_present: bool,
}

/// Outcome of creation-time lineage (status, tenant, inherited origin, subscription cursor).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineageVerdict {
    pub status: String,
    pub tenant: Option<String>,
    pub inherited_session_id: String,
    pub subscription_cursor: i64,
    pub refusal: String,
}

/// Port of `inherit_creator_origin` + `initial_task_state` + `_inherit_notify_subs` cursor rule.
pub fn lineage_verdict(facts: &LineageFacts) -> LineageVerdict {
    let blank = LineageVerdict {
        status: String::new(),
        tenant: None,
        inherited_session_id: String::new(),
        subscription_cursor: 0,
        refusal: String::new(),
    };
    if facts
        .parents
        .iter()
        .any(|parent| parent.id.trim().is_empty())
    {
        return LineageVerdict {
            refusal: "unknown parent task(s)".to_string(),
            ..blank
        };
    }
    let tenant = facts.explicit_tenant.clone().or_else(|| {
        facts
            .parents
            .iter()
            .find_map(|parent| trimmed(parent.tenant.as_deref()))
    });
    let status = if facts.initial_status == "blocked" {
        "blocked"
    } else if facts.triage {
        "triage"
    } else if facts.parents.iter().any(|parent| parent.status != "done") {
        "todo"
    } else {
        "ready"
    };
    let inherited_session = if trimmed(Some(&facts.child_session_id)).is_none() {
        trimmed(Some(&facts.creator_session_id)).unwrap_or_default()
    } else {
        facts.child_session_id.clone()
    };
    LineageVerdict {
        status: status.to_string(),
        tenant,
        inherited_session_id: inherited_session,
        subscription_cursor: facts.child_max_event_id.max(0),
        refusal: String::new(),
    }
}

/// Outcome of `link_tasks` edge validation and ready -> todo demotion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkVerdict {
    pub allowed: bool,
    pub gated: bool,
    pub target_status: String,
    pub refusal: String,
}

/// Port of `kanban_db.link_tasks` preconditions (self-link, missing, running child, cycle) and its
/// `ready -> todo` demotion when the parent is not yet terminal.
pub fn link_verdict(facts: &LineageFacts) -> LinkVerdict {
    let refused = |label: &str| LinkVerdict {
        allowed: false,
        gated: false,
        target_status: facts.child_status.clone(),
        refusal: label.to_string(),
    };
    if !facts.parent_present || !facts.child_present {
        return refused("unknown_task");
    }
    if facts.parent_id == facts.child_id {
        return refused("self_link");
    }
    if facts.child_status == "running"
        && (facts.expected_child_run_id.is_none()
            || facts.child_current_run_id != facts.expected_child_run_id)
    {
        return refused("running_child");
    }
    if facts.would_cycle {
        return refused("cycle");
    }
    let parent_terminal = facts.parents.iter().any(|parent| {
        parent.id == facts.parent_id && matches!(parent.status.as_str(), "done" | "archived")
    });
    let gated = !parent_terminal && facts.child_status == "ready";
    LinkVerdict {
        allowed: true,
        gated,
        target_status: if gated {
            "todo".to_string()
        } else {
            facts.child_status.clone()
        },
        refusal: String::new(),
    }
}

// ------------------------------------------------------------------------ redaction ------------

/// Facts for the redaction decision. `mask_secrets` mirrors the injected deterministic seam the
/// fixture generator uses in place of `agent.redact.redact_sensitive_text`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RedactionFacts {
    /// Free text to scrub (a completion summary or a review reason).
    pub text: String,
    /// Clip limit used by `_safe_review_reason`.
    pub limit: usize,
    /// Structured metadata to redact leaf-by-leaf.
    pub metadata: Value,
    /// Whether to report the `kanban_show` field set instead of the summary field set.
    pub full_fields: bool,
}

/// Result of the redaction decision.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RedactionVerdict {
    pub redacted_text: String,
    pub redacted_metadata: Value,
    pub fields: Vec<String>,
}

/// Deterministic secret masker. Every rule is a pure character scan so the Rust core needs no
/// regex crate. The fixture generator installs the identical implementation as the redactor seam.
pub fn mask_secrets(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        let rest = &text[index..];
        if rest.starts_with("sk-") || rest.starts_with("ghp_") {
            let prefix_len = if rest.starts_with("sk-") { 3 } else { 4 };
            let mut end = prefix_len;
            while end < rest.len() && rest.as_bytes()[end].is_ascii_alphanumeric() {
                end += 1;
            }
            if end - prefix_len >= 8 {
                out.push_str("[redacted]");
                index += end;
                continue;
            }
        }
        if rest.starts_with("Bearer ") {
            let mut end = 7usize;
            while end < rest.len() && !rest.as_bytes()[end].is_ascii_whitespace() {
                end += 1;
            }
            if end > 7 {
                out.push_str("Bearer [redacted]");
                index += end;
                continue;
            }
        }
        // `NAME=value` env assignment with a secret-shaped name.
        let mut end = 0usize;
        while end < rest.len() && rest.as_bytes()[end].is_ascii_alphanumeric() {
            end += 1;
        }
        if end > 0 && end < rest.len() && rest.as_bytes()[end] == b'=' {
            let name = &rest[..end];
            let upper = name.to_ascii_uppercase();
            if ["KEY", "TOKEN", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL"]
                .iter()
                .any(|keyword| upper.contains(keyword))
            {
                let mut value_end = end + 1;
                while value_end < rest.len()
                    && !rest.as_bytes()[value_end].is_ascii_whitespace()
                    && rest.as_bytes()[value_end] != b','
                {
                    value_end += 1;
                }
                if value_end > end + 1 {
                    out.push_str(name);
                    out.push_str("=[redacted]");
                    index += value_end;
                    continue;
                }
            }
        }
        let ch = rest.chars().next().unwrap_or(' ');
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

/// Port of `kanban_db.redact_review_value`: redact every string leaf while preserving JSON
/// structure. Dict keys are intentionally left alone (matching the source). Numbers, booleans
/// and nulls pass through unchanged.
pub fn redact_review_value(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(mask_secrets(text)),
        Value::Array(items) => Value::Array(items.iter().map(redact_review_value).collect()),
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (key, item) in map {
                out.insert(key.clone(), redact_review_value(item));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// Whether an index starts a local path the notifier scrubs (`/Users/...`, `C:\...`, ...).
fn local_path_at(text: &str, index: usize, bytes: &[u8]) -> Option<usize> {
    if index > 0 {
        let prev = bytes[index - 1];
        if prev.is_ascii_alphanumeric() || prev == b'_' || prev == b':' || prev == b'/' {
            return None;
        }
    }
    let rest = &text[index..];
    let unix_prefixes = [
        "/Users/",
        "/home/",
        "/private/",
        "/tmp/",
        "/var/",
        "/etc/",
        "/workspace/",
    ];
    if unix_prefixes.iter().any(|prefix| rest.starts_with(prefix)) {
        let mut end = index + 1;
        while end < bytes.len()
            && !bytes[end].is_ascii_whitespace()
            && bytes[end] != b','
            && bytes[end] != b';'
        {
            end += 1;
        }
        return Some(end);
    }
    if bytes.len() >= index + 3
        && bytes[index].is_ascii_alphabetic()
        && bytes[index + 1] == b':'
        && bytes[index + 2] == b'\\'
    {
        let mut end = index + 3;
        while end < bytes.len()
            && !bytes[end].is_ascii_whitespace()
            && bytes[end] != b','
            && bytes[end] != b';'
        {
            end += 1;
        }
        return Some(end);
    }
    None
}

/// Port of `kanban_watchers_notifier._safe_review_reason`: mask secrets, replace local paths,
/// collapse whitespace and clip to `limit - 1` characters plus an ellipsis.
pub fn safe_review_reason(text: &str, limit: usize) -> String {
    let masked = mask_secrets(text);
    let bytes = masked.as_bytes();
    let mut scrubbed = String::with_capacity(masked.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if let Some(end) = local_path_at(&masked, index, bytes) {
            scrubbed.push_str("[local path]");
            index = end;
            continue;
        }
        let ch = masked[index..].chars().next().unwrap_or(' ');
        scrubbed.push(ch);
        index += ch.len_utf8();
    }
    let collapsed: Vec<&str> = scrubbed.split_whitespace().collect();
    let joined = collapsed.join(" ");
    if limit == 0 || joined.chars().count() <= limit {
        return joined;
    }
    let cut = limit.saturating_sub(1);
    let mut clipped = String::new();
    for (offset, ch) in joined.char_indices() {
        if offset + ch.len_utf8() > cut {
            break;
        }
        clipped.push(ch);
    }
    let trimmed = clipped.trim_end().to_string();
    format!("{trimmed}…")
}

/// Decide which fields a worker-facing view contains and redact the supplied text / metadata.
pub fn redaction_verdict(facts: &RedactionFacts) -> RedactionVerdict {
    let fields: Vec<String> = if facts.full_fields {
        TASK_DETAIL_FIELDS
            .iter()
            .map(|name| name.to_string())
            .collect()
    } else {
        TASK_SUMMARY_FIELDS
            .iter()
            .map(|name| name.to_string())
            .collect()
    };
    RedactionVerdict {
        redacted_text: safe_review_reason(&facts.text, facts.limit),
        redacted_metadata: redact_review_value(&facts.metadata),
        fields,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants_match_pinned_defaults() {
        assert_eq!(BLOCK_RECURRENCE_LIMIT, 2);
        assert_eq!(MAX_SEND_FAILURES, 12);
        assert_eq!(KANBAN_LIST_DEFAULT_LIMIT, 50);
        assert_eq!(KANBAN_LIST_MAX_LIMIT, 200);
        assert_eq!(VALID_BLOCK_KINDS.len(), 4);
        assert_eq!(TASK_SUMMARY_FIELDS.len(), 16);
        assert_eq!(TASK_DETAIL_FIELDS.len(), 19);
    }

    #[test]
    fn skills_keep_first_seen_order_and_reject_toolsets() {
        let known = vec!["web".to_string(), "terminal".to_string()];
        let skills = vec![
            " beta ".to_string(),
            "alpha".to_string(),
            "beta".to_string(),
            "".to_string(),
        ];
        assert_eq!(
            normalize_skills(&skills, &known),
            Ok(vec!["beta".to_string(), "alpha".to_string()])
        );
        assert!(normalize_skills(&["a,b".to_string()], &known).is_err());
        assert!(normalize_skills(&["WEB".to_string()], &known).is_err());
    }

    #[test]
    fn block_route_escalates_same_kind_at_the_limit() {
        assert_eq!(
            block_route(Some("dependency"), None, 0),
            ("todo".to_string(), "dependency_wait".to_string(), 0)
        );
        assert_eq!(
            block_route(Some("needs_input"), Some("needs_input"), 1),
            ("triage".to_string(), "block_loop_detected".to_string(), 2)
        );
        assert_eq!(
            block_route(Some("capability"), None, 0),
            ("blocked".to_string(), "blocked".to_string(), 1)
        );
    }

    #[test]
    fn landing_status_restores_review_only_when_parents_are_satisfied() {
        assert_eq!(landing_status(true, "review", true), "review");
        assert_eq!(landing_status(false, "review", true), "todo");
        assert_eq!(landing_status(true, "ready", false), "ready");
    }

    #[test]
    fn delivery_mode_defaults_api_server_to_notify_wake() {
        assert_eq!(delivery_mode("api_server", None), "notify+wake");
        assert_eq!(delivery_mode("api_server", Some("notify")), "notify");
        assert_eq!(delivery_mode("telegram", None), "notify");
        assert_eq!(delivery_mode("telegram", Some("bogus")), "notify");
    }

    #[test]
    fn redaction_masks_tokens_and_local_paths() {
        assert_eq!(mask_secrets("sk-abcdefgh1234"), "[redacted]");
        assert_eq!(mask_secrets("Bearer abcdefgh"), "Bearer [redacted]");
        assert_eq!(mask_secrets("TOKEN=abcdefgh"), "TOKEN=[redacted]");
        assert_eq!(
            safe_review_reason("see /tmp/notes.txt now", 160),
            "see [local path] now"
        );
        assert!(safe_review_reason("x".repeat(50).as_str(), 10).ends_with('…'));
    }

    #[test]
    fn claim_eligibility_requires_all_four_cas_preconditions() {
        let base = TaskCandidate {
            id: "t_1".to_string(),
            status: "ready".to_string(),
            priority: 1,
            created_at: 1,
            parents_satisfied: true,
            claim_lock_free: true,
            assignee_matches: true,
        };
        assert!(claim_eligible(&base));
        assert!(!claim_eligible(&TaskCandidate {
            parents_satisfied: false,
            ..base.clone()
        }));
        assert!(!claim_eligible(&TaskCandidate {
            claim_lock_free: false,
            ..base.clone()
        }));
        assert!(!claim_eligible(&TaskCandidate {
            status: "todo".to_string(),
            ..base
        }));
    }
}
