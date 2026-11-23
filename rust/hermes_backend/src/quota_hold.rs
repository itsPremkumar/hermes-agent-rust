//! Pure cron **quota-hold** decisions over injected facts: park a recurring job past a closed
//! provider usage window instead of re-firing into it every cadence tick (#89376).
//!
//! Rust port of the decision core of `cron/quota_hold.py`, with the immediate pure helpers it
//! calls:
//!
//! * `quota_hold.plan_hold` — the eligibility / blocked / recovery / park tree ([`plan_hold`]).
//! * `quota_hold.hold_active` — an expired marker is inert ([`hold_eligible`]).
//! * `quota_hold.is_recovery_fire` — the off-lattice recovery fingerprint ([`is_recovery_fire`]).
//! * `quota_hold.clear_state` as reached from `cron.jobs.mark_job_run` (lines 2517-2520) and
//!   `cron.job_definition.merge_job_definition` — the release decision ([`release_verdict`]).
//! * `quota_hold.hold_seconds_from_failure` — the hint is read only from a rate-limited
//!   `AuthError` in the cause chain; Rust receives the extracted seconds as an injected fact.
//! * `cron.jobs._schedule_cadence_seconds` and `cron.jobs.compute_next_run` — cadence and the
//!   first legal occurrence after the window are injected facts. A pinned `timezone` owns the
//!   whole path (see `cron/AGENTS.md`): Python computes the slot in the job's zone, Rust consumes
//!   the recorded instant and never opens a tz DB.
//!
//! There is no clock, env, filesystem, network, DB, thread or send here. `hold_eligible` and
//! `release_verdict` are Rust-side names: Python has no functions with those names — they wrap
//! `hold_active` and the `clear_state` branches described above. Fixtures:
//! `migration/fixtures/quota_hold.json` (generator `gen_quota_hold_fixtures.py`).

/// Python `cron.quota_hold.HOLD_SLACK_SECONDS`: the hint was measured when the probe ran, so land
/// clearly past the boundary.
pub const HOLD_SLACK_SECONDS: i64 = 60;

/// The schedule kinds `quota_hold.plan_hold` will hold (Python's `kind in {"cron", "interval"}`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaScheduleKind {
    Cron,
    Interval,
    Other,
}

impl QuotaScheduleKind {
    /// Stable machine-readable kind ("other" covers one-shot and malformed schedules).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cron => "cron",
            Self::Interval => "interval",
            Self::Other => "other",
        }
    }
}

/// Every external fact one quota decision reads. Nothing is read from the environment.
///
/// Instants are epoch milliseconds: Python's whole-second ISO instants convert exactly. The
/// provider's `retry after <N>s` hint is injected as integral `hold_seconds` (Python stores a
/// float, but every recorded hint is a whole number of seconds).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuotaFacts<'a> {
    /// Injected instant the failed run is recorded at (Python `_hermes_now()`).
    pub now_ms: i64,
    /// Provider's remaining closed-window seconds (Python `hold_seconds_from_failure`).
    /// Zero means no hint: a run that reached the model clears the hold.
    pub hold_seconds: i64,
    /// Job schedule kind; only cron and interval are hold-eligible.
    pub kind: QuotaScheduleKind,
    /// `job["state"] == "paused"`.
    pub paused: bool,
    /// Natural `next_run_at` after the failed run's advance, or `None` when absent/unparseable.
    pub natural_next_ms: Option<i64>,
    /// `_schedule_cadence_seconds(schedule)`; `None`/`0` for unknown cadence.
    pub cadence_seconds: Option<i64>,
    /// `quota_hold_until` marker instant, or `None`.
    pub hold_until_ms: Option<i64>,
    /// `quota_hold_cron_expr` fingerprint stored with an off-lattice recovery fire.
    pub expr_fingerprint: Option<&'a str>,
    /// The current schedule's `expr` (compared to the fingerprint).
    pub expr: Option<&'a str>,
    /// `cron.extra_fire.queued`: a run-now waiting on its saved slot.
    pub extra_fire_queued: bool,
    /// Caller flag: a scheduled sparse cron may retry its consumed fire at the boundary; a manual
    /// run keeps the natural schedule.
    pub recover_consumed_fire: bool,
    /// Injected `compute_next_run(schedule, window_end, timezone=job pin)` — the first legal slot
    /// after the window. `None` makes `plan_hold` fall back to the window boundary.
    pub coalesced_next_ms: Option<i64>,
    /// `cron.jobs.is_terminal_job` (a terminal job is never re-parked).
    pub terminal: bool,
    /// The schedule or pinned zone changed since the marker was stamped (`merge_job_definition`).
    pub schedule_changed: bool,
}

