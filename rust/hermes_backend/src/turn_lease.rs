//! F8 session turn-lease **pure decisions** over injected facts.
//!
//! The plan names `agent/turn_lease.py`, which does not exist in this tree. The real
//! sources of the session turn lease are:
//!
//! * [`lease_verdict`] — `persistence/sqlite/authority/coordination.py`:
//!   `try_acquire_turn_lease` / `refresh_turn_lease` / `release_turn_lease` and the
//!   `_claim_lease_row` single-transaction claim (`DELETE` stale, `INSERT OR IGNORE`,
//!   confirm owner). `agent/turn_facade_lease.py::admit_durable_turn_lease` decides
//!   whether the row must exist at all and fail-closes on an empty id/holder.
//! * [`is_lease_expired`] — the reclaim predicate passed to `_claim_lease_row`:
//!   `float(e) <= now or holder_process_is_dead(h)`. PID liveness is injected as
//!   `row_owner_dead` (the real `process_identity.py::holder_process_is_dead` reads the
//!   process table and the environment).
//! * [`lease_timeout_ms`] — the TTL floor `max(0.1, float(ttl_seconds))` stamped by
//!   both `try_acquire_turn_lease` and `refresh_turn_lease`; the facade constants
//!   (`LEASE_TTL_SECONDS`, `LEASE_WAIT_SECONDS`, `_REFRESH_WRITE_PATIENCE_S`,
//!   `_REFRESH_EXPIRY_MARGIN_S`) and `TURN_LEASE_SWEEP_GRACE_SECONDS` are mirrored below.
//!
//! This is a **decision core only**: no DB, clock, environment, filesystem, network,
//! threads or sends. Every external fact is supplied by the caller, which must bind the
//! owning profile scope before collecting it. The `Stale` verdict is the reclaim path,
//! not a second clock read: the caller decides when to actually delete the row.
//!
//! Fixtures: `migration/fixtures/turn_lease.json` (generator
//! `migration/gen_turn_lease_fixtures.py`).

/// The coordination verb whose verdict is requested. Mirrors the three turn-lease
/// methods of `CoordinationRepository` (`try_acquire_turn_lease`, `refresh_turn_lease`,
/// `release_turn_lease`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LeaseOperation {
    #[default]
    Acquire,
    Renew,
    Release,
}

impl LeaseOperation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Acquire => "acquire",
            Self::Renew => "renew",
            Self::Release => "release",
        }
    }
}

/// The decision for one lease operation: the outcome the real Python verb would produce
/// over the injected row facts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaseVerdict {
    /// No live owner: `INSERT OR IGNORE` writes our row and the owner read confirms it.
    Acquire,
    /// Holder-qualified `UPDATE` matched (`rowcount > 0`): the lease was renewed.
    Renew,
    /// Holder-qualified `DELETE` (idempotent) was issued.
    Release,
    /// The existing row is reclaimable (`expires_at <= now` or a provably dead holder).
    /// Acquisition proceeds only through this stale path.
    Stale,
    /// Fail closed: an empty id/holder, another live holder, or a fenced-out renewal.
    Conflict,
}

impl LeaseVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Acquire => "acquire",
            Self::Renew => "renew",
            Self::Release => "release",
            Self::Stale => "stale",
            Self::Conflict => "conflict",
        }
    }
}

/// `agent/turn_facade_lease.py::LEASE_TTL_SECONDS`.
pub const LEASE_TTL_SECONDS: f64 = 300.0;
/// `agent/turn_facade_lease.py::LEASE_WAIT_SECONDS`.
pub const LEASE_WAIT_SECONDS: f64 = 1800.0;
/// `agent/turn_facade_lease.py::_REFRESH_WRITE_PATIENCE_S`.
pub const REFRESH_WRITE_PATIENCE_S: f64 = 20.0;
/// `agent/turn_facade_lease.py::_REFRESH_EXPIRY_MARGIN_S`.
pub const REFRESH_EXPIRY_MARGIN_S: f64 = 2.0;
/// `persistence/authority/coordination.py::TURN_LEASE_SWEEP_GRACE_SECONDS`.
pub const TURN_LEASE_SWEEP_GRACE_SECONDS: f64 = 86_400.0;
/// The TTL floor in both `try_acquire_turn_lease` and `refresh_turn_lease`.
pub const TTL_FLOOR_S: f64 = 0.1;

