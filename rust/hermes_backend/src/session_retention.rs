//! F8 session-retention **pure decisions** over injected facts.
//!
//! The Python source of truth is the root-level `session_retention.py`. Its verbs
//! (`emit_session_deleted`, `after_sessions_removed`, `run_auto_archive`,
//! `run_auto_prune_and_vacuum`, `archive_sessions`, ...) are side-effectful: they
//! dispatch hooks, touch the filesystem and drive a store/VACUUM. This module ports
//! only their **pure decision cores**, at the exact source lines cited below. Every
//! clock reading, state-meta value, ratio and holder count is an injected fact — there
//! is no clock, env, fs, DB, lock, plugin dispatch or network read here.
//!
//! Ported decisions (line numbers refer to `session_retention.py`):
//!
//! * [`seconds_since`] — the real pure helper `_seconds_since` (lines 162-167): the
//!   age of a state-key stamp, `None` when unset or corrupt.
//! * [`normalize_deleted_ids`] / [`payload_primary`] — `emit_session_deleted`
//!   (lines 32, 43-45): dedupe/sort string ids, pick the payload's `session_id`.
//! * [`archive_criteria`] — `archive_sessions` (line 121): the `archived` tri-state
//!   collapses to a bool and lineage tips only.
//! * [`archive_throttle_elapsed`] — `run_auto_archive` (lines 133-140): the
//!   `last_auto_archive` interval gate.
//! * [`prune_verdict`] — `run_auto_prune_and_vacuum` (lines 182-190, 200-224,
//!   228-248): retention-bound validation, lock/interval gates, VACUUM due/condition
//!   and the holder/freelist branches. `AUTO_VACUUM_MIN_FREELIST_RATIO` (line 24) is
//!   injected as [`RetentionFacts::min_vacuum_freelist_ratio`].
//!
//! `prune_verdict`, `archive_criteria`, `normalize_deleted_ids` and the verdict enums
//! are Rust-side names for these decision cores; they are not Python symbols. Fixtures:
//! `migration/fixtures/session_retention.json` (generator
//! `migration/gen_session_retention_fixtures.py`).

/// Input element for [`normalize_deleted_ids`]. Python's `emit_session_deleted`
/// keeps only values passing `isinstance(sid, str) and sid`; every non-string
/// (`None`, an int, ...) is [`IdInput::Other`] and is dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdInput {
    /// A string candidate (possibly empty — empty strings are dropped).
    Text(String),
    /// Any non-string value; dropped by the Python `isinstance` guard.
    Other,
}

/// The result of the `archived` / `lineage_tips_only` rewrite in `archive_sessions`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveCriteria {
    /// `False` when Python's `criteria.archived is None`, else the injected value.
    pub archived: bool,
    /// Always `True` — a lineage is matched through its TIP only.
    pub lineage_tips_only: bool,
}

/// Why the VACUUM branch of `run_auto_prune_and_vacuum` did or did not run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VacuumDecision {
    /// No admin handle, VACUUM disabled, nothing pruned, or the interval had not passed.
    NotAttempted,
    /// Other processes hold the store/WAL; `usize` is the recorded holder count.
    Blocked(usize),
    /// Freelist ratio unknown (`None`) or above the threshold — VACUUM runs.
    Run,
    /// Ratio at or below the threshold — VACUUM is skipped.
    LowRatio,
}

impl VacuumDecision {
    /// The vocabulary recorded in the fixtures.
    pub fn tag(self) -> &'static str {
        match self {
            Self::NotAttempted => "not_attempted",
            Self::Blocked(_) => "blocked",
            Self::Run => "run",
            Self::LowRatio => "low_ratio",
        }
    }
}

/// The pure outcome of `run_auto_prune_and_vacuum`'s decision layer. Mirrors the
/// boolean fields of the Python result dict plus the VACUUM branch decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetentionVerdict {
    /// The pass bailed out before pruning (bad bound, busy lock, or hot interval).
    pub skipped: bool,
    /// `retention_days` was present and not negative.
    pub retention_valid: bool,
    /// The `last_auto_prune` interval had elapsed (or there was no prior run).
    pub throttle_elapsed: bool,
    /// The `last_vacuum` interval had elapsed (or there was no prior VACUUM).
    pub vacuum_due: bool,
    /// Which VACUUM branch was taken.
    pub vacuum: VacuumDecision,
}

impl RetentionVerdict {
    fn skipped(retention_valid: bool) -> Self {
        Self {
            skipped: true,
            retention_valid,
            throttle_elapsed: false,
            vacuum_due: false,
            vacuum: VacuumDecision::NotAttempted,
        }
    }
}

