//! Pure credential rotation / seeding state machine (F3-Rotation).
//!
//! A side-effect-free port of the *decision* half of
//! `agent/credential_pool.py` and `agent/credential_pool_selection.py`:
//! selection strategies, exhaustion cooldowns, reclaim and seed precedence.
//! Every external fact (clock, failure facts, RNG seed, seeded rows) is a
//! caller-supplied value. There are no env/fs reads, no `SystemTime` calls, no
//! HTTP and no token material in this module. [`CredentialSink`] is the single
//! persistence seam: [`NoCredentialSink`] fails closed (nothing is ever
//! durably written) and [`ReplayCredentialSink`] records intents for replay.
//!
//! Out of scope by design (documented as PARTIAL in the migration report):
//! real auth.json/env reads and writes, token refresh HTTP, model-scoped
//! cooldowns, DEAD-manual pruning after 24h and token-change status clearing.
//! Fixture parity lives in `tests/rotation_parity.rs`.

#![forbid(unsafe_code)]

use std::cell::RefCell;

use serde_json::Value;

use crate::credentials::exhausted_ttl;

pub const STATUS_OK: &str = "ok";
pub const STATUS_EXHAUSTED: &str = "exhausted";
pub const STATUS_DEAD: &str = "dead";

/// OAuth reasons that make a credential permanently invalid (mirrors
/// `agent/credential_pool.py::_TERMINAL_AUTH_REASONS`).
const TERMINAL_AUTH_REASONS: &[&str] = &[
    "token_invalidated",
    "token_revoked",
    "invalid_token",
    "invalid_grant",
    "unauthorized_client",
    "refresh_token_reused",
];
/// Locally generated terminal reason when a rotated pair was never persisted.
pub const CREDENTIAL_PERSIST_FAILED_REASON: &str = "credential_persist_failed";

/// `credential_pool.py` row status taxonomy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ok,
    Exhausted,
    Dead,
}

impl Status {
    /// Parse a wire status; unknown values fall back to `Ok` (the Python
    /// default for a freshly seeded row).
    pub fn parse(value: Option<&str>) -> Self {
        match value.unwrap_or("").trim().to_lowercase().as_str() {
            STATUS_EXHAUSTED => Self::Exhausted,
            STATUS_DEAD => Self::Dead,
            _ => Self::Ok,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => STATUS_OK,
            Self::Exhausted => STATUS_EXHAUSTED,
            Self::Dead => STATUS_DEAD,
        }
    }

    /// DEAD never re-enters rotation; an EXHAUSTED row is available once its
    /// cooldown has elapsed (which is when Python's `clear_expired` lifts it).
    fn is_available(self, now_ms: i64, cooldown_until_ms: i64) -> bool {
        match self {
            Self::Dead => false,
            Self::Ok => true,
            Self::Exhausted => cooldown_until_ms == 0 || cooldown_until_ms <= now_ms,
        }
    }
}

/// One injected pool row. The seven leading fields are the documented
/// `PoolEntry` model; `request_count` is the injected counter that feeds
/// `least_used` (Python increments it on every pick, under every strategy).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolEntry {
    pub id: String,
    pub provider: String,
    pub auth_type: String,
    pub status: Status,
    pub priority: i64,
    /// Absolute epoch ms at which an EXHAUSTED row may be retried; `0` = none.
    pub cooldown_until_ms: i64,
    pub source: String,
    pub request_count: u64,
}

impl PoolEntry {
    /// Rebuild a row from injected facts. Missing/irrelevant fields default to
    /// a healthy, unranked row so fixtures can stay compact.
    pub fn from_facts(facts: &Value) -> Self {
        Self {
            id: facts["id"].as_str().unwrap_or("").to_string(),
            provider: facts["provider"].as_str().unwrap_or("").to_string(),
            auth_type: facts["auth_type"].as_str().unwrap_or("api_key").to_string(),
            status: Status::parse(facts["status"].as_str()),
            priority: facts["priority"].as_i64().unwrap_or(0),
            cooldown_until_ms: facts["cooldown_until_ms"].as_i64().unwrap_or(0),
            source: facts["source"].as_str().unwrap_or("").to_string(),
            request_count: facts["request_count"].as_u64().unwrap_or(0),
        }
    }
}