/// The outcome vocabulary of the Python helpers this module ports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaVerdict {
    /// Kind not cron/interval or state paused: `clear_state`, no park.
    Ineligible,
    /// Natural occurrence is at/after the window and no recovery is due: `clear_state`, no park.
    NoHold,
    /// Coalesced cron occurrences inside the window to the first legal slot after it.
    Coalesced,
    /// One off-lattice recovery fire at the boundary, fingerprinted with the schedule expr.
    RecoveryFire,
    /// Parked at the window boundary (interval, queued run-now, or no legal slot computed).
    BoundaryPark,
    /// Marker cleared: a run reached the model, the schedule changed, no hint, or terminal.
    Released,
    /// Marker retained while the window is still open.
    HoldKept,
    /// No marker persisted.
    NoHoldMarker,
    /// Marker present but inert (`hold_active` is false because it is not in the future).
    Expired,
}

impl QuotaVerdict {
    /// Stable machine-readable verdict, matching the fixture vocabulary.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ineligible => "ineligible",
            Self::NoHold => "no_hold",
            Self::Coalesced => "coalesced",
            Self::RecoveryFire => "recovery_fire",
            Self::BoundaryPark => "boundary_park",
            Self::Released => "released",
            Self::HoldKept => "hold_kept",
            Self::NoHoldMarker => "no_hold_marker",
            Self::Expired => "expired",
        }
    }
}

/// A pure plan decision plus the instants it chose. No job is mutated; the caller would stamp
/// `quota_hold_until = parked_ms` and move `next_run_at` to the same instant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuotaDecision {
    pub verdict: QuotaVerdict,
    /// The parked `next_run_at` instant, or `None` when the hold was cleared.
    pub parked_ms: Option<i64>,
    /// `quota_hold._window_end(hold_seconds)` (now + hint + slack), always computed.
    pub window_end_ms: i64,
    /// Whether the schedule-expr fingerprint would be stamped (an off-lattice recovery fire).
    pub recovery: bool,
}

/// Python `quota_hold._window_end`: the hint plus slack, in absolute milliseconds.
pub fn window_end_ms(facts: &QuotaFacts<'_>) -> i64 {
    let whole_seconds = facts.hold_seconds.saturating_add(HOLD_SLACK_SECONDS);
    facts
        .now_ms
        .saturating_add(whole_seconds.saturating_mul(1000))
}

/// Port of `cron.quota_hold.hold_active`: true while the marker is strictly in the future.
/// An expired marker is inert, never a reason to skip a fire.
pub fn hold_eligible(facts: &QuotaFacts<'_>) -> bool {
    match facts.hold_until_ms {
        Some(until) => until > facts.now_ms,
        None => false,
    }
}

/// Port of `cron.quota_hold.is_recovery_fire(next_run = natural_next_ms)`: only the exact
/// off-lattice fire parked by `plan_hold` is exempt from schedule re-anchoring. A direct edit of
/// the schedule or zone breaks the fingerprint, so the edited job re-anchors without firing.
pub fn is_recovery_fire(facts: &QuotaFacts<'_>) -> bool {
    if facts.kind != QuotaScheduleKind::Cron
        || facts.hold_until_ms.is_none()
        || facts.hold_until_ms != facts.natural_next_ms
    {
        return false;
    }
    match (facts.expr_fingerprint, facts.expr) {
        (Some(fingerprint), Some(expr)) => fingerprint == expr,
        _ => false,
    }
}

