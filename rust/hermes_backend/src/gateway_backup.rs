//! Pure decision core for BACKUP / RESTORE / PORTABILITY.
//!
//! This module ports only the **decision layers** of the real Python backup,
//! restore, integrity and portability paths. The Python sources of truth are:
//!
//! - `hermes_cli/backup_sqlite.py` and `persistence/sqlite/admin/_backup.py`:
//!   WAL-safe snapshot (`_safe_copy_db`), emergency preflight naming + prune,
//!   `verify_sqlite_integrity`, `restore_from` / `_restore_db_pages` guards;
//! - `persistence/sqlite/_schema_ddl.py` and
//!   `persistence/sqlite/admin/_recovery.py`: schema-version and
//!   `PRAGMA integrity_check` archive verification (`SCHEMA_VERSION`);
//! - `persistence/housekeeping/maintenance.py` and
//!   `persistence/sqlite/housekeeping/_portability.py`: import limits and
//!   skip-existing / retired-fence semantics;
//! - `persistence/sqlite/conversation/_store/retirement.py` and
//!   `persistence/authority/vocabulary.py`: the permanent import fence
//!   (`gateway.retired_session.v1.`) and the expiring sweep tombstone
//!   (`retired:<id>` with a 7-day retry horizon).
//!
//! The executable Rust ports `rust/hermes_persistence/src/{backup,portability,retention}.rs`
//! already own the fs/DB side effects; this module deliberately duplicates none
//! of them. Every clock reading, file size, header byte, schema version, lock
//! holder count and row count is an **injected fact** — there is no clock, env,
//! filesystem, database, lock, socket, thread or network read here. All outputs
//! are typed `Serialize` facts/verdicts and ordering is deterministic.
//!
//! Fixtures: `migration/fixtures/gateway_backup.json` (generator
//! `migration/gen_gateway_backup_fixtures.py`); replay
//! `rust/hermes_backend/tests/gateway_backup_parity.rs`; freshness guard
//! `migration/test_gateway_backup_parity.py`.

use serde::{Deserialize, Serialize};

/// `hermes_cli/backup_sqlite.py::_safe_copy_db` default busy deadline (seconds).
pub const DEFAULT_TIMEOUT_SECONDS: f64 = 10.0;
/// `_backup.py:DEFAULT_INTEGRITY_CHECK_MAX_BYTES = 2 << 30` (2 GiB). Above this,
/// `PRAGMA integrity_check` is replaced by the O(1) header + schema probe.
pub const DEFAULT_INTEGRITY_CHECK_MAX_BYTES: u64 = 2u64 << 30;
/// `_backup.py:268`: a file smaller than header + one page cannot be SQLite.
pub const SQLITE_MIN_BYTES: u64 = 100;
/// `_schema_ddl.py:SCHEMA_VERSION` (v33, data-only migration).
pub const DEFAULT_EXPECTED_SCHEMA_VERSION: i64 = 33;
/// `_backup.py:_ROLLBACK_MAX_RESTARTS`: bounded stepped-copy attempts.
pub const ROLLBACK_MAX_RESTARTS: usize = 20;
/// `_backup.py:_ROLLBACK_LOCK_HOLD_SECONDS`: whole-copy hold budget.
pub const ROLLBACK_LOCK_HOLD_SECONDS: f64 = 0.25;
/// `persistence/authority/vocabulary.py:RETRY_HORIZON_S = 7 * 86400`.
pub const RETRY_HORIZON_SECONDS: f64 = 7.0 * 86400.0;
/// `maintenance.py:IMPORT_MAX_SESSIONS`.
pub const IMPORT_MAX_SESSIONS: usize = 500;
/// `maintenance.py:IMPORT_MAX_MESSAGES_PER_SESSION`.
pub const IMPORT_MAX_MESSAGES_PER_SESSION: usize = 10_000;
/// `maintenance.py:IMPORT_MAX_TOTAL_MESSAGES`.
pub const IMPORT_MAX_TOTAL_MESSAGES: usize = 50_000;
/// `maintenance.py:IMPORT_MAX_SESSION_BYTES` (5 MiB).
pub const IMPORT_MAX_SESSION_BYTES: u64 = 5 * 1024 * 1024;
/// `maintenance.py:IMPORT_MAX_TOTAL_BYTES` (25 MiB).
pub const IMPORT_MAX_TOTAL_BYTES: u64 = 25 * 1024 * 1024;
/// Python preflight keeps the newest two after publishing (`sorted(...)[2:]`).
pub const PRUNE_KEEP_PYTHON: usize = 2;
/// `hermes_persistence/src/backup.rs::prune_snapshots` keeps the newest three.
pub const PRUNE_KEEP_PORT: usize = 3;
/// `retirement.py:RETIRED_PREFIX` — a permanent, non-expiring import fence.
pub const RETIRED_PREFIX: &str = "gateway.retired_session.v1.";