/// The config input of [`lease_timeout_ms`] — the unclamped `ttl_seconds` a caller
/// would pass to `try_acquire_turn_lease` / `refresh_turn_lease`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LeaseConfigFacts {
    pub ttl_seconds: f64,
}

/// `max(0.1, float(ttl_seconds))`, in milliseconds. Python floors the TTL at 0.1 s so a
/// renewal always lands inside the row's lifetime; a non-positive or fractional TTL is
/// rounded to whole milliseconds after the clamp. No clock is read.
pub fn lease_timeout_ms(config: &LeaseConfigFacts) -> i64 {
    (config.ttl_seconds.max(TTL_FLOOR_S) * 1000.0) as i64
}

/// Every fact the pure lease decisions read. No field is derived from the environment,
/// a config file, a store, a clock or the process table.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LeaseFacts {
    /// The coordination verb being decided.
    pub operation: LeaseOperation,
    /// The `session_id` / resolved conversation key. Empty fails closed with no write.
    pub lease_id: String,
    /// The `holder` stamp. Empty fails closed with no write.
    pub owner: String,
    /// The row's committed `expires_at` in ms; `None` means no row exists.
    pub expiry_ms: Option<i64>,
    /// Injected `time.time()` in ms. Supplied by the caller; never read here.
    pub now_ms: i64,
    /// The row's stored holder, which may name a predecessor after a reclaim.
    pub row_owner: Option<String>,
    /// Injected `holder_process_is_dead(row_owner)` — PID-liveness proof from the caller.
    pub row_owner_dead: bool,
    /// Effective TTL in ms (`lease_timeout_ms`). Carried because a successful acquire or
    /// renew stamps a new expiry with it; the verdict itself does not write.
    pub config_timeout_ms: i64,
}

/// The reclaim predicate of `_claim_lease_row`: a row is stale when its expiry is at or
/// before `now`, or when its holder is provably dead. A missing row has nothing to
/// reclaim and is never stale.
pub fn is_lease_expired(facts: &LeaseFacts) -> bool {
    if let Some(expiry) = facts.expiry_ms {
        expiry <= facts.now_ms || facts.row_owner_dead
    } else {
        false
    }
}

/// The pure verdict of one coordination verb over the injected row facts.
///
/// Mirrors, in order: the `not session_id or not holder` fail-closed guard of all three
/// verbs; `_claim_lease_row`'s `stale` delete + `INSERT OR IGNORE` + owner confirmation;
/// `refresh_turn_lease`'s holder-qualified `UPDATE ... rowcount > 0`; and
/// `release_turn_lease`'s holder-qualified `DELETE` (a no-op with no row).
pub fn lease_verdict(facts: &LeaseFacts) -> LeaseVerdict {
    if facts.lease_id.is_empty() || facts.owner.is_empty() {
        return LeaseVerdict::Conflict;
    }
    match facts.operation {
        LeaseOperation::Acquire => match (facts.expiry_ms, facts.row_owner.as_deref()) {
            // No row: INSERT OR IGNORE writes ours; the owner read confirms it.
            (None, _) => LeaseVerdict::Acquire,
            // stale(row_holder, expires_at): delete the predecessor, insert ours.
            (Some(_), _) if is_lease_expired(facts) => LeaseVerdict::Stale,
            // A live row already naming us: INSERT OR IGNORE no-ops, owner == holder → True.
            (Some(_), Some(row_owner)) if row_owner == facts.owner.as_str() => {
                LeaseVerdict::Acquire
            }
            // Another live holder owns the row: the confirm read names someone else → False.
            _ => LeaseVerdict::Conflict,
        },
        LeaseOperation::Renew => {
            // The UPDATE is holder-qualified only: a holder may revive its own expired,
            // unclaimed row. A fenced-out successor's renewal matches no row.
            if facts.row_owner.as_deref() == Some(facts.owner.as_str()) {
                LeaseVerdict::Renew
            } else {
                LeaseVerdict::Conflict
            }
        }
        LeaseOperation::Release => LeaseVerdict::Release,
    }
}