/// Every fact the retention decisions read. No field is derived from the environment,
/// a config file, a store, a clock, the filesystem or the process table.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RetentionFacts {
    /// `time.time()` supplied by the caller.
    pub now: f64,
    /// `sessions.retention_days`; `None` mirrors Python's `None`.
    pub retention_days: Option<f64>,
    /// A physical store admin handle exists (lock + VACUUM steps are enabled).
    pub has_admin: bool,
    /// `admin.try_acquire_auto_maintenance_lock()` returned a lock.
    pub lock_acquired: bool,
    /// Parsed `last_auto_prune` state key; `None` when unset or corrupt.
    pub last_auto_prune: Option<f64>,
    /// `min_interval_hours` for the auto-prune pass.
    pub min_interval_hours: f64,
    /// Parsed `last_vacuum` state key; `None` when unset or corrupt.
    pub last_vacuum: Option<f64>,
    /// `min_vacuum_interval_days`.
    pub min_vacuum_interval_days: f64,
    /// Whether VACUUM was requested by the caller.
    pub vacuum: bool,
    /// Rows freed by `prune_sessions` in this pass (`outcome.count`).
    pub pruned: i64,
    /// `admin.freelist_ratio()`; `None` when the admin has no ratio (Python treats
    /// `None` as "unknown — VACUUM").
    pub freelist_ratio: Option<f64>,
    /// `AUTO_VACUUM_MIN_FREELIST_RATIO`, injected from the caller's pinned constant.
    pub min_vacuum_freelist_ratio: f64,
    /// `len(admin.vacuum_blockers())`; 0 when there are none or no admin.
    pub vacuum_holders: usize,
}

/// `_seconds_since` (lines 162-167): age of a state-key stamp, `None` when the
/// stamp is unset or corrupt. The caller passes the parsed stamp (`None` covers
/// both Python's falsy-value guard and its `float()` `TypeError`/`ValueError`).
pub fn seconds_since(now: f64, raw: Option<f64>) -> Option<f64> {
    raw.map(|stamp| now - stamp)
}