// --- BACKUP ELIGIBILITY ------------------------------------------------------

/// Injected facts for the `_safe_copy_db` / `preflight_backup` eligibility gate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BackupEligibilityFacts {
    /// `source.exists()` from `preflight_backup`.
    pub source_exists: bool,
    /// `time.monotonic() - busy_deadline` at the progress callback, seconds.
    pub busy_seconds: f64,
    /// The caller's `timeout_seconds` (Python default 10.0).
    pub timeout_seconds: f64,
    /// Header byte 18 == 2 (`_uses_wal`); WAL copies never block a writer.
    pub journal_wal: bool,
    /// Stepped rollback-journal attempts already restarted by a foreign write.
    pub rollback_restarts: usize,
    /// Hard ceiling on restarts (`_ROLLBACK_MAX_RESTARTS`).
    pub max_restarts: usize,
    /// `rate.total / rate.pages_per_second`, seconds (the whole-copy hold).
    pub expected_hold_seconds: f64,
    /// Budget for that hold (`_ROLLBACK_LOCK_HOLD_SECONDS`).
    pub lock_hold_seconds: f64,
}

/// Why a snapshot was refused. `None` means it may be taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupRefusal {
    None,
    NoSource,
    BusyDeadline,
    RollbackWriter,
    RollbackHold,
}

impl BackupRefusal {
    /// The stable vocabulary recorded in the fixtures.
    pub fn tag(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::NoSource => "no_source",
            Self::BusyDeadline => "busy_deadline",
            Self::RollbackWriter => "rollback_writer",
            Self::RollbackHold => "rollback_hold",
        }
    }
}

/// The pure outcome of the snapshot eligibility gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupVerdict {
    pub allowed: bool,
    pub reason: BackupRefusal,
}

/// `_safe_copy_db` + `preflight_backup`: fail closed when no consistent
/// snapshot can be made. Order: missing source, busy deadline, then (rollback
/// journal only) restart exhaustion and the whole-copy hold budget.
pub fn backup_eligibility(f: &BackupEligibilityFacts) -> BackupVerdict {
    let refuse = |reason| BackupVerdict {
        allowed: false,
        reason,
    };
    if !f.source_exists {
        return refuse(BackupRefusal::NoSource);
    }
    if f.busy_seconds >= f.timeout_seconds {
        return refuse(BackupRefusal::BusyDeadline);
    }
    if !f.journal_wal {
        if f.rollback_restarts >= f.max_restarts {
            return refuse(BackupRefusal::RollbackWriter);
        }
        if f.expected_hold_seconds > f.lock_hold_seconds {
            return refuse(BackupRefusal::RollbackHold);
        }
    }
    BackupVerdict {
        allowed: true,
        reason: BackupRefusal::None,
    }
}

/// The two deterministic names `preflight_backup` derives from one stamp.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotName {
    /// `state.db.pre-update-emergency-<stamp>-<pid>.bak` (published copy).
    pub backup: String,
    /// The same stem with `.partial` (staged before `os.replace`).
    pub staging: String,
}

/// `preflight_backup`'s pure naming rule. `stamp` and `pid` are injected so no
/// clock or process read happens here.
pub fn snapshot_name(db_name: &str, stamp: &str, pid: u32) -> SnapshotName {
    let stem = format!("{db_name}.pre-update-emergency-{stamp}-{pid}");
    SnapshotName {
        backup: format!("{stem}.bak"),
        staging: format!("{stem}.partial"),
    }
}