/// Selection strategy. `Random` carries its injected seed so selection stays
/// a pure function (no `rand`, no global RNG state).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strategy {
    FillFirst,
    RoundRobin,
    Random { seed: u64 },
    LeastUsed,
}

impl Strategy {
    /// Mirror `credential_pool.py::get_pool_strategy` with the config already
    /// resolved by the caller. `random` without a seed uses `0`.
    pub fn parse(value: Option<&str>) -> Self {
        match value.unwrap_or("").trim().to_lowercase().as_str() {
            "round_robin" => Self::RoundRobin,
            "random" => Self::Random { seed: 0 },
            "least_used" => Self::LeastUsed,
            _ => Self::FillFirst,
        }
    }

    pub fn random_with_seed(seed: u64) -> Self {
        Self::Random { seed }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::FillFirst => "fill_first",
            Self::RoundRobin => "round_robin",
            Self::Random { .. } => "random",
            Self::LeastUsed => "least_used",
        }
    }
}

/// One deterministic LCG step, used as the injected `random.choice` stand-in
/// (the Python fixtures patch `random.choice` with the identical formula).
fn seeded_choice(seed: u64, len: usize) -> usize {
    const A: u64 = 6_364_136_223_846_793_005;
    const C: u64 = 1_442_695_040_888_963_407;
    let state = seed.wrapping_mul(A).wrapping_add(C);
    ((state >> 33) as usize) % len
}

/// Pure selection: index of the row to serve, or `None` when nothing is
/// available. `provider` is kept for Python-shape parity — model/endpoint
/// scoped cooldowns are outside the pure port.
pub fn select_credential(
    entries: &[PoolEntry],
    provider: &str,
    strategy: &Strategy,
    now_ms: i64,
) -> Option<usize> {
    let _ = provider;
    let available: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| entry.status.is_available(now_ms, entry.cooldown_until_ms))
        .map(|(index, _)| index)
        .collect();
    let first = *available.first()?;
    match strategy {
        Strategy::FillFirst | Strategy::RoundRobin => Some(first),
        Strategy::LeastUsed => {
            let mut best = first;
            for &index in available.iter().skip(1) {
                // Strict `<` keeps the first row on ties, like Python `min`.
                if entries[index].request_count < entries[best].request_count {
                    best = index;
                }
            }
            Some(best)
        }
        Strategy::Random { seed } => available
            .get(seeded_choice(*seed, available.len()))
            .copied(),
    }
}

/// Pure `_record_pick`: bump the chosen row's `request_count` (under every
/// strategy) and, for `round_robin`, move it to the tail and renumber all
/// priorities from zero. Returns rows in their post-rotation order.
pub fn rotate_state(
    entries: &[PoolEntry],
    chosen: usize,
    strategy: &Strategy,
    count: bool,
) -> Vec<PoolEntry> {
    let mut picked = match entries.get(chosen) {
        Some(entry) => entry.clone(),
        None => return entries.to_vec(),
    };
    if count {
        picked.request_count = picked.request_count.saturating_add(1);
    }
    if *strategy == Strategy::RoundRobin && entries.len() > 1 {
        let mut rotated: Vec<PoolEntry> = entries
            .iter()
            .enumerate()
            .filter(|(index, _)| *index != chosen)
            .map(|(_, entry)| entry.clone())
            .collect();
        picked.priority = (entries.len() - 1) as i64;
        rotated.push(picked);
        for (index, entry) in rotated.iter_mut().enumerate() {
            entry.priority = index as i64;
        }
        rotated
    } else {
        let mut out = entries.to_vec();
        if let Some(slot) = out.get_mut(chosen) {
            *slot = picked;
        }
        out
    }
}

/// Injected failure facts for one exhaustion (no error-context normalization
/// or HTTP response is involved).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Failure {
    pub error_code: Option<i64>,
    pub reason: Option<String>,
    pub failure_reason: Option<String>,
    pub reset_at_ms: Option<i64>,
}

