//! Pure cron timezone / DST helpers (no `chrono-tz`, no timezone database read).
//!
//! Rust port of the deterministic DST/fold handling in `cron/jobs.py`
//! (`compute_next_run`'s strictly-after fold guard, `_seconds_after`, and
//! `_classify_dispatch_lateness`). Every fact a calculation needs — the UTC
//! offsets on each side of a transition, the transition instant, the current
//! instant and the grace window — is **injected** by the caller; this module
//! never reads a tz database, the environment, a clock, or a config file.
//!
//! # Scope (deliberately narrower than a timezone library)
//!
//! There is no IANA database here. A named zone is only as correct as the
//! [`DstTransition`] facts the caller supplies. Offsets are whole seconds;
//! instants are epoch milliseconds. Fold handling follows PEP 495 as Python's
//! `zoneinfo` does: fold 0 is the earlier of two ambiguous instants and uses
//! the pre-transition offset for a nonexistent (spring-forward) wall time.
//!
//!   * [`local_to_utc_ms`] resolves a naive wall clock across one transition
//!     (fold/gap handling).
//!   * [`utc_to_local_ms`] is the pure inverse of attaching a fixed offset.
//!   * [`advance_past_dst`] applies `compute_next_run`'s fold guard: a slot
//!     scheduled in the first occurrence of a repeated fall-back hour is
//!     advanced to the second (post-transition) occurrence.
//!   * [`classify_misfire`] mirrors `_classify_dispatch_lateness`.
//!
//! Complex rules (South-Hemisphere zones, historical transitions, sub-minute
//! offsets, political changes) are out of scope: the caller must inject their
//! transitions as facts rather than have this module guess them.

/// On-time slack for a recurring dispatch (`jobs._LATE_DISPATCH_TOLERANCE_SECONDS`).
const LATE_TOLERANCE_MS: i64 = 300_000;

/// Convert a UTC offset in seconds to milliseconds, saturating on overflow.
fn offset_ms(offset_seconds: i32) -> i64 {
    i64::from(offset_seconds).saturating_mul(1000)
}

/// One UTC offset transition, supplied as an injected fact (never read from a tz database).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DstTransition {
    /// UTC instant in milliseconds at which the offset changes.
    pub at_utc_ms: i64,
    /// UTC offset in seconds in effect immediately BEFORE the transition.
    pub offset_before_seconds: i32,
    /// UTC offset in seconds in effect at and AFTER the transition.
    pub offset_after_seconds: i32,
}

/// A timezone offset resolved entirely from injected facts.
///
/// [`TzOffset::Fixed`] is a permanent offset (e.g. `UTC`, `+05:30`).
/// [`TzOffset::Named`] carries a label plus a base offset and an ordered list
/// of transitions supplied by the caller; it is pure data, not a database lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TzOffset {
    /// A zone with a single, permanent offset from UTC, in seconds.
    Fixed {
        /// The permanent UTC offset in seconds.
        offset_seconds: i32,
    },
    /// A named zone whose behaviour is defined only by the injected facts.
    Named {
        /// Diagnostic label; never used to look anything up.
        name: String,
        /// Offset in seconds before the first transition.
        base_offset_seconds: i32,
        /// Transitions in ascending `at_utc_ms` order.
        transitions: Vec<DstTransition>,
    },
}

impl TzOffset {
    /// A fixed-offset zone from an injected number of seconds.
    pub fn fixed(offset_seconds: i32) -> Self {
        Self::Fixed { offset_seconds }
    }

    /// A named zone defined only by injected base offset and transitions.
    pub fn named(
        name: impl Into<String>,
        base_offset_seconds: i32,
        transitions: Vec<DstTransition>,
    ) -> Self {
        Self::Named {
            name: name.into(),
            base_offset_seconds,
            transitions,
        }
    }

    /// The UTC offset in seconds at `utc_ms`, from injected facts only.
    pub fn offset_at_utc_ms(&self, utc_ms: i64) -> i32 {
        match self {
            Self::Fixed { offset_seconds } => *offset_seconds,
            Self::Named {
                base_offset_seconds,
                transitions,
                ..
            } => {
                let mut offset = *base_offset_seconds;
                for transition in transitions {
                    if transition.at_utc_ms <= utc_ms {
                        offset = transition.offset_after_seconds;
                    } else {
                        break;
                    }
                }
                offset
            }
        }
    }

    /// Convert a UTC instant in milliseconds to local wall-clock milliseconds.
    pub fn to_local_ms(&self, utc_ms: i64) -> i64 {
        utc_to_local_ms(utc_ms, self.offset_at_utc_ms(utc_ms))
    }

    /// Resolve a local wall-clock millisecond value to a UTC instant.
    ///
    /// Uses PEP 495 fold-0 semantics. Transitions whose wall clock window
    /// contains `local_wall_ms` are resolved by [`local_to_utc_ms`]; ordinary
    /// wall times use the offset inferred from a first UTC estimate.
    pub fn to_utc_ms(&self, local_wall_ms: i64) -> i64 {
        match self {
            Self::Fixed { offset_seconds } => {
                local_wall_ms.saturating_sub(offset_ms(*offset_seconds))
            }
            Self::Named {
                base_offset_seconds,
                transitions,
                ..
            } => {
                for transition in transitions {
                    let before_ms = offset_ms(transition.offset_before_seconds);
                    let after_ms = offset_ms(transition.offset_after_seconds);
                    if before_ms == after_ms {
                        continue;
                    }
                    let lower = transition.at_utc_ms.saturating_add(before_ms.min(after_ms));
                    let upper = transition.at_utc_ms.saturating_add(before_ms.max(after_ms));
                    if local_wall_ms >= lower && local_wall_ms < upper {
                        return local_to_utc_ms(
                            local_wall_ms,
                            transition.offset_before_seconds,
                            transition.offset_after_seconds,
                            transition.at_utc_ms,
                        );
                    }
                }
                // Outside every transition window: infer the effective offset from the
                // wall clock, then refine at the estimated UTC instant (two passes are
                // enough for the transition-free stretch of any injected zone).
                let mut effective = *base_offset_seconds;
                for _ in 0..2 {
                    let estimate = local_wall_ms.saturating_sub(offset_ms(effective));
                    effective = self.offset_at_utc_ms(estimate);
                }
                local_wall_ms.saturating_sub(offset_ms(effective))
            }
        }
    }

