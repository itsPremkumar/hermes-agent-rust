// Live wiring for SUBAGENT DELEGATION / FAN-OUT.
//
// This module turns the two inert pure cores (`delegation_runtime`, `gateway_delegation`) into a
// callable runtime. It is still side-effect free in itself: every process/thread/network/env
// fact arrives through injected closures and injected config. No provider resolution, credential
// loading, profile discovery, clock read or child process is performed here.
//
// Shape:
//   delegate(request) -> DelegationPlan   validates + asks the pure cores + calls injected spawn
//   collect(handles)  -> FanoutResult     waits via injected join/poll + merges via the pure cores
//
// `Default` is deliberately fail-closed: the spawn closure returns an error, the clock is a
// constant, and max_fanout is 0, so a default runtime can never launch a child.
//
// Refusals are a closed enum of static codes. No request field (goal, context, provider, model,
// profile path, child error text) is ever copied into a refusal, so a secret carried in a request
// or returned by a failed child cannot reach the model through an error string.

use std::collections::BTreeSet;

use crate::delegation_runtime::{CompletionUnit, SlotAllocator, SlotDecision, TaskFact, units_of};
use crate::error::{BackendError, Result};
use crate::gateway_delegation::{
    AdoptionFacts, AdoptionNote, CredentialFacts, CredentialRefusal, GatewayMode, Role, RunMode,
    RunModeFacts, SpawnFacts, SpawnRefusal, adopt_child_result, credential_scope, select_run_mode,
    spawn_authorization,
};

// ---------------------------------------------------------------------------
// Closed refusal vocabulary
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DelegationRefusal {
    NoRuntime,
    NoChildren,
    TooManyTasks,
    Cycle,
    CapabilityMissing,
    ProfileUnbound,
    ProviderNotAllowed,
    ModelNotAllowed,
    TurnBudgetExceeded,
    TokenBudgetExceeded,
    Paused,
    DepthExhausted,
    OneshotExhausted,
    SlotExhausted,
    SpawnFailed,
    ChildJoinFailed,
    ChildTimeout,
    PartialFailure,
}

impl DelegationRefusal {
    pub fn as_str(self) -> &'static str {
        match self {
            DelegationRefusal::NoRuntime => "no_runtime",
            DelegationRefusal::NoChildren => "no_children",
            DelegationRefusal::TooManyTasks => "too_many_tasks",
            DelegationRefusal::Cycle => "cycle_refused",
            DelegationRefusal::CapabilityMissing => "capability_missing",
            DelegationRefusal::ProfileUnbound => "profile_unbound",
            DelegationRefusal::ProviderNotAllowed => "provider_not_allowed",
            DelegationRefusal::ModelNotAllowed => "model_not_allowed",
            DelegationRefusal::TurnBudgetExceeded => "turn_budget_exceeded",
            DelegationRefusal::TokenBudgetExceeded => "token_budget_exceeded",
            DelegationRefusal::Paused => "paused",
            DelegationRefusal::DepthExhausted => "depth_exhausted",
            DelegationRefusal::OneshotExhausted => "oneshot_exhausted",
            DelegationRefusal::SlotExhausted => "slot_exhausted",
            DelegationRefusal::SpawnFailed => "spawn_failed",
            DelegationRefusal::ChildJoinFailed => "child_join_failed",
            DelegationRefusal::ChildTimeout => "child_timeout",
            DelegationRefusal::PartialFailure => "partial_failure",
        }
    }
}

// ---------------------------------------------------------------------------
// Injected facts
// ---------------------------------------------------------------------------

// One requested child. Provider/model/turn/token values are optional: `None` means "use the
// injected config default", and are validated against the injected allow-list and hard caps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subtask {
    pub task_index: usize,
    pub goal: String,
    pub context: String,
    pub group: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub max_iterations: Option<usize>,
    pub max_tokens: Option<usize>,
}

// The whole fan-out request. `parent_chain` holds ancestor call ids (root first); a call id that
// already appears there is a delegation cycle and is refused before any spawn fact is built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelegationRequest {
    pub call_id: String,
    pub depth: usize,
    pub parent_chain: Vec<String>,
    pub tasks: Vec<Subtask>,
    pub profile_home: Option<String>,
    pub oneshot_spent: usize,
    pub spawn_paused: bool,
    pub background_requested: bool,
    pub required_capabilities: Vec<String>,
}

// One child instruction handed to the injected spawn closure. It contains no credentials: the
// closure owns provider resolution, env construction and profile scoping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentRequest {
    pub call_id: String,
    pub task_index: usize,
    pub goal: String,
    pub context: String,
    pub group: Option<String>,
    pub provider: String,
    pub model: String,
    pub max_iterations: usize,
    pub max_tokens: Option<usize>,
    pub profile_home: Option<String>,
    pub role: Role,
    pub depth: usize,
    pub run_mode: RunMode,
    pub parent_chain: Vec<String>,
    pub required_capabilities: Vec<String>,
    pub deadline_ms: i64,
}

