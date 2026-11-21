//! F4 delegation async-lifecycle **pure state machine**: completion units, slot capacity,
//! heartbeat emission and stop fan-out — with every external fact injected.
//!
//! Rust port of the pinned Python facts recorded in
//! `migration/fixtures/delegation_runtime.json` (generator:
//! `migration/gen_delegation_runtime_fixtures.py`). This module never spawns a child, reads a
//! clock/env var, opens a socket or touches the user's home. It is a decision core only:
//!
//! * [`units_of`] mirrors `tools/delegate_tool_dispatch.py::_units_of`: with
//!   `independent_completions` on, tasks sharing a non-empty `group` join into ONE completion
//!   unit and ungrouped tasks each report alone; off, a whole call is one unit. Group keys are
//!   scoped by call id and units are emitted in first-appearance order.
//! * [`SlotAllocator`] mirrors `tools/async_delegation.py::_dispatch_admitted`: capacity is the
//!   count of DISTINCT active slot keys; a unit whose slot is already active is admitted even
//!   when the pool is full (units of one call queue behind the first unit's slot); a brand-new
//!   slot at capacity is rejected, never queued. Active slots are a sorted set.
//! * [`heartbeat_tick`] mirrors `tools/process_registry.py`'s due/emit loop: the interval is
//!   floored at [`HEARTBEAT_MIN_MS`]; a due, active tick re-anchors `last` and only fires when
//!   there is new output (a quiet tick is skipped).
//! * [`stop_fanout`] mirrors the delegation stop contract in `tools/AGENTS.md`: a turn stop
//!   reaches only attached children; detached background units survive it. Only an explicit
//!   `/stop` ends them.
//!
//! # Deliberately PARTIAL (documented, never faked)
//!
//! There are no real child processes, transcripts, completion queue, delivery or persistence
//! here. The `delegate_task` handler's `ChildRunner` seam in `tools.rs` still fails closed; this
//! slice ports only the pure lifecycle decisions so they can be verified byte-for-byte against
//! the Python reference before any side effects are wired.

use std::collections::BTreeSet;

/// `tools/process_registry.py::HEARTBEAT_MIN_SECONDS` (60s) in milliseconds.
pub const HEARTBEAT_MIN_MS: i64 = 60_000;

/// Grouped-unit status precedence: a failed/interrupted child is never hidden behind a
/// completed sibling. Mirrors `_STATUS_PRECEDENCE` in the Python reference generator.
const STATUS_PRECEDENCE: [&str; 3] = ["interrupted", "failed", "completed"];

/// One injected completion fact for a single task of a `delegate_task` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskFact {
    pub call_id: String,
    pub task_index: usize,
    /// `None` or `""` means ungrouped (the task reports alone).
    pub group: Option<String>,
    pub status: String,
    pub summary: String,
}

/// One completion unit: a single message that re-enters the conversation when its member
/// children finish. This is the Rust counterpart of a Python completion unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionUnit {
    pub call_id: String,
    pub group: Option<String>,
    pub status: String,
    pub summary: String,
    /// Diagnostic: member task indexes in ascending order (makes grouping observable).
    pub task_indexes: Vec<usize>,
}

impl CompletionUnit {
    /// Build a unit directly from injected call-level facts (one fact -> one unit).
    pub fn from_facts(call_id: &str, group: Option<&str>, status: &str, summary: &str) -> Self {
        Self {
            call_id: call_id.to_string(),
            group: group.map(str::to_string),
            status: status.to_string(),
            summary: summary.to_string(),
            task_indexes: Vec::new(),
        }
    }
}

/// Internal grouping key. `Call` is the `independent_completions=false` whole-call unit;
/// `Group` and `Index` are the per-task/per-group keys of `_units_of`.
#[derive(Clone, PartialEq, Eq)]
enum UnitKey {
    Call(String),
    Group(String, String),
    Index(String, usize),
}