/// `preflight_backup`'s prune: `sorted(glob(prefix + "*.bak"), reverse=True)[keep:]`.
/// Names are chronological stamps, so descending sort is newest first; the
/// returned vector is exactly the files to delete, in that deterministic order.
pub fn prune_snapshots(names: &[String], keep: usize) -> Vec<String> {
    let mut ordered = names.to_vec();
    ordered.sort_unstable();
    ordered.reverse();
    ordered.into_iter().skip(keep).collect()
}

// --- INTEGRITY GATE ----------------------------------------------------------

/// Injected facts for `verify_sqlite_integrity`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IntegrityFacts {
    pub found: bool,
    pub stat_ok: bool,
    pub size_bytes: u64,
    pub check_header: bool,
    pub header_readable: bool,
    pub header_ok: bool,
    pub run_pragma: bool,
    /// `max_bytes`; `0` disables the oversize probe branch.
    pub max_bytes: u64,
    /// Rows of `PRAGMA integrity_check`, e.g. `["ok"]`.
    pub pragma_rows: Vec<String>,
    /// Result of the O(1) `schema_version` + `sqlite_master` probe.
    pub probe_ok: bool,
}

/// The exact branch of `verify_sqlite_integrity` that decided the verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrityGate {
    Missing,
    StatError,
    TooSmall,
    HeaderUnreadable,
    BadMagic,
    OversizeProbeOk,
    OversizeProbeFailed,
    PragmaOk,
    PragmaFailed,
    HeaderOnlyOk,
}

impl IntegrityGate {
    pub fn tag(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::StatError => "stat_error",
            Self::TooSmall => "too_small",
            Self::HeaderUnreadable => "header_unreadable",
            Self::BadMagic => "bad_magic",
            Self::OversizeProbeOk => "oversize_probe_ok",
            Self::OversizeProbeFailed => "oversize_probe_failed",
            Self::PragmaOk => "pragma_ok",
            Self::PragmaFailed => "pragma_failed",
            Self::HeaderOnlyOk => "header_only_ok",
        }
    }
}

/// Pure `{valid, gate, size}` result of `verify_sqlite_integrity`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntegrityVerdict {
    pub valid: bool,
    pub gate: IntegrityGate,
    pub size: u64,
}

/// `verify_sqlite_integrity` decision order: existence, stat, minimum size,
/// header magic, the oversize structural probe, then `PRAGMA integrity_check`.
pub fn integrity_verdict(f: &IntegrityFacts) -> IntegrityVerdict {
    let done = |valid, gate| IntegrityVerdict {
        valid,
        gate,
        size: f.size_bytes,
    };
    if !f.found {
        return done(false, IntegrityGate::Missing);
    }
    if !f.stat_ok {
        return done(false, IntegrityGate::StatError);
    }
    if f.size_bytes < SQLITE_MIN_BYTES {
        return done(false, IntegrityGate::TooSmall);
    }
    if f.check_header {
        if !f.header_readable {
            return done(false, IntegrityGate::HeaderUnreadable);
        }
        if !f.header_ok {
            return done(false, IntegrityGate::BadMagic);
        }
    }
    if f.max_bytes > 0 && f.size_bytes > f.max_bytes {
        return if f.probe_ok {
            done(true, IntegrityGate::OversizeProbeOk)
        } else {
            done(false, IntegrityGate::OversizeProbeFailed)
        };
    }
    if f.run_pragma {
        let ok = f.pragma_rows.len() == 1 && f.pragma_rows[0] == "ok";
        return if ok {
            done(true, IntegrityGate::PragmaOk)
        } else {
            done(false, IntegrityGate::PragmaFailed)
        };
    }
    done(true, IntegrityGate::HeaderOnlyOk)
}

// --- RESTORE PRECONDITIONS ---------------------------------------------------