// Opaque handle produced by the injected spawn closure. The runtime only reads its identity and
// timing fields; the closure may keep any private state behind `id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentHandle {
    pub id: String,
    pub call_id: String,
    pub task_index: usize,
    pub group: Option<String>,
    pub started_ms: i64,
    pub deadline_ms: i64,
}

// The terminal facts a join/poll reports for one child.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentOutcome {
    pub task_index: usize,
    pub summary: String,
    pub interrupted: bool,
    pub stale_stop: bool,
    pub failed: bool,
    pub completed: bool,
    pub usable_summary: bool,
    pub missed_steer: Option<String>,
}

// Every decision input that is not carried by the per-call request.
pub struct DelegationConfig {
    pub max_fanout: usize,
    pub max_concurrent_children: usize,
    pub max_spawn_depth: usize,
    pub default_provider: String,
    pub default_model: String,
    pub allowed_providers: Vec<String>,
    pub allowed_models: Vec<String>,
    pub max_turns_per_child: usize,
    pub max_tokens_per_child: Option<usize>,
    pub available_capabilities: Vec<String>,
    pub gateway_mode: GatewayMode,
    pub interim_enabled: bool,
    pub non_messaging_surface: bool,
    pub async_delivery_supported: bool,
    pub oneshot_session: bool,
    pub oneshot_max_children: usize,
    pub spawn_paused: bool,
    pub orchestrator_enabled: bool,
    pub profile_bound: bool,
    pub multiplex_active: bool,
    pub inherit_credentials: bool,
    pub own_profile_home: String,
    pub parent_pool_exists: bool,
    pub same_provider_route: bool,
    pub endpoint_matches: bool,
    pub custom_endpoint: bool,
    pub custom_endpoint_registered: bool,
    pub finite_turn: Option<bool>,
    pub session_env_single_query: bool,
    pub external_backend: bool,
    pub child_timeout_ms: i64,
    pub tolerate_partial_failures: bool,
    pub independent_completions: bool,
    pub initial_active_slots: Vec<String>,
}

impl Default for DelegationConfig {
    fn default() -> Self {
        Self {
            max_fanout: 0,
            max_concurrent_children: 1,
            max_spawn_depth: 1,
            default_provider: String::new(),
            default_model: String::new(),
            allowed_providers: Vec::new(),
            allowed_models: Vec::new(),
            max_turns_per_child: 0,
            max_tokens_per_child: None,
            available_capabilities: Vec::new(),
            gateway_mode: GatewayMode::Auto,
            interim_enabled: false,
            non_messaging_surface: false,
            async_delivery_supported: false,
            oneshot_session: false,
            oneshot_max_children: 0,
            spawn_paused: true,
            orchestrator_enabled: false,
            profile_bound: false,
            multiplex_active: false,
            inherit_credentials: false,
            own_profile_home: String::new(),
            parent_pool_exists: false,
            same_provider_route: false,
            endpoint_matches: false,
            custom_endpoint: false,
            custom_endpoint_registered: false,
            finite_turn: None,
            session_env_single_query: false,
            external_backend: false,
            child_timeout_ms: 0,
            tolerate_partial_failures: false,
            independent_completions: false,
            initial_active_slots: Vec::new(),
        }
    }
}

// Named aliases for the boxed injected closures. They keep the public signatures of `ChildWait`
// and `DelegationRuntime` below clippy's `type_complexity` threshold while staying transparent to
// callers: an alias is exactly the same type as the boxed closure it names.
pub type SpawnFn = Box<dyn Fn(SubagentRequest) -> Result<SubagentHandle>>;
pub type ClockFn = Box<dyn Fn() -> i64>;
pub type JoinFn = Box<dyn Fn(&SubagentHandle) -> Result<SubagentOutcome>>;
pub type PollFn = Box<dyn Fn(&SubagentHandle, i64) -> Option<SubagentOutcome>>;

// How `collect` learns that a child finished. `Join` calls an injected blocking-style closure;
// `Poll` samples an injected closure against the injected clock and gives up at the deadline.
pub enum ChildWait {
    Join(JoinFn),
    Poll { poll: PollFn, max_polls: usize },
}