/// Pure `_mark_exhausted`: DEAD on terminal auth reasons (or when already
/// DEAD), otherwise EXHAUSTED with the Python cooldown (401=300s,
/// 429/default=3600s, sole=60s for transient failures, billing uncapped).
/// A provider-supplied `reset_at_ms` wins over the computed TTL.
pub fn mark_exhausted(entry: &PoolEntry, failure: &Failure, now_ms: i64, sole: bool) -> PoolEntry {
    let terminal = entry.status == Status::Dead
        || failure.reason.as_deref() == Some(CREDENTIAL_PERSIST_FAILED_REASON)
        || failure.error_code == Some(401)
            && failure
                .reason
                .as_deref()
                .is_some_and(|reason| TERMINAL_AUTH_REASONS.contains(&reason));
    let mut updated = entry.clone();
    if terminal {
        updated.status = Status::Dead;
        updated.cooldown_until_ms = 0;
        return updated;
    }
    updated.status = Status::Exhausted;
    updated.cooldown_until_ms = match failure.reset_at_ms {
        Some(reset_at_ms) => reset_at_ms,
        None => now_ms.saturating_add(
            exhausted_ttl(failure.error_code, sole, failure.failure_reason.as_deref())
                .saturating_mul(1000),
        ),
    };
    updated
}

/// Pure `reclaim`: lift elapsed cooldowns back to `ok` (Python's
/// `_MARK_OK` under `_available_entries(clear_expired=True)`). DEAD entries
/// never revive; a still-running cooldown is untouched.
pub fn reclaim(entries: &[PoolEntry], now_ms: i64) -> Vec<PoolEntry> {
    entries
        .iter()
        .map(|entry| {
            if entry.status == Status::Exhausted
                && (entry.cooldown_until_ms == 0 || entry.cooldown_until_ms <= now_ms)
            {
                let mut cleared = entry.clone();
                cleared.status = Status::Ok;
                cleared.cooldown_until_ms = 0;
                cleared
            } else {
                entry.clone()
            }
        })
        .collect()
}

/// Result of a seeding pass. `changed` reports whether any upsert added,
/// updated or de-duplicated a row; `per_upsert_changed` records that decision
/// for each injected env row in order.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SeedPlan {
    pub entries: Vec<PoolEntry>,
    pub changed: bool,
    pub active_sources: Vec<String>,
    pub per_upsert_changed: Vec<bool>,
}

/// Pure `_upsert_entry` precedence: auth.json rows are the durable base;
/// injected env rows upsert by `source`. On a collision the env row wins on
/// auth_type/status/cooldown/request_count while `id` and `priority` stay
/// stable (Python skips those keys). Duplicate sources collapse to the first
/// row, matching `load_pool`'s de-duplication. No file I/O.
pub fn plan_seeding(env_entries: &[PoolEntry], auth_json_entries: &[PoolEntry]) -> SeedPlan {
    let mut entries = auth_json_entries.to_vec();
    let mut changed = false;
    let mut active_sources: Vec<String> = Vec::new();
    let mut per_upsert_changed: Vec<bool> = Vec::new();

    for env in env_entries {
        let matches: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.source == env.source)
            .map(|(index, _)| index)
            .collect();
        let mut row_changed = false;
        match matches.first() {
            Some(&first) => {
                for &duplicate in matches.iter().skip(1).rev() {
                    entries.remove(duplicate);
                    row_changed = true;
                }
                let mut updated = match entries.get(first) {
                    Some(entry) => entry.clone(),
                    None => continue,
                };
                updated.auth_type = env.auth_type.clone();
                updated.status = env.status;
                updated.cooldown_until_ms = env.cooldown_until_ms;
                updated.request_count = env.request_count;
                if updated != entries[first] {
                    entries[first] = updated;
                    row_changed = true;
                }
            }
            None => {
                entries.push(env.clone());
                row_changed = true;
            }
        }
        if !active_sources.contains(&env.source) {
            active_sources.push(env.source.clone());
        }
        changed |= row_changed;
        per_upsert_changed.push(row_changed);
    }

    SeedPlan {
        entries,
        changed,
        active_sources,
        per_upsert_changed,
    }
}

/// Any caller-owned persistence intent. Kept as opaque JSON so the sink can
/// replay arbitrary recorded intents without knowing their shape.
pub type PersistenceIntent = Value;