/// Injected facts for the `restore_from` / `_restore_db_pages` gates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RestoreFacts {
    /// `self._require_writable("restore_from")` succeeded.
    pub writable: bool,
    /// `verify_sqlite_integrity(src)["valid"]`.
    pub integrity_valid: bool,
    /// `PRAGMA quick_check == [("ok",)]` on the staged snapshot.
    pub quick_check_ok: bool,
    /// `SELECT version FROM schema_version` on the archive.
    pub schema_version: Option<i64>,
    /// `SCHEMA_VERSION` the running build expects.
    pub expected_schema_version: i64,
    /// `exclusive_maintenance(...)` raised `OwnershipConflict`.
    pub ownership_conflict: bool,
    /// A foreign PID or in-process tracked connection still holds the DB/WAL.
    pub concurrent_writer: bool,
    /// `_restore_epoch_source` only applies when the destination is `state.db`.
    pub is_state_db: bool,
    /// `_restore_destination_epoch(dst)` could be read.
    pub epoch_readable: bool,
}

/// A fail-closed restore refusal. `None` means the restore may proceed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestoreRefusal {
    None,
    NotWritable,
    IntegrityFailed,
    QuickCheckFailed,
    VersionIncompatible,
    OwnershipConflict,
    ConcurrentWriter,
    EpochUnreadable,
}

impl RestoreRefusal {
    pub fn tag(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::NotWritable => "not_writable",
            Self::IntegrityFailed => "integrity_failed",
            Self::QuickCheckFailed => "quick_check_failed",
            Self::VersionIncompatible => "version_incompatible",
            Self::OwnershipConflict => "ownership_conflict",
            Self::ConcurrentWriter => "concurrent_writer",
            Self::EpochUnreadable => "epoch_unreadable",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreVerdict {
    pub allowed: bool,
    pub reason: RestoreRefusal,
}

/// The union of the real in-place restore guards, in fail-closed order.
pub fn restore_verdict(f: &RestoreFacts) -> RestoreVerdict {
    let refuse = |reason| RestoreVerdict {
        allowed: false,
        reason,
    };
    if !f.writable {
        return refuse(RestoreRefusal::NotWritable);
    }
    if !f.integrity_valid {
        return refuse(RestoreRefusal::IntegrityFailed);
    }
    if !f.quick_check_ok {
        return refuse(RestoreRefusal::QuickCheckFailed);
    }
    if f.schema_version != Some(f.expected_schema_version) {
        return refuse(RestoreRefusal::VersionIncompatible);
    }
    if f.ownership_conflict {
        return refuse(RestoreRefusal::OwnershipConflict);
    }
    // A live holder makes the unlink+move fallback the split-brain corruption
    // class: fail closed rather than replace the inode under it.
    if f.concurrent_writer {
        return refuse(RestoreRefusal::ConcurrentWriter);
    }
    if f.is_state_db && !f.epoch_readable {
        return refuse(RestoreRefusal::EpochUnreadable);
    }
    RestoreVerdict {
        allowed: true,
        reason: RestoreRefusal::None,
    }
}

// --- IMPORT LIMITS / SKIP-EXISTING -------------------------------------------

/// Injected facts for the whole-payload `import_sessions` decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportFacts {
    pub sessions: usize,
    /// One entry per payload session (`len(messages)`).
    pub message_counts: Vec<u64>,
    /// One entry per payload session (bytes of `json.dumps` minus `timings`).
    pub session_bytes: Vec<u64>,
    pub total_bytes: u64,
    pub total_messages: u64,
    /// Number of duplicate ids seen by `_validate_import_payload`.
    pub duplicate_ids: usize,
    /// Number of ids carrying the permanent retired fence.
    pub retired_ids: usize,
    /// Number of ids already present in the store (skipped, not inserted).
    pub existing_ids: usize,
    /// Parent edges dropped by `_attach_import_parents`' cycle guard.
    pub detached: usize,
}

/// One `ImportResult.errors` entry, as a stable tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportError {
    TooManySessions,
    TooManyMessagesPerSession,
    SessionTooLarge,
    TotalTooLarge,
    TooManyTotalMessages,
    DuplicateId,
    RetiredFence,
}