fn merge_status(statuses: &[String]) -> String {
    for candidate in STATUS_PRECEDENCE {
        if statuses.iter().any(|status| status.as_str() == candidate) {
            return candidate.to_string();
        }
    }
    statuses
        .first()
        .cloned()
        .unwrap_or_else(|| "completed".to_string())
}

fn merge_summary(summaries: &[String]) -> String {
    summaries
        .iter()
        .filter(|summary| !summary.is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join("\n")
}

/// Partition injected task facts into completion units (in first-appearance order).
///
/// Grouped facts with the same `(call_id, group)` collapse into one unit; ungrouped facts each
/// become their own unit. With `independent_completions=false` all facts of a call collapse into
/// a single whole-call unit. Members are ordered by `task_index` before status/summary merging,
/// so the result is independent of input order.
pub fn units_of(facts: &[TaskFact], independent_completions: bool) -> Vec<CompletionUnit> {
    let mut buckets: Vec<(UnitKey, Vec<usize>)> = Vec::new();
    for (position, fact) in facts.iter().enumerate() {
        let key = if independent_completions {
            match fact.group.as_deref() {
                Some(group) if !group.is_empty() => {
                    UnitKey::Group(fact.call_id.clone(), group.to_string())
                }
                _ => UnitKey::Index(fact.call_id.clone(), fact.task_index),
            }
        } else {
            UnitKey::Call(fact.call_id.clone())
        };
        match buckets.iter_mut().find(|(existing, _)| *existing == key) {
            Some((_, members)) => members.push(position),
            None => buckets.push((key, vec![position])),
        }
    }

    let mut units = Vec::with_capacity(buckets.len());
    for (key, mut members) in buckets {
        members.sort_unstable_by(|a, b| facts[*a].task_index.cmp(&facts[*b].task_index));
        let ordered: Vec<&TaskFact> = members.iter().map(|&position| &facts[position]).collect();
        let status = merge_status(&ordered.iter().map(|f| f.status.clone()).collect::<Vec<_>>());
        let summary = merge_summary(
            &ordered
                .iter()
                .map(|f| f.summary.clone())
                .collect::<Vec<_>>(),
        );
        units.push(CompletionUnit {
            call_id: ordered.first().map_or(String::new(), |f| f.call_id.clone()),
            // Python's `_units_of` reports the call id as the unit's group key
            // (the internal `("g", call_id, group_label)` key's element 1), not
            // the group label itself.
            group: match &key {
                UnitKey::Group(call_id, _) => Some(call_id.clone()),
                _ => None,
            },
            status,
            summary,
            task_indexes: ordered.iter().map(|f| f.task_index).collect(),
        });
    }
    units
}

/// Outcome of one slot acquire/release operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotDecision {
    /// A new slot was admitted under capacity.
    Accepted,
    /// The slot was already active: a queued unit of the same call shares it (no new capacity).
    Shared,
    /// A new slot was requested at capacity: rejected, never queued.
    Rejected,
    /// An active slot was released.
    Released,
    /// A release was requested for a slot that was not active.
    Absent,
}

impl SlotDecision {
    pub fn as_str(self) -> &'static str {
        match self {
            SlotDecision::Accepted => "accepted",
            SlotDecision::Shared => "shared",
            SlotDecision::Rejected => "rejected",
            SlotDecision::Released => "released",
            SlotDecision::Absent => "absent",
        }
    }
}

/// Pure slot-capacity state. No record of delegation ids, clocks or processes — only the set
/// of active slot keys, so determinism is a sorted [`BTreeSet`].
#[derive(Debug, Clone)]
pub struct SlotAllocator {
    pub max_concurrent: usize,
    active: BTreeSet<String>,
}

impl SlotAllocator {
    pub fn new(max_concurrent: usize) -> Self {
        Self {
            max_concurrent,
            active: BTreeSet::new(),
        }
    }