// ---------------------------------------------------------------------------
// Decision outcomes
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelegationPlan {
    pub call_id: String,
    pub children: Vec<SubagentHandle>,
    pub requests: Vec<SubagentRequest>,
    pub run_mode: RunMode,
    pub role: Role,
    pub child_depth: usize,
    pub started_ms: i64,
    pub deadline_ms: i64,
    pub refusal: Option<DelegationRefusal>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildResult {
    pub call_id: String,
    pub task_index: usize,
    pub subagent_id: String,
    pub group: Option<String>,
    pub status: String,
    pub exit_reason: String,
    pub truncated: bool,
    pub summary: String,
    pub note: Option<AdoptionNote>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FanoutResult {
    pub status: String,
    pub units: Vec<CompletionUnit>,
    pub results: Vec<ChildResult>,
    pub refusal: Option<DelegationRefusal>,
    pub tolerated_failures: usize,
    pub total_duration_ms: i64,
}

// ---------------------------------------------------------------------------
// Runtime
// ---------------------------------------------------------------------------

pub struct DelegationRuntime {
    config: DelegationConfig,
    spawn: SpawnFn,
    now: ClockFn,
    wait: ChildWait,
    slots: SlotAllocator,
}

impl Default for DelegationRuntime {
    fn default() -> Self {
        Self {
            config: DelegationConfig::default(),
            spawn: Box::new(|_| {
                Err(BackendError::Tool(
                    "live delegation is not configured".to_string(),
                ))
            }),
            now: Box::new(|| 0),
            wait: ChildWait::Join(Box::new(|_| {
                Err(BackendError::Tool(
                    "live delegation is not configured".to_string(),
                ))
            })),
            slots: SlotAllocator::new(0),
        }
    }
}

impl DelegationRuntime {
    pub fn new(config: DelegationConfig, spawn: SpawnFn, now: ClockFn, wait: ChildWait) -> Self {
        let max_concurrent = config.max_concurrent_children;
        let mut slots = SlotAllocator::new(max_concurrent);
        for slot in &config.initial_active_slots {
            let _ = slots.acquire(slot);
        }
        Self {
            config,
            spawn,
            now,
            wait,
            slots,
        }
    }

    // Validate the whole batch before spawning anything, so a refusal never leaves a half-spawned
    // fan-out behind. Every allow/deny/route/limit verdict comes from a pure core.
    pub fn delegate(&mut self, request: &DelegationRequest) -> DelegationPlan {
        let started_ms = (self.now)();
        let mut plan = DelegationPlan {
            call_id: request.call_id.clone(),
            children: Vec::new(),
            requests: Vec::new(),
            run_mode: RunMode::Inline,
            role: Role::Leaf,
            child_depth: request.depth + 1,
            started_ms,
            deadline_ms: started_ms.saturating_add(self.config.child_timeout_ms.max(0)),
            refusal: None,
        };

        if self.config.max_fanout == 0 {
            plan.refusal = Some(DelegationRefusal::NoRuntime);
            return plan;
        }
        if request.tasks.is_empty() {
            plan.refusal = Some(DelegationRefusal::NoChildren);
            return plan;
        }
        if request.tasks.len() > self.config.max_fanout {
            plan.refusal = Some(DelegationRefusal::TooManyTasks);
            return plan;
        }
        if request
            .parent_chain
            .iter()
            .any(|ancestor| ancestor == &request.call_id)
        {
            plan.refusal = Some(DelegationRefusal::Cycle);
            return plan;
        }
        if request.required_capabilities.iter().any(|needed| {
            !self
                .config
                .available_capabilities
                .iter()
                .any(|available| available == needed)
        }) {
            plan.refusal = Some(DelegationRefusal::CapabilityMissing);
            return plan;
        }

        // Slot capacity, depth, pause, one-shot budget and profile binding: pure spawn gate.
        let slot_key = request.call_id.clone();
        let active: BTreeSet<String> = self.slots.active_slots().into_iter().collect();
        let spawn_verdict = spawn_authorization(&SpawnFacts {
            depth: request.depth,
            max_spawn_depth: self.config.max_spawn_depth,
            max_concurrent_children: self.config.max_concurrent_children,
            active_slots: active,
            slot_key: slot_key.clone(),
            spawn_paused: self.config.spawn_paused || request.spawn_paused,
            oneshot_session: self.config.oneshot_session,
            oneshot_spent: request.oneshot_spent,
            oneshot_max_children: self.config.oneshot_max_children,
            orchestrator_enabled: self.config.orchestrator_enabled,
            profile_home: request.profile_home.clone(),
            profile_bound: self.config.profile_bound,
            requested_children: request.tasks.len(),
        });
        if !spawn_verdict.allowed {
            plan.refusal = Some(match spawn_verdict.reason {
                Some(SpawnRefusal::Paused) => DelegationRefusal::Paused,
                Some(SpawnRefusal::DepthExhausted) => DelegationRefusal::DepthExhausted,
                Some(SpawnRefusal::ProfileUnbound) => DelegationRefusal::ProfileUnbound,
                Some(SpawnRefusal::OneshotExhausted) => DelegationRefusal::OneshotExhausted,
                Some(SpawnRefusal::SlotExhausted) => DelegationRefusal::SlotExhausted,
                None => DelegationRefusal::SpawnFailed,
            });
            return plan;
        }
        plan.role = spawn_verdict.effective_role;
        plan.child_depth = spawn_verdict.child_depth;

        // Credential scope and routed-home binding: pure credential gate.
        let primary_provider = request
            .tasks
            .first()
            .and_then(|task| task.provider.as_deref())
            .filter(|provider| !provider.is_empty())
            .unwrap_or(self.config.default_provider.as_str());
        let target_is_launch_profile = match request.profile_home.as_deref() {
            None => true,
            Some(home) => home == self.config.own_profile_home.as_str(),
        };
        let credential_verdict = credential_scope(&CredentialFacts {
            profile_home: request.profile_home.clone(),
            target_is_launch_profile,
            profile_bound: self.config.profile_bound,
            multiplex_active: self.config.multiplex_active,
            inherit_credentials: self.config.inherit_credentials,
            provider: !primary_provider.is_empty(),
            parent_pool_exists: self.config.parent_pool_exists,
            same_provider: self.config.same_provider_route,
            endpoint_matches: self.config.endpoint_matches,
            custom_endpoint: self.config.custom_endpoint,
            custom_endpoint_registered: self.config.custom_endpoint_registered,
            delegated_context_marker: true,
        });
        if !credential_verdict.allowed {
            plan.refusal = Some(match credential_verdict.reason {
                Some(CredentialRefusal::UnboundProfile) => DelegationRefusal::ProfileUnbound,
                None => DelegationRefusal::SpawnFailed,
            });
            return plan;
        }

        // Inline / async / external routing: pure mode gate.
        let pool_at_capacity = self.slots.active_count() >= self.slots.max_concurrent;
        let mode_verdict = select_run_mode(&RunModeFacts {
            depth: request.depth,
            background_requested: request.background_requested,
            gateway_mode: self.config.gateway_mode,
            interim_enabled: self.config.interim_enabled,
            non_messaging_surface: self.config.non_messaging_surface,
            async_delivery_supported: self.config.async_delivery_supported,
            oneshot_session: self.config.oneshot_session,
            finite_turn: self.config.finite_turn,
            session_env_single_query: self.config.session_env_single_query,
            pool_at_capacity,
            external_backend: self.config.external_backend,
        });
        plan.run_mode = mode_verdict.mode;

        // Per-child allow-lists and hard caps. All checks are static-code refusals: no request
        // string is ever interpolated into a refusal.
        let mut outgoing = Vec::with_capacity(request.tasks.len());
        for task in &request.tasks {
            let provider = task
                .provider
                .as_deref()
                .filter(|value| !value.is_empty())
                .unwrap_or(self.config.default_provider.as_str());
            if !provider.is_empty()
                && !self
                    .config
                    .allowed_providers
                    .iter()
                    .any(|allowed| allowed == provider)
            {
                plan.refusal = Some(DelegationRefusal::ProviderNotAllowed);
                return plan;
            }
            let model = task
                .model
                .as_deref()
                .filter(|value| !value.is_empty())
                .unwrap_or(self.config.default_model.as_str());
            if !model.is_empty()
                && !self
                    .config
                    .allowed_models
                    .iter()
                    .any(|allowed| allowed == model)
            {
                plan.refusal = Some(DelegationRefusal::ModelNotAllowed);
                return plan;
            }
            let max_iterations = task
                .max_iterations
                .unwrap_or(self.config.max_turns_per_child);
            if max_iterations == 0
                || (self.config.max_turns_per_child > 0
                    && max_iterations > self.config.max_turns_per_child)
            {
                plan.refusal = Some(DelegationRefusal::TurnBudgetExceeded);
                return plan;
            }
            let max_tokens = task.max_tokens.or(self.config.max_tokens_per_child);
            if let (Some(limit), Some(wanted)) = (self.config.max_tokens_per_child, max_tokens) {
                if wanted == 0 || wanted > limit {
                    plan.refusal = Some(DelegationRefusal::TokenBudgetExceeded);
                    return plan;
                }
            }
            outgoing.push(SubagentRequest {
                call_id: request.call_id.clone(),
                task_index: task.task_index,
                goal: task.goal.clone(),
                context: task.context.clone(),
                group: task.group.clone(),
                provider: provider.to_string(),
                model: model.to_string(),
                max_iterations,
                max_tokens,
                profile_home: request.profile_home.clone(),
                role: plan.role,
                depth: plan.child_depth,
                run_mode: plan.run_mode,
                parent_chain: {
                    let mut chain = request.parent_chain.clone();
                    chain.push(request.call_id.clone());
                    chain
                },
                required_capabilities: request.required_capabilities.clone(),
                deadline_ms: plan.deadline_ms,
            });
        }

        let mut handles = Vec::with_capacity(outgoing.len());
        for child in &outgoing {
            match (self.spawn)(child.clone()) {
                Ok(handle) => handles.push(handle),
                Err(_) => {
                    plan.refusal = Some(DelegationRefusal::SpawnFailed);
                    return plan;
                }
            }
        }
        if self.slots.acquire(&slot_key) == SlotDecision::Rejected {
            plan.refusal = Some(DelegationRefusal::SlotExhausted);
            return plan;
        }

        plan.requests = outgoing;
        plan.children = handles;
        plan
    }

    // Wait for every admitted child, adopt each terminal result through the pure adoption core,
    // then merge through the pure completion-unit core. A partial failure is refused unless the
    // injected config explicitly tolerates it.
    pub fn collect(&mut self, handles: &[SubagentHandle]) -> FanoutResult {
        let outcome = self.collect_inner(handles);
        if let Some(first) = handles.first() {
            let _ = self.slots.release(&first.call_id);
        }
        outcome
    }

    fn collect_inner(&self, handles: &[SubagentHandle]) -> FanoutResult {
        let started_ms = (self.now)();
        let mut result = FanoutResult {
            status: "completed".to_string(),
            units: Vec::new(),
            results: Vec::new(),
            refusal: None,
            tolerated_failures: 0,
            total_duration_ms: 0,
        };
        if handles.is_empty() {
            result.refusal = Some(DelegationRefusal::NoChildren);
            result.status = "failed".to_string();
            return result;
        }

        let mut ordered: Vec<&SubagentHandle> = handles.iter().collect();
        ordered.sort_by(|left, right| {
            left.task_index
                .cmp(&right.task_index)
                .then_with(|| left.id.cmp(&right.id))
        });

        let mut child_results = Vec::with_capacity(ordered.len());
        let mut failures = 0usize;
        for handle in ordered {
            let outcome = match &self.wait {
                ChildWait::Join(join) => match join(handle) {
                    Ok(outcome) => outcome,
                    Err(_) => {
                        result.refusal = Some(DelegationRefusal::ChildJoinFailed);
                        result.status = "failed".to_string();
                        result.total_duration_ms = (self.now)().saturating_sub(started_ms);
                        return result;
                    }
                },
                ChildWait::Poll { poll, max_polls } => {
                    let mut outcome = None;
                    for _ in 0..*max_polls {
                        let now = (self.now)();
                        if let Some(found) = poll(handle, now) {
                            outcome = Some(found);
                            break;
                        }
                        if now >= handle.deadline_ms {
                            break;
                        }
                    }
                    match outcome {
                        Some(outcome) => outcome,
                        None => {
                            result.refusal = Some(DelegationRefusal::ChildTimeout);
                            result.status = "failed".to_string();
                            result.total_duration_ms = (self.now)().saturating_sub(started_ms);
                            return result;
                        }
                    }
                }
            };
            let adoption = adopt_child_result(&AdoptionFacts {
                interrupted: outcome.interrupted,
                stale_stop: outcome.stale_stop,
                failed: outcome.failed,
                completed: outcome.completed,
                usable_summary: outcome.usable_summary,
                missed_steer: outcome.missed_steer.clone(),
            });
            if adoption.status != "completed" {
                failures += 1;
            }
            child_results.push(ChildResult {
                call_id: handle.call_id.clone(),
                task_index: handle.task_index,
                subagent_id: handle.id.clone(),
                group: handle.group.clone(),
                status: adoption.status,
                exit_reason: adoption.exit_reason,
                truncated: adoption.truncated,
                summary: outcome.summary,
                note: adoption.note,
            });
        }

        result.total_duration_ms = (self.now)().saturating_sub(started_ms);
        if failures > 0 && !self.config.tolerate_partial_failures {
            result.refusal = Some(DelegationRefusal::PartialFailure);
            result.status = "failed".to_string();
            return result;
        }
        if failures > 0 {
            result.status = "partial".to_string();
            result.tolerated_failures = failures;
        }

        let facts: Vec<TaskFact> = child_results
            .iter()
            .map(|child| TaskFact {
                call_id: child.call_id.clone(),
                task_index: child.task_index,
                group: child.group.clone(),
                status: child.status.clone(),
                summary: child.summary.clone(),
            })
            .collect();
        let mut units = units_of(&facts, self.config.independent_completions);
        units.sort_by_key(|unit| unit.task_indexes.first().copied().unwrap_or(usize::MAX));
        result.units = units;
        result.results = child_results;
        result
    }
}

// ---------------------------------------------------------------------------
// Tests: fake spawns, fake clocks, no threads / processes / network
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    fn config() -> DelegationConfig {
        DelegationConfig {
            max_fanout: 8,
            max_concurrent_children: 8,
            max_spawn_depth: 2,
            default_provider: "p".to_string(),
            default_model: "m".to_string(),
            allowed_providers: vec!["p".to_string()],
            allowed_models: vec!["m".to_string()],
            max_turns_per_child: 12,
            max_tokens_per_child: Some(4096),
            available_capabilities: vec![
                "terminal".to_string(),
                "memory".to_string(),
                "delegate_task".to_string(),
            ],
            non_messaging_surface: true,
            async_delivery_supported: true,
            oneshot_max_children: 8,
            spawn_paused: false,
            profile_bound: true,
            own_profile_home: "/home/launch".to_string(),
            parent_pool_exists: true,
            same_provider_route: true,
            endpoint_matches: true,
            child_timeout_ms: 1_000,
            independent_completions: true,
            ..DelegationConfig::default()
        }
    }

    fn request(count: usize) -> DelegationRequest {
        DelegationRequest {
            call_id: "call-1".to_string(),
            depth: 0,
            parent_chain: vec!["root".to_string()],
            tasks: (0..count)
                .map(|index| Subtask {
                    task_index: index,
                    goal: format!("do a specific self-contained job number {index}"),
                    context: String::new(),
                    group: None,
                    provider: None,
                    model: None,
                    max_iterations: None,
                    max_tokens: None,
                })
                .collect(),
            profile_home: None,
            oneshot_spent: 0,
            spawn_paused: false,
            background_requested: false,
            required_capabilities: vec!["terminal".to_string()],
        }
    }

    fn recording_spawn(
        seen: Rc<RefCell<Vec<SubagentRequest>>>,
    ) -> Box<dyn Fn(SubagentRequest) -> Result<SubagentHandle>> {
        Box::new(move |child| {
            seen.borrow_mut().push(child.clone());
            Ok(SubagentHandle {
                id: format!("child-{}", child.task_index),
                call_id: child.call_id.clone(),
                task_index: child.task_index,
                group: child.group,
                started_ms: 0,
                deadline_ms: child.deadline_ms,
            })
        })
    }

    fn join_ok() -> ChildWait {
        ChildWait::Join(Box::new(|handle| {
            Ok(SubagentOutcome {
                task_index: handle.task_index,
                summary: format!("summary-{handle:?}"),
                interrupted: false,
                stale_stop: false,
                failed: false,
                completed: true,
                usable_summary: true,
                missed_steer: None,
            })
        }))
    }

    #[test]
    fn happy_fanout_merges_in_task_order() {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let clock = Rc::new(Cell::new(100i64));
        let now = {
            let clock = clock.clone();
            Box::new(move || clock.get()) as Box<dyn Fn() -> i64>
        };
        let mut runtime =
            DelegationRuntime::new(config(), recording_spawn(seen.clone()), now, join_ok());
        let plan = runtime.delegate(&request(2));

        assert_eq!(plan.refusal, None);
        assert_eq!(plan.children.len(), 2);
        assert_eq!(plan.role, Role::Leaf);
        assert_eq!(plan.run_mode, RunMode::Inline);
        assert_eq!(seen.borrow().len(), 2);
        assert_eq!(seen.borrow()[0].task_index, 0);
        assert_eq!(seen.borrow()[1].task_index, 1);

        let outcome = runtime.collect(&plan.children);
        assert_eq!(outcome.refusal, None);
        assert_eq!(outcome.status, "completed");
        assert_eq!(outcome.results.len(), 2);
        assert_eq!(outcome.results[0].status, "completed");
        assert_eq!(outcome.units.len(), 2);
        assert_eq!(outcome.units[0].task_indexes, vec![0]);
        assert_eq!(outcome.units[1].task_indexes, vec![1]);
    }

    #[test]
    fn fanout_cap_is_enforced_before_any_spawn() {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut cfg = config();
        cfg.max_fanout = 2;
        let mut runtime = DelegationRuntime::new(
            cfg,
            recording_spawn(seen.clone()),
            Box::new(|| 1),
            join_ok(),
        );
        let plan = runtime.delegate(&request(3));
        assert_eq!(plan.refusal, Some(DelegationRefusal::TooManyTasks));
        assert!(plan.children.is_empty());
        assert!(seen.borrow().is_empty());
    }

    #[test]
    fn cycle_is_refused() {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut runtime = DelegationRuntime::new(
            config(),
            recording_spawn(seen.clone()),
            Box::new(|| 1),
            join_ok(),
        );
        let mut call = request(1);
        call.parent_chain = vec!["call-1".to_string()];
        let plan = runtime.delegate(&call);
        assert_eq!(plan.refusal, Some(DelegationRefusal::Cycle));
        assert!(plan.children.is_empty());
        assert!(seen.borrow().is_empty());
    }

    #[test]
    fn unscoped_profile_is_refused_by_spawn_gate() {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut cfg = config();
        cfg.profile_bound = false;
        let mut runtime = DelegationRuntime::new(
            cfg,
            recording_spawn(seen.clone()),
            Box::new(|| 1),
            join_ok(),
        );
        let mut call = request(1);
        call.profile_home = Some("/home/other".to_string());
        let plan = runtime.delegate(&call);
        assert_eq!(plan.refusal, Some(DelegationRefusal::ProfileUnbound));
        assert!(seen.borrow().is_empty());
    }

    #[test]
    fn unscoped_multiplex_credentials_are_refused_by_credential_gate() {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut cfg = config();
        cfg.profile_bound = false;
        cfg.multiplex_active = true;
        cfg.inherit_credentials = true;
        let mut runtime = DelegationRuntime::new(
            cfg,
            recording_spawn(seen.clone()),
            Box::new(|| 1),
            join_ok(),
        );
        let plan = runtime.delegate(&request(1));
        assert_eq!(plan.refusal, Some(DelegationRefusal::ProfileUnbound));
        assert!(seen.borrow().is_empty());
    }

    #[test]
    fn missing_capability_is_refused() {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut runtime = DelegationRuntime::new(
            config(),
            recording_spawn(seen.clone()),
            Box::new(|| 1),
            join_ok(),
        );
        let mut call = request(1);
        call.required_capabilities = vec!["browser_write".to_string()];
        let plan = runtime.delegate(&call);
        assert_eq!(plan.refusal, Some(DelegationRefusal::CapabilityMissing));
        assert!(seen.borrow().is_empty());
    }

    #[test]
    fn slot_capacity_is_delegated_to_the_pure_core() {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut cfg = config();
        cfg.max_concurrent_children = 1;
        cfg.initial_active_slots = vec!["another-call".to_string()];
        let mut runtime = DelegationRuntime::new(
            cfg,
            recording_spawn(seen.clone()),
            Box::new(|| 1),
            join_ok(),
        );
        let plan = runtime.delegate(&request(2));
        assert_eq!(plan.refusal, Some(DelegationRefusal::SlotExhausted));
        assert!(seen.borrow().is_empty());
    }

    #[test]
    fn per_child_provider_model_turn_and_token_caps_are_enforced() {
        let build = || {
            DelegationRuntime::new(
                config(),
                recording_spawn(Rc::new(RefCell::new(Vec::new()))),
                Box::new(|| 1),
                join_ok(),
            )
        };
        let mut call = request(1);
        call.tasks[0].provider = Some("unknown".to_string());
        assert_eq!(
            build().delegate(&call).refusal,
            Some(DelegationRefusal::ProviderNotAllowed)
        );

        let mut call = request(1);
        call.tasks[0].model = Some("unknown".to_string());
        assert_eq!(
            build().delegate(&call).refusal,
            Some(DelegationRefusal::ModelNotAllowed)
        );

        let mut call = request(1);
        call.tasks[0].max_iterations = Some(13);
        assert_eq!(
            build().delegate(&call).refusal,
            Some(DelegationRefusal::TurnBudgetExceeded)
        );

        let mut call = request(1);
        call.tasks[0].max_tokens = Some(4097);
        assert_eq!(
            build().delegate(&call).refusal,
            Some(DelegationRefusal::TokenBudgetExceeded)
        );
    }

    #[test]
    fn partial_failure_is_refused_unless_tolerated() {
        let spawn = |cfg: DelegationConfig| {
            let mut runtime = DelegationRuntime::new(
                cfg,
                recording_spawn(Rc::new(RefCell::new(Vec::new()))),
                Box::new(|| 5),
                ChildWait::Join(Box::new(|handle: &SubagentHandle| {
                    Ok(SubagentOutcome {
                        task_index: handle.task_index,
                        summary: "partial".to_string(),
                        interrupted: false,
                        stale_stop: false,
                        failed: handle.task_index == 1,
                        completed: handle.task_index == 0,
                        usable_summary: true,
                        missed_steer: None,
                    })
                })),
            );
            let plan = runtime.delegate(&request(2));
            runtime.collect(&plan.children)
        };
        let strict = spawn(config());
        assert_eq!(strict.refusal, Some(DelegationRefusal::PartialFailure));
        assert_eq!(strict.status, "failed");
        assert!(strict.units.is_empty());

        let mut tolerant_cfg = config();
        tolerant_cfg.tolerate_partial_failures = true;
        let tolerant = spawn(tolerant_cfg);
        assert_eq!(tolerant.refusal, None);
        assert_eq!(tolerant.status, "partial");
        assert_eq!(tolerant.tolerated_failures, 1);
        assert_eq!(tolerant.units.len(), 2);
    }

    #[test]
    fn deterministic_ordering_and_grouping() {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let mut runtime = DelegationRuntime::new(
            config(),
            recording_spawn(seen.clone()),
            Box::new(|| 10),
            ChildWait::Join(Box::new(|handle: &SubagentHandle| {
                Ok(SubagentOutcome {
                    task_index: handle.task_index,
                    summary: format!("s{}", handle.task_index),
                    interrupted: false,
                    stale_stop: false,
                    failed: false,
                    completed: true,
                    usable_summary: true,
                    missed_steer: None,
                })
            })),
        );
        let mut call = request(2);
        for task in &mut call.tasks {
            task.group = Some("g".to_string());
        }
        let plan = runtime.delegate(&call);

        let mut reversed = plan.children.clone();
        reversed.reverse();
        let outcome = runtime.collect(&reversed);
        assert_eq!(outcome.refusal, None);
        assert_eq!(outcome.results.len(), 2);
        assert_eq!(outcome.results[0].task_index, 0);
        assert_eq!(outcome.results[1].task_index, 1);
        assert_eq!(outcome.units.len(), 1);
        assert_eq!(outcome.units[0].task_indexes, vec![0, 1]);
        assert_eq!(outcome.units[0].summary, "s0\ns1");
    }

    #[test]
    fn no_secret_reaches_an_error() {
        let secret = "sk-SUPERSECRET-99123";
        let spawn: Box<dyn Fn(SubagentRequest) -> Result<SubagentHandle>> =
            Box::new(move |_child: SubagentRequest| {
                Err(BackendError::Tool(format!(
                    "provider key {secret} was rejected"
                )))
            });
        let mut runtime = DelegationRuntime::new(config(), spawn, Box::new(|| 1), join_ok());
        let mut call = request(1);
        call.tasks[0].context = format!("token={secret}");
        call.tasks[0].goal = format!("summarize {secret}");
        let plan = runtime.delegate(&call);
        let refusal = plan.refusal.expect("spawn must fail closed");
        assert_eq!(refusal, DelegationRefusal::SpawnFailed);
        assert!(!format!("{refusal:?}").contains(secret));
        assert!(!refusal.as_str().contains(secret));

        let mut bad_provider = request(1);
        bad_provider.tasks[0].provider = Some(format!("{secret}-provider"));
        let refusal = runtime
            .delegate(&bad_provider)
            .refusal
            .expect("unknown provider must be refused");
        assert_eq!(refusal, DelegationRefusal::ProviderNotAllowed);
        assert!(!format!("{refusal:?}").contains(secret));
        assert!(!refusal.as_str().contains(secret));

        let mut too_many = request(9);
        too_many.tasks[0].goal = secret.to_string();
        let refusal = runtime
            .delegate(&too_many)
            .refusal
            .expect("fan-out cap must refuse");
        assert_eq!(refusal, DelegationRefusal::TooManyTasks);
        assert!(!format!("{refusal:?}").contains(secret));
        assert!(!refusal.as_str().contains(secret));
    }

    #[test]
    fn default_runtime_is_fail_closed() {
        let mut runtime = DelegationRuntime::default();
        let plan = runtime.delegate(&request(1));
        assert_eq!(plan.refusal, Some(DelegationRefusal::NoRuntime));
        assert!(plan.children.is_empty());
    }

    #[test]
    fn poll_wait_honors_the_injected_clock_and_deadline() {
        let clock = Rc::new(Cell::new(0i64));
        let poll_clock = clock.clone();
        let poll = Box::new(move |handle: &SubagentHandle, now: i64| {
            poll_clock.set(now + 10);
            (now >= 20).then(|| SubagentOutcome {
                task_index: handle.task_index,
                summary: "polled".to_string(),
                interrupted: false,
                stale_stop: false,
                failed: false,
                completed: true,
                usable_summary: true,
                missed_steer: None,
            })
        });
        let mut runtime = DelegationRuntime::new(
            config(),
            recording_spawn(Rc::new(RefCell::new(Vec::new()))),
            Box::new(move || clock.get()),
            ChildWait::Poll { poll, max_polls: 8 },
        );
        let plan = runtime.delegate(&request(1));
        let outcome = runtime.collect(&plan.children);
        assert_eq!(outcome.refusal, None);
        assert_eq!(outcome.status, "completed");
        assert_eq!(outcome.units.len(), 1);

        let mut never = DelegationRuntime::new(
            config(),
            recording_spawn(Rc::new(RefCell::new(Vec::new()))),
            Box::new(|| 5),
            ChildWait::Poll {
                poll: Box::new(|_handle: &SubagentHandle, _now: i64| None),
                max_polls: 4,
            },
        );
        let plan = never.delegate(&request(1));
        let outcome = never.collect(&plan.children);
        assert_eq!(outcome.refusal, Some(DelegationRefusal::ChildTimeout));
        assert!(outcome.units.is_empty());
    }
}