impl ImportError {
    pub fn tag(self) -> &'static str {
        match self {
            Self::TooManySessions => "too_many_sessions",
            Self::TooManyMessagesPerSession => "too_many_messages_per_session",
            Self::SessionTooLarge => "session_too_large",
            Self::TotalTooLarge => "total_too_large",
            Self::TooManyTotalMessages => "too_many_total_messages",
            Self::DuplicateId => "duplicate_id",
            Self::RetiredFence => "retired_fence",
        }
    }
}

/// Pure `ImportResult` shape. A refusal writes nothing (`imported == skipped == 0`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportVerdict {
    pub ok: bool,
    pub imported: usize,
    pub skipped: usize,
    pub detached: usize,
    pub errors: Vec<ImportError>,
}

/// `_validate_import_payload` + `import_sessions`: validate first, then the
/// retired fence, then skip-existing ids. Errors are emitted in a fixed order.
pub fn import_verdict(f: &ImportFacts) -> ImportVerdict {
    let mut errors: Vec<ImportError> = Vec::new();
    if f.sessions > IMPORT_MAX_SESSIONS {
        errors.push(ImportError::TooManySessions);
    }
    if f.message_counts
        .iter()
        .any(|&n| n > IMPORT_MAX_MESSAGES_PER_SESSION as u64)
    {
        errors.push(ImportError::TooManyMessagesPerSession);
    }
    if f.session_bytes
        .iter()
        .any(|&n| n > IMPORT_MAX_SESSION_BYTES)
    {
        errors.push(ImportError::SessionTooLarge);
    }
    if f.total_bytes > IMPORT_MAX_TOTAL_BYTES {
        errors.push(ImportError::TotalTooLarge);
    }
    if f.total_messages > IMPORT_MAX_TOTAL_MESSAGES as u64 {
        errors.push(ImportError::TooManyTotalMessages);
    }
    if f.duplicate_ids > 0 {
        errors.push(ImportError::DuplicateId);
    }
    if f.retired_ids > 0 {
        errors.push(ImportError::RetiredFence);
    }
    if !errors.is_empty() {
        return ImportVerdict {
            ok: false,
            imported: 0,
            skipped: 0,
            detached: 0,
            errors,
        };
    }
    let skipped = f.existing_ids.min(f.sessions);
    ImportVerdict {
        ok: true,
        imported: f.sessions - skipped,
        skipped,
        detached: f.detached,
        errors,
    }
}

// --- RETENTION / TOMBSTONE GUARDS -------------------------------------------

/// Injected facts for the two tombstone kinds: the permanent import fence and
/// the expiring sweep marker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TombstoneFacts {
    /// `retired_in`: a `gateway.retired_session.v1.<id>` marker exists.
    pub import_fence_present: bool,
    /// A `retired:<id>` sweep marker exists.
    pub sweep_marker_present: bool,
    /// The sweep marker's `expires` flag.
    pub expires: bool,
    /// The sweep marker's `retired_at`.
    pub retired_at: f64,
    pub now: f64,
    /// `RETRY_HORIZON_S` (7 days).
    pub retry_horizon_seconds: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TombstoneVerdict {
    /// `prune_retired_tombstones` reclaims this marker.
    pub reclaim: bool,
    /// `import_sessions` refuses this id ("a deleted session is not restored").
    pub import_fenced: bool,
}

/// The permanent fence never expires; only an expiring sweep tombstone past the
/// retry horizon is reclaimed.
pub fn tombstone_verdict(f: &TombstoneFacts) -> TombstoneVerdict {
    TombstoneVerdict {
        reclaim: f.sweep_marker_present
            && f.expires
            && (f.now - f.retired_at) > f.retry_horizon_seconds,
        import_fenced: f.import_fence_present,
    }
}

// --- ARCHIVE ADMISSION (FAIL-CLOSED) ----------------------------------------

/// Injected facts for admitting an unreadable/legacy archive.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArchiveFacts {
    /// The archive could be opened and statted.
    pub readable: bool,
    /// Header magic matched `SQLite format 3\0`.
    pub header_ok: bool,
    /// `PRAGMA integrity_check` returned exactly `["ok"]`.
    pub integrity_valid: bool,
    /// `SELECT version FROM schema_version LIMIT 1`.
    pub schema_version: Option<i64>,
    pub expected_schema_version: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveRefusal {
    None,
    Unreadable,
    BadMagic,
    IntegrityFailed,
    VersionIncompatible,
}