    /// Advance a scheduled instant past a fall-back transition (see [`advance_past_dst`]).
    pub fn advance_past_dst(&self, scheduled_ms: i64) -> i64 {
        match self {
            Self::Fixed { .. } => scheduled_ms,
            Self::Named { transitions, .. } => advance_past_dst(scheduled_ms, transitions),
        }
    }
}

/// Resolve a naive local wall-clock value to a UTC instant across a single
/// injected transition, following PEP 495 fold-0 semantics.
///
/// A candidate UTC instant is valid when the offset in effect at that instant
/// (`offset_before` before `transition_ms`, `offset_after` at/after it) is the
/// offset used to produce the candidate. Two valid candidates are an ambiguous
/// fall-back wall time — fold 0 is the earlier one, i.e. the larger offset.
/// No valid candidate is a nonexistent spring-forward wall time — fold 0 keeps
/// the pre-transition offset, matching Python's `.replace(tzinfo=zone, fold=0)`.
pub fn local_to_utc_ms(
    local_wall_ms: i64,
    offset_before_seconds: i32,
    offset_after_seconds: i32,
    transition_utc_ms: i64,
) -> i64 {
    let before_ms = offset_ms(offset_before_seconds);
    let after_ms = offset_ms(offset_after_seconds);
    let candidate_before = local_wall_ms.saturating_sub(before_ms);
    let candidate_after = local_wall_ms.saturating_sub(after_ms);
    let before_valid = candidate_before < transition_utc_ms;
    let after_valid = candidate_after >= transition_utc_ms;
    match (before_valid, after_valid) {
        (true, false) => candidate_before, // ordinary pre-transition wall time
        (false, true) => candidate_after,  // ordinary post-transition wall time
        (true, true) => candidate_before,  // fall-back fold: fold 0 = earlier = larger offset
        (false, false) => candidate_before, // spring gap: fold 0 = pre-transition offset
    }
}

/// Convert a UTC instant in milliseconds to local wall-clock milliseconds by
/// attaching a fixed offset in seconds. Pure: no zone or database lookup.
pub fn utc_to_local_ms(utc_ms: i64, offset_seconds: i32) -> i64 {
    utc_ms.saturating_add(offset_ms(offset_seconds))
}

/// Apply `compute_next_run`'s strictly-after fold guard to a scheduled instant.
///
/// In a fall-back (where `offset_after < offset_before`) the repeated wall hour
/// occurs twice. A fold-0 resolution of that hour lands in `[T - gap, T)` —
/// the FIRST occurrence, before the transition. Python's strictly-after guard
/// advances such a slot to the second (post-transition) occurrence, exactly
/// `gap` milliseconds later. Spring-forward gaps are left untouched: fold 0
/// already resolves them to the shifted, nonexistent-free wall time.
///
/// `transitions` are injected facts in any order; the first matching fall-back
/// window wins. A fixed-offset zone has no transitions and is never advanced.
pub fn advance_past_dst(scheduled_ms: i64, transitions: &[DstTransition]) -> i64 {
    let result = scheduled_ms;
    for transition in transitions {
        let before_ms = offset_ms(transition.offset_before_seconds);
        let after_ms = offset_ms(transition.offset_after_seconds);
        if after_ms >= before_ms {
            // Spring forward (or no change): no repeated hour to advance past.
            continue;
        }
        let gap = before_ms.saturating_sub(after_ms);
        let lower = transition.at_utc_ms.saturating_sub(gap);
        if result >= lower && result < transition.at_utc_ms {
            return result.saturating_add(gap);
        }
    }
    result
}

/// How late a dispatch is, mirroring `jobs._classify_dispatch_lateness`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MisfireClass {
    /// Within the ticker's slack — a normal fire.
    OnTime,
    /// Past the slack but inside the catch-up grace window.
    Late,
    /// Beyond the grace window — a misfire / catch-up candidate.
    Misfire,
}

impl MisfireClass {
    /// The Python verdict string (`on_time` / `late` / `catch_up`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OnTime => "on_time",
            Self::Late => "late",
            Self::Misfire => "catch_up",
        }
    }
}

/// Classify a scheduled instant against `now` and an already-resolved grace
/// window. Mirrors `cron.jobs._classify_dispatch_lateness` with a 300-second
/// on-time slack; `grace_ms` is the resolved window (`_compute_grace_seconds`,
/// floored at 120s), so this function does not re-derive it.
pub fn classify_misfire(scheduled_ms: i64, now_ms: i64, grace_ms: i64) -> MisfireClass {
    let lateness_ms = now_ms.saturating_sub(scheduled_ms);
    if lateness_ms > grace_ms {
        MisfireClass::Misfire
    } else if lateness_ms > LATE_TOLERANCE_MS {
        MisfireClass::Late
    } else {
        MisfireClass::OnTime
    }
}