/// Python `quota_hold._recovery_worthwhile`: one off-lattice fire, only for a sparse schedule.
/// A job already carrying the marker IS that recovery fire failing again, so it waits for the
/// natural schedule. The natural occurrence must be at least half a cadence past the boundary —
/// the same half-period rule as the catch-up grace — or the recovery would be a near-duplicate
/// (an hourly job whose hold ends at :58 would fire :58 and :00).
fn recovery_worthwhile(facts: &QuotaFacts<'_>, window_end: i64) -> bool {
    if facts.hold_until_ms.is_some() {
        return false;
    }
    match (facts.natural_next_ms, facts.cadence_seconds) {
        (Some(natural), Some(cadence)) if cadence > 0 => {
            // Python compares seconds-to-seconds (`_elapsed_seconds(...) >= cadence / 2`);
            // both sides here are in ms, so convert the cadence to milliseconds.
            let gap = natural.saturating_sub(window_end);
            gap >= 0 && gap.saturating_mul(2) >= cadence.saturating_mul(1000)
        }
        _ => false,
    }
}

/// Pure port of `cron.quota_hold.plan_hold`. Called under the jobs lock in Python after the
/// schedule's natural `next_run_at` was computed for a failed run; here every input is injected.
///
/// Gate order: hold eligibility (kind + state), window boundary, blocked-vs-recovery, then the
/// parked instant (first legal cron slot after the window, else the boundary). A queued run-now
/// is not an occurrence and waits at the boundary; the coalesced slot is a legal occurrence and
/// carries no recovery fingerprint.
pub fn plan_hold(facts: &QuotaFacts<'_>) -> QuotaDecision {
    let end = window_end_ms(facts);
    let eligible = !facts.paused
        && matches!(
            facts.kind,
            QuotaScheduleKind::Cron | QuotaScheduleKind::Interval
        );
    if !eligible {
        return QuotaDecision {
            verdict: QuotaVerdict::Ineligible,
            parked_ms: None,
            window_end_ms: end,
            recovery: false,
        };
    }

    let blocked = facts.natural_next_ms.is_none_or(|next| next < end);
    let recovery = facts.kind == QuotaScheduleKind::Cron
        && !blocked
        && facts.recover_consumed_fire
        && recovery_worthwhile(facts, end);
    if !blocked && !recovery {
        return QuotaDecision {
            verdict: QuotaVerdict::NoHold,
            parked_ms: None,
            window_end_ms: end,
            recovery: false,
        };
    }

    if recovery {
        return QuotaDecision {
            verdict: QuotaVerdict::RecoveryFire,
            parked_ms: Some(end),
            window_end_ms: end,
            recovery: true,
        };
    }
    if facts.kind == QuotaScheduleKind::Cron && blocked && !facts.extra_fire_queued {
        return QuotaDecision {
            verdict: QuotaVerdict::Coalesced,
            parked_ms: Some(facts.coalesced_next_ms.unwrap_or(end)),
            window_end_ms: end,
            recovery: false,
        };
    }
    QuotaDecision {
        verdict: QuotaVerdict::BoundaryPark,
        parked_ms: Some(end),
        window_end_ms: end,
        recovery: false,
    }
}

/// The release side of the hold, from `cron.jobs.mark_job_run`:
///
/// ```text
/// if not success and quota_hold_seconds and not is_terminal_job(job):
///     quota_hold.plan_hold(job, quota_hold_seconds, ...)
/// else:
///     quota_hold.clear_state(job)
/// ```
///
/// A run that reaches the model yields no rate-limited hint (`hold_seconds == 0`) and clears
/// the marker; so do terminal jobs and schedule/zone edits (`merge_job_definition` calls
/// `clear_state`). Otherwise the marker stays while the window is open and is merely inert once
/// it expires (`hold_active`).
pub fn release_verdict(facts: &QuotaFacts<'_>) -> QuotaVerdict {
    if facts.hold_until_ms.is_none() {
        return QuotaVerdict::NoHoldMarker;
    }
    if facts.schedule_changed || facts.terminal || facts.hold_seconds <= 0 {
        return QuotaVerdict::Released;
    }
    if hold_eligible(facts) {
        QuotaVerdict::HoldKept
    } else {
        QuotaVerdict::Expired
    }
}