impl ArchiveRefusal {
    pub fn tag(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Unreadable => "unreadable",
            Self::BadMagic => "bad_magic",
            Self::IntegrityFailed => "integrity_failed",
            Self::VersionIncompatible => "version_incompatible",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveVerdict {
    pub admitted: bool,
    pub refusal: ArchiveRefusal,
}

/// `_verify_structure` + `verify_sqlite_integrity`: a version-incompatible or
/// unreadable archive is refused outright, never partially restored.
pub fn archive_verdict(f: &ArchiveFacts) -> ArchiveVerdict {
    let refuse = |refusal| ArchiveVerdict {
        admitted: false,
        refusal,
    };
    if !f.readable {
        return refuse(ArchiveRefusal::Unreadable);
    }
    if !f.header_ok {
        return refuse(ArchiveRefusal::BadMagic);
    }
    if !f.integrity_valid {
        return refuse(ArchiveRefusal::IntegrityFailed);
    }
    if f.schema_version != Some(f.expected_schema_version) {
        return refuse(ArchiveRefusal::VersionIncompatible);
    }
    ArchiveVerdict {
        admitted: true,
        refusal: ArchiveRefusal::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eligible() -> BackupEligibilityFacts {
        BackupEligibilityFacts {
            source_exists: true,
            busy_seconds: 0.0,
            timeout_seconds: DEFAULT_TIMEOUT_SECONDS,
            journal_wal: true,
            rollback_restarts: 0,
            max_restarts: ROLLBACK_MAX_RESTARTS,
            expected_hold_seconds: 0.0,
            lock_hold_seconds: ROLLBACK_LOCK_HOLD_SECONDS,
        }
    }

    #[test]
    fn backup_fails_closed_on_source_busy_and_rollback_writer() {
        assert!(backup_eligibility(&eligible()).allowed);
        let mut no_source = eligible();
        no_source.source_exists = false;
        assert_eq!(
            backup_eligibility(&no_source).reason,
            BackupRefusal::NoSource
        );
        let mut busy = eligible();
        busy.busy_seconds = DEFAULT_TIMEOUT_SECONDS;
        assert_eq!(
            backup_eligibility(&busy).reason,
            BackupRefusal::BusyDeadline
        );
        let mut writer = eligible();
        writer.journal_wal = false;
        writer.rollback_restarts = ROLLBACK_MAX_RESTARTS;
        assert_eq!(
            backup_eligibility(&writer).reason,
            BackupRefusal::RollbackWriter
        );
        let mut hold = eligible();
        hold.journal_wal = false;
        hold.expected_hold_seconds = ROLLBACK_LOCK_HOLD_SECONDS + 0.01;
        assert_eq!(
            backup_eligibility(&hold).reason,
            BackupRefusal::RollbackHold
        );
    }

    #[test]
    fn snapshot_names_and_prune_are_deterministic() {
        let name = snapshot_name("state.db", "2026-01-01T00-00-00-000000Z", 42);
        assert_eq!(
            name.backup,
            "state.db.pre-update-emergency-2026-01-01T00-00-00-000000Z-42.bak"
        );
        assert!(name.staging.ends_with(".partial"));
        let names = vec![
            "b.bak".to_string(),
            "a.bak".to_string(),
            "c.bak".to_string(),
            "d.bak".to_string(),
        ];
        assert_eq!(
            prune_snapshots(&names, PRUNE_KEEP_PYTHON),
            vec!["b.bak".to_string(), "a.bak".to_string()]
        );
        assert_eq!(
            prune_snapshots(&names, PRUNE_KEEP_PORT),
            vec!["a.bak".to_string()]
        );
    }

    #[test]
    fn integrity_branches_are_ordered_and_bounded() {
        let base = IntegrityFacts {
            found: true,
            stat_ok: true,
            size_bytes: 4096,
            check_header: true,
            header_readable: true,
            header_ok: true,
            run_pragma: true,
            max_bytes: DEFAULT_INTEGRITY_CHECK_MAX_BYTES,
            pragma_rows: vec!["ok".to_string()],
            probe_ok: true,
        };
        assert!(integrity_verdict(&base).valid);
        let mut small = base.clone();
        small.size_bytes = SQLITE_MIN_BYTES - 1;
        assert_eq!(integrity_verdict(&small).gate, IntegrityGate::TooSmall);
        let mut huge = base.clone();
        huge.size_bytes = DEFAULT_INTEGRITY_CHECK_MAX_BYTES + 1;
        assert_eq!(
            integrity_verdict(&huge).gate,
            IntegrityGate::OversizeProbeOk
        );
        let mut broken = base;
        broken.pragma_rows = vec!["row 1: missing btree".to_string()];
        assert!(!integrity_verdict(&broken).valid);
    }

    #[test]
    fn restore_refuses_a_live_writer_and_a_stale_schema() {
        let ok = RestoreFacts {
            writable: true,
            integrity_valid: true,
            quick_check_ok: true,
            schema_version: Some(DEFAULT_EXPECTED_SCHEMA_VERSION),
            expected_schema_version: DEFAULT_EXPECTED_SCHEMA_VERSION,
            ownership_conflict: false,
            concurrent_writer: false,
            is_state_db: true,
            epoch_readable: true,
        };
        assert!(restore_verdict(&ok).allowed);
        let mut writer = ok.clone();
        writer.concurrent_writer = true;
        assert_eq!(
            restore_verdict(&writer).reason,
            RestoreRefusal::ConcurrentWriter
        );
        let mut stale = ok;
        stale.schema_version = Some(DEFAULT_EXPECTED_SCHEMA_VERSION - 1);
        assert_eq!(
            restore_verdict(&stale).reason,
            RestoreRefusal::VersionIncompatible
        );
    }

    #[test]
    fn import_skips_existing_and_fences_deleted_ids() {
        let facts = ImportFacts {
            sessions: 3,
            message_counts: vec![1, 2, 3],
            session_bytes: vec![10, 20, 30],
            total_bytes: 60,
            total_messages: 6,
            duplicate_ids: 0,
            retired_ids: 0,
            existing_ids: 1,
            detached: 1,
        };
        let verdict = import_verdict(&facts);
        assert!(verdict.ok);
        assert_eq!(
            (verdict.imported, verdict.skipped, verdict.detached),
            (2, 1, 1)
        );
        let mut fenced = facts;
        fenced.retired_ids = 1;
        let verdict = import_verdict(&fenced);
        assert!(!verdict.ok);
        assert_eq!(verdict.errors, vec![ImportError::RetiredFence]);
        assert_eq!((verdict.imported, verdict.skipped), (0, 0));
    }

    #[test]
    fn tombstones_and_archive_admission_fail_closed() {
        let fresh = TombstoneFacts {
            import_fence_present: false,
            sweep_marker_present: true,
            expires: true,
            retired_at: 1_000.0,
            now: 1_000.0 + RETRY_HORIZON_SECONDS / 2.0,
            retry_horizon_seconds: RETRY_HORIZON_SECONDS,
        };
        assert!(!tombstone_verdict(&fresh).reclaim);
        let mut old = fresh;
        old.now = old.retired_at + RETRY_HORIZON_SECONDS + 1.0;
        assert!(tombstone_verdict(&old).reclaim);
        old.import_fence_present = true;
        assert!(tombstone_verdict(&old).import_fenced);

        let good = ArchiveFacts {
            readable: true,
            header_ok: true,
            integrity_valid: true,
            schema_version: Some(DEFAULT_EXPECTED_SCHEMA_VERSION),
            expected_schema_version: DEFAULT_EXPECTED_SCHEMA_VERSION,
        };
        assert!(archive_verdict(&good).admitted);
        let mut stale = good;
        stale.schema_version = None;
        assert_eq!(
            archive_verdict(&stale).refusal,
            ArchiveRefusal::VersionIncompatible
        );
    }
}