    /// Admit a unit for `slot_key`. A slot already active is always shared (queue behind it);
    /// a new slot is admitted only under capacity.
    pub fn acquire(&mut self, slot_key: &str) -> SlotDecision {
        if self.active.contains(slot_key) {
            SlotDecision::Shared
        } else if self.active.len() < self.max_concurrent {
            self.active.insert(slot_key.to_string());
            SlotDecision::Accepted
        } else {
            SlotDecision::Rejected
        }
    }

    /// Release a slot. Returns whether it was active.
    pub fn release(&mut self, slot_key: &str) -> SlotDecision {
        if self.active.remove(slot_key) {
            SlotDecision::Released
        } else {
            SlotDecision::Absent
        }
    }

    /// Active slot keys, sorted (deterministic ordering).
    pub fn active_slots(&self) -> Vec<String> {
        self.active.iter().cloned().collect()
    }

    pub fn active_count(&self) -> usize {
        self.active.len()
    }
}

/// Serializable per-session heartbeat facts, all injected (no clock reads).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeartbeatState {
    /// Last tick instant in ms (the due reference).
    pub last_ms: i64,
    /// Total output produced so far (injected from the watched process).
    pub total_output: i64,
    /// Output total at the last tick (the delta baseline).
    pub total_at_last: i64,
    pub seq: i64,
    /// `"active"` or `"paused"` (any other value is treated as not active).
    pub status: String,
}

impl Default for HeartbeatState {
    fn default() -> Self {
        Self {
            last_ms: 0,
            total_output: 0,
            total_at_last: 0,
            seq: 0,
            status: "active".to_string(),
        }
    }
}

/// The result of one pure heartbeat tick: the next state, whether an event fired and the
/// sequence number after the tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeartbeatTick {
    pub state: HeartbeatState,
    pub fired: bool,
    pub seq: i64,
}

/// Pure heartbeat due/emit decision.
///
/// The interval is floored at [`HEARTBEAT_MIN_MS`]. A due, active tick re-anchors `last_ms`
/// even when it emits nothing; `seq` advances and `fired` is true only when there is new output
/// (a quiet tick is skipped). A paused/inactive state never fires or re-anchors.
pub fn heartbeat_tick(state: &HeartbeatState, now_ms: i64, interval_ms: i64) -> HeartbeatTick {
    let effective = interval_ms.max(HEARTBEAT_MIN_MS);
    if state.status != "active" || now_ms - state.last_ms < effective {
        return HeartbeatTick {
            state: state.clone(),
            fired: false,
            seq: state.seq,
        };
    }

    let fired = state.total_output > state.total_at_last;
    let next = HeartbeatState {
        last_ms: now_ms,
        total_output: state.total_output,
        total_at_last: state.total_output,
        seq: if fired { state.seq + 1 } else { state.seq },
        status: state.status.clone(),
    };
    let seq = next.seq;
    HeartbeatTick {
        state: next,
        fired,
        seq,
    }
}

/// One child in the stop fan-out: `detached` marks a background unit that survived dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopChild {
    pub id: String,
    pub detached: bool,
}

/// The decision produced by [`stop_fanout`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopFanout {
    pub stopped: Vec<String>,
    pub survived: Vec<String>,
    pub ended_background: bool,
}

/// Decide which children a stop reaches.
///
/// A turn stop (`explicit_stop=false`) reaches only attached children; detached background
/// units survive it on purpose. An explicit `/stop` (`explicit_stop=true`) ends every child,
/// including background units. Input order is preserved in both lists.
pub fn stop_fanout(children: &[StopChild], explicit_stop: bool) -> StopFanout {
    let mut outcome = StopFanout {
        stopped: Vec::new(),
        survived: Vec::new(),
        ended_background: false,
    };
    let mut any_detached = false;
    for child in children {
        if child.detached {
            any_detached = true;
        }
        if child.detached && !explicit_stop {
            outcome.survived.push(child.id.clone());
        } else {
            outcome.stopped.push(child.id.clone());
        }
    }
    outcome.ended_background = explicit_stop && any_detached;
    outcome
}