/// The single persistence seam. `false` means the intent did not reach durable
/// storage and the caller must fail closed (no in-memory state change).
pub trait CredentialSink {
    fn persist(&self, intent: &PersistenceIntent) -> bool;
}

/// Fail-closed default: never writes, so no rotation can be made durable.
pub struct NoCredentialSink;

impl CredentialSink for NoCredentialSink {
    fn persist(&self, _intent: &PersistenceIntent) -> bool {
        false
    }
}

/// Records every accepted intent for replay/inspection. Once `ok` is false it
/// rejects writes just like [`NoCredentialSink`] while still recording the
/// attempt (useful for asserting fail-closed callers).
pub struct ReplayCredentialSink {
    intents: RefCell<Vec<PersistenceIntent>>,
    ok: bool,
}

impl ReplayCredentialSink {
    pub fn new() -> Self {
        Self {
            intents: RefCell::new(Vec::new()),
            ok: true,
        }
    }

    /// A sink that records intents but reports every write as failed.
    pub fn fail_closed() -> Self {
        Self {
            intents: RefCell::new(Vec::new()),
            ok: false,
        }
    }

    /// Snapshot of all intents observed so far, in order.
    pub fn recorded(&self) -> Vec<PersistenceIntent> {
        self.intents.borrow().clone()
    }
}

impl Default for ReplayCredentialSink {
    fn default() -> Self {
        Self::new()
    }
}

impl CredentialSink for ReplayCredentialSink {
    fn persist(&self, intent: &PersistenceIntent) -> bool {
        self.intents.borrow_mut().push(intent.clone());
        self.ok
    }
}

/// Gate a state change on its sink: `Some(entries)` only when the intent was
/// durably accepted, `None` when the sink failed closed. No real I/O.
pub fn commit(
    entries: &[PoolEntry],
    intent: &PersistenceIntent,
    sink: &dyn CredentialSink,
) -> Option<Vec<PoolEntry>> {
    if sink.persist(intent) {
        Some(entries.to_vec())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(id: &str, count: u64) -> PoolEntry {
        PoolEntry {
            id: id.to_string(),
            provider: "openai".to_string(),
            auth_type: "api_key".to_string(),
            status: Status::Ok,
            priority: 0,
            cooldown_until_ms: 0,
            source: id.to_string(),
            request_count: count,
        }
    }

    #[test]
    fn selection_skips_dead_cooled_down_and_picks_least_used() {
        let mut entries = vec![row("a", 5), row("b", 1)];
        entries[0].status = Status::Dead;
        assert_eq!(
            select_credential(&entries, "openai", &Strategy::FillFirst, 1),
            Some(1)
        );
        entries[1].status = Status::Exhausted;
        entries[1].cooldown_until_ms = 100;
        assert_eq!(
            select_credential(&entries, "openai", &Strategy::FillFirst, 1),
            None
        );
        entries[1].status = Status::Ok;
        assert_eq!(
            select_credential(&entries, "openai", &Strategy::LeastUsed, 1),
            Some(1)
        );
    }

    #[test]
    fn round_robin_moves_pick_to_tail() {
        let entries = vec![row("a", 0), row("b", 0), row("c", 0)];
        let rotated = rotate_state(&entries, 0, &Strategy::RoundRobin, true);
        assert_eq!(
            rotated.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(),
            vec!["b", "c", "a"]
        );
        assert_eq!(rotated[2].request_count, 1);
        assert_eq!(rotated.last().map(|e| e.priority), Some(2));
    }

    #[test]
    fn sink_fails_closed_by_default_and_replays_intents() {
        let intent = json!({"kind": "remove", "ids": ["a"]});
        let entries = vec![row("a", 0)];
        assert!(commit(&entries, &intent, &NoCredentialSink).is_none());
        let sink = ReplayCredentialSink::new();
        assert_eq!(commit(&entries, &intent, &sink), Some(entries.clone()));
        assert_eq!(sink.recorded(), vec![intent.clone()]);
        assert!(commit(&entries, &intent, &ReplayCredentialSink::fail_closed()).is_none());
    }
}