/// `emit_session_deleted` line 32: keep non-empty strings, dedupe and sort.
pub fn normalize_deleted_ids(ids: &[IdInput]) -> Vec<String> {
    let mut out: Vec<String> = ids
        .iter()
        .filter_map(|value| match value {
            IdInput::Text(text) if !text.is_empty() => Some(text.clone()),
            _ => None,
        })
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// `emit_session_deleted` line 43: `primary if primary in ids else ids[0]`.
/// Returns `None` only for an empty id list (which the Python caller guards with
/// `if not ids: return` before this expression is reached).
pub fn payload_primary(ids: &[String], primary: Option<&str>) -> Option<String> {
    if ids.is_empty() {
        return None;
    }
    match primary {
        Some(candidate) if ids.iter().any(|id| id == candidate) => Some(candidate.to_string()),
        _ => Some(ids[0].clone()),
    }
}

/// `archive_sessions` line 121: `archived=False if criteria.archived is None else
/// criteria.archived, lineage_tips_only=True`.
pub fn archive_criteria(archived: Option<bool>) -> ArchiveCriteria {
    ArchiveCriteria {
        archived: archived.unwrap_or(false),
        lineage_tips_only: true,
    }
}

/// `run_auto_archive` lines 133-140: the pass is skipped when `last` is truthy and
/// `now - last < min_interval_hours * 3600`. Python parses `last` as
/// `float(meta or 0.0)` with corrupt values collapsing to `0.0`, so `last == 0.0`
/// here means "no prior run" and the gate is open.
pub fn archive_throttle_elapsed(last: f64, now: f64, min_interval_hours: f64) -> bool {
    last == 0.0 || (now - last) >= min_interval_hours * 3600.0
}

/// `run_auto_prune_and_vacuum` line 203: `since_prune is not None and since_prune <
/// min_interval_hours * 3600` means skipped, so the interval has elapsed when the
/// age is unknown or at least the threshold.
fn prune_throttle_elapsed(since_prune: Option<f64>, min_interval_hours: f64) -> bool {
    match since_prune {
        None => true,
        Some(age) => age >= min_interval_hours * 3600.0,
    }
}

/// `run_auto_prune_and_vacuum` lines 222-223: `since_vacuum is None or since_vacuum
/// >= min_vacuum_interval_days * 86400`.
fn is_vacuum_due(since_vacuum: Option<f64>, min_vacuum_interval_days: f64) -> bool {
    match since_vacuum {
        None => true,
        Some(age) => age >= min_vacuum_interval_days * 86400.0,
    }
}

/// The pure decision layer of `run_auto_prune_and_vacuum` (lines 182-248).
///
/// Order matters: a bad retention bound (182-190), a busy maintenance lock
/// (194-198) and a hot interval (201-204) each return early with `skipped=True`;
/// only a pass that survives all three computes the VACUUM decision (220-248).
/// No store, lock, file or clock is touched — the caller performs the chosen work.
pub fn prune_verdict(facts: &RetentionFacts) -> RetentionVerdict {
    // `if retention_days is None or retention_days < 0` — note `!(d < 0)` keeps
    // Python's NaN behaviour (NaN < 0 is False, so a NaN bound is not skipped).
    let retention_valid = match facts.retention_days {
        None => false,
        Some(days) => days.partial_cmp(&0.0) != Some(std::cmp::Ordering::Less),
    };
    if !retention_valid {
        return RetentionVerdict::skipped(false);
    }
    // Without an admin handle the lock step is skipped entirely (line 194).
    if facts.has_admin && !facts.lock_acquired {
        return RetentionVerdict::skipped(true);
    }
    let throttle_elapsed = prune_throttle_elapsed(
        seconds_since(facts.now, facts.last_auto_prune),
        facts.min_interval_hours,
    );
    if !throttle_elapsed {
        return RetentionVerdict::skipped(true);
    }
    let vacuum_due = is_vacuum_due(
        seconds_since(facts.now, facts.last_vacuum),
        facts.min_vacuum_interval_days,
    );
    let vacuum = if !facts.has_admin || !facts.vacuum || facts.pruned <= 0 || !vacuum_due {
        VacuumDecision::NotAttempted
    } else if facts.vacuum_holders > 0 {
        VacuumDecision::Blocked(facts.vacuum_holders)
    } else if match facts.freelist_ratio {
        None => true,
        Some(ratio) => ratio > facts.min_vacuum_freelist_ratio,
    } {
        VacuumDecision::Run
    } else {
        VacuumDecision::LowRatio
    };
    RetentionVerdict {
        skipped: false,
        retention_valid: true,
        throttle_elapsed: true,
        vacuum_due,
        vacuum,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seconds_since_handles_unset_and_corrupt_stamps() {
        assert_eq!(seconds_since(1000.0, None), None);
        assert_eq!(seconds_since(1000.0, Some(360.5)), Some(639.5));
        assert_eq!(seconds_since(100.0, Some(250.0)), Some(-150.0));
    }

    #[test]
    fn deleted_ids_are_filtered_deduped_and_sorted() {
        let ids = [
            IdInput::Text("b".into()),
            IdInput::Text("a".into()),
            IdInput::Other,
            IdInput::Text("".into()),
            IdInput::Text("a".into()),
        ];
        assert_eq!(
            normalize_deleted_ids(&ids),
            vec!["a".to_string(), "b".to_string()]
        );
        assert_eq!(
            payload_primary(&["a".into(), "b".into()], Some("b")),
            Some("b".into())
        );
        assert_eq!(
            payload_primary(&["a".into(), "b".into()], Some("z")),
            Some("a".into())
        );
    }

    #[test]
    fn prune_bounds_and_gates_short_circuit() {
        let none = RetentionFacts {
            now: 1_000_000.0,
            ..RetentionFacts::default()
        };
        assert_eq!(prune_verdict(&none), RetentionVerdict::skipped(false));

        let negative = RetentionFacts {
            retention_days: Some(-1.0),
            ..none.clone()
        };
        assert_eq!(prune_verdict(&negative), RetentionVerdict::skipped(false));

        let busy = RetentionFacts {
            retention_days: Some(30.0),
            has_admin: true,
            lock_acquired: false,
            ..none.clone()
        };
        assert_eq!(prune_verdict(&busy), RetentionVerdict::skipped(true));

        let hot = RetentionFacts {
            retention_days: Some(30.0),
            last_auto_prune: Some(1_000_000.0 - 100.0),
            min_interval_hours: 24.0,
            ..none
        };
        assert_eq!(prune_verdict(&hot), RetentionVerdict::skipped(true));
    }

    #[test]
    fn vacuum_branches_follow_holders_then_freelist() {
        let base = RetentionFacts {
            now: 1_000_000.0,
            retention_days: Some(30.0),
            has_admin: true,
            lock_acquired: true,
            vacuum: true,
            pruned: 3,
            min_vacuum_interval_days: 30.0,
            min_vacuum_freelist_ratio: 0.25,
            ..RetentionFacts::default()
        };
        let holders = RetentionFacts {
            vacuum_holders: 2,
            ..base.clone()
        };
        assert_eq!(prune_verdict(&holders).vacuum, VacuumDecision::Blocked(2));
        let unknown = RetentionFacts {
            freelist_ratio: None,
            ..base.clone()
        };
        assert_eq!(prune_verdict(&unknown).vacuum, VacuumDecision::Run);
        let high = RetentionFacts {
            freelist_ratio: Some(0.5),
            ..base.clone()
        };
        assert_eq!(prune_verdict(&high).vacuum, VacuumDecision::Run);
        let low = RetentionFacts {
            freelist_ratio: Some(0.1),
            ..base
        };
        assert_eq!(prune_verdict(&low).vacuum, VacuumDecision::LowRatio);
    }

    #[test]
    fn archive_gate_and_criteria_mirror_python() {
        assert!(!archive_throttle_elapsed(
            1_000_000.0 - 100.0,
            1_000_000.0,
            24.0
        ));
        assert!(archive_throttle_elapsed(0.0, 1_000_000.0, 24.0));
        assert!(archive_throttle_elapsed(
            1_000_000.0 - 86_400.0,
            1_000_000.0,
            24.0
        ));
        assert_eq!(
            archive_criteria(None),
            ArchiveCriteria {
                archived: false,
                lineage_tips_only: true,
            }
        );
        assert!(archive_criteria(Some(true)).archived);
    }
}
