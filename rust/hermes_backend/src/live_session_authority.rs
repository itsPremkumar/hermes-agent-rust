//! Live, crash-safe session authority for the Rust gateway.
//!
//! This module is the **durable I/O shell** around the pure decision cores in
//! [`crate::gateway_state`] and [`crate::gateway_state_writes`]. The migration plan flags the
//! gateway's reconnect/revision fences as dishonest because the live session registry is a JSON
//! file, not `state.db`: a generation or revision reported there survives no restart and fences
//! nothing. Here each fence is backed by a dedicated SQLite file whose path is injected by the
//! host, exactly like [`crate::live_delivery_ledger`]. There is no environment read, no
//! `get_hermes_home()` derivation and no hidden wall-clock read.
//!
//! Guarantees:
//!
//! * **Monotonic generation** — [`SessionAuthority::activate`] bumps the stored generation once
//!   through `gateway_state_writes::epoch_decision`, resets the revision and marks the row active.
//!   A foreign profile or an inactive row is refused before any write.
//! * **Fail-closed revision** — [`SessionAuthority::bump_revision`] and
//!   [`SessionAuthority::settle_next`] fence on the presented generation (the core's
//!   `settle_decision`) and advance the revision by exactly one through a guarded `UPDATE` under
//!   `BEGIN IMMEDIATE`. A stale generation or a mismatched revision changes nothing. There is no
//!   blind increment path.
//! * **Typed reconnect verdict** — [`SessionAuthority::check`] answers admitted / stale / unknown
//!   / foreign without writing. A reconnect is admitted only when both generation and revision
//!   match the durable row.
//! * **Fail-closed vocabulary** — corrupt store, unknown id, foreign profile, inactive row, stale
//!   fence and clock skew are the only errors. Messages are static: neither store text, SQL nor
//!   any session fact is echoed.
//! * **Crash recovery** — every decision is re-derived from the row on each call, so a process
//!   that died mid-write leaves a row whose next call either commits the guarded update or refuses
//!   it. Reopening the same path restores the exact generation/revision/sequence.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};

use serde::Deserialize;
use thiserror::Error;

use crate::gateway_state::{SessionStateFacts, create_decision};
use crate::gateway_state_writes::{StateWriteFacts, epoch_decision, settle_decision};

/// Tolerance for a backwards injected clock. A step back beyond this is a caller's bug or a
/// skewed clock source and every operation refuses.
const CLOCK_SKEW_TOLERANCE_MS: i64 = 5_000;
/// The private table name. It is deliberately distinct from the Python `sessions` table so an
/// injected path that happens to be a copy of `state.db` is never mutated in place.
const TABLE: &str = "live_session_authority";
const CREATE_SCHEMA: &str = "\
CREATE TABLE IF NOT EXISTS live_session_authority (
    session_id TEXT PRIMARY KEY,
    profile TEXT NOT NULL,
    generation INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    active INTEGER NOT NULL,
    sequence INTEGER NOT NULL,
    activated_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
";
const COLUMNS: &str = "session_id, profile, generation, revision, active, sequence, \
                       activated_at_ms, updated_at_ms";

// --------------------------------------------------------------------------- //
// Closed error vocabulary
// --------------------------------------------------------------------------- //

/// Every refusal this authority can return. Messages are static: neither the store's error text,
/// the SQL, nor any session fact can escape.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SessionAuthorityError {
    #[error("session authority store is corrupt or unreadable")]
    CorruptStore,
    #[error("session authority store rejected the operation")]
    StoreRejected,
    #[error("session is unknown to this authority")]
    UnknownSession,
    #[error("session belongs to a different profile")]
    ForeignProfile,
    #[error("session is not active")]
    InactiveSession,
    #[error("session generation is stale")]
    StaleGeneration,
    #[error("session revision is stale")]
    StaleRevision,
    #[error("session authority clock moved backwards beyond tolerance")]
    ClockSkew,
}

pub type AuthorityResult<T> = std::result::Result<T, SessionAuthorityError>;

// --------------------------------------------------------------------------- //
// Injected facts and public data
// --------------------------------------------------------------------------- //

/// The only fact the host injects: "now" in milliseconds since the epoch. Never read from a
/// clock, environment or filesystem by this module.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AuthorityFacts {
    pub now_ms: i64,
}

/// The durable view of one session. Ids and counters only — no payload, secret or fact text is
/// retained, so a view can be returned to any caller of the injected profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorityView {
    pub session_id: String,
    pub profile: String,
    pub generation: i64,
    pub revision: i64,
    pub active: bool,
    pub sequence: i64,
    pub activated_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Typed outcome of a reconnect fence check. No error string is carried on the wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckVerdict {
    /// Generation and revision both match the durable row.
    Admitted(AuthorityView),
    /// A stale generation or revision, or a row no longer active.
    Stale,
    /// No such row in the injected store.
    Unknown,
    /// The row exists but belongs to a different injected profile.
    Foreign,
}

// --------------------------------------------------------------------------- //
// Authority
// --------------------------------------------------------------------------- //

/// A SQLite-backed session authority. Constructed from an injected path; all methods take
/// `&self` so it is safe to share behind a mutex.
#[derive(Debug)]
pub struct SessionAuthority {
    path: PathBuf,
    /// Monotonic guard on the injected clock; rejects skew instead of looping.
    last_now_ms: AtomicI64,
    /// Last injected clock reading, used by the methods whose signature carries no facts.
    now_ms: AtomicI64,
}

impl SessionAuthority {
    /// Open (or create) the authority at `db_path` and verify its exact shape. A corrupt file or
    /// a stale/wrong table fails closed. The clock is seeded from injected facts.
    pub fn open(db_path: impl AsRef<Path>, facts: &AuthorityFacts) -> AuthorityResult<Self> {
        let path = db_path.as_ref().to_path_buf();
        hermes_persistence::bridge::raw_sql(&path, CREATE_SCHEMA)
            .map_err(|_| SessionAuthorityError::CorruptStore)?;
        let probe = format!("SELECT {COLUMNS} FROM {TABLE} LIMIT 1");
        hermes_persistence::bridge::read_sql(&path, &probe)
            .map_err(|_| SessionAuthorityError::CorruptStore)?;
        let authority = Self {
            path,
            last_now_ms: AtomicI64::new(i64::MIN),
            now_ms: AtomicI64::new(i64::MIN),
        };
        authority.tick(facts.now_ms)?;
        Ok(authority)
    }

    /// The injected path this authority owns.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Inject a new clock reading. Every later method without a facts argument uses it.
    pub fn set_clock(&self, now_ms: i64) -> AuthorityResult<()> {
        self.tick(now_ms).map(|_| ())
    }

    /// Materialize an active row for a session. Idempotent for its own profile; a foreign profile
    /// never takes over an existing row. Starts at generation 0 / revision 0.
    pub fn register(
        &self,
        session_id: &str,
        profile: &str,
        facts: &AuthorityFacts,
    ) -> AuthorityResult<AuthorityView> {
        let now = self.tick(facts.now_ms)?;
        let profile = normalize_profile(profile);
        let sql = format!(
            "INSERT OR IGNORE INTO {TABLE} \
             (session_id, profile, generation, revision, active, sequence, activated_at_ms, updated_at_ms) \
             VALUES ({sid}, {prof}, 0, 0, 1, 0, {now}, {now});",
            sid = sql_text(session_id),
            prof = sql_text(&profile),
        );
        hermes_persistence::bridge::raw_sql(&self.path, &sql)
            .map_err(|_| SessionAuthorityError::StoreRejected)?;
        let row = self.require_row(session_id)?;
        if row.profile != profile {
            return Err(SessionAuthorityError::ForeignProfile);
        }
        Ok(view_of(&row))
    }

    /// Activate a session: bump its generation once (via the pure epoch core), reset its revision
    /// to zero and mark it active. A foreign profile or an inactive row is refused before any
    /// write. The guarded `UPDATE` cannot advance a row that changed since the read.
    pub fn activate(
        &self,
        session_id: &str,
        profile: &str,
        facts: &AuthorityFacts,
    ) -> AuthorityResult<AuthorityView> {
        let now = self.tick(facts.now_ms)?;
        let profile = normalize_profile(profile);
        let row = self.require_row(session_id)?;
        if row.profile != profile {
            return Err(SessionAuthorityError::ForeignProfile);
        }
        if row.active == 0 {
            return Err(SessionAuthorityError::InactiveSession);
        }
        let bump = epoch_decision(&StateWriteFacts {
            ep_before: Some(row.generation),
            ep_profile_unowned: false,
            ..Default::default()
        });
        if bump.refused {
            return Err(SessionAuthorityError::StoreRejected);
        }
        let generation = bump.epoch_after;
        let sequence = row.sequence + 1;
        self.guarded(&format!(
            "UPDATE {TABLE} SET generation={generation}, revision=0, active=1, sequence={sequence}, \
             activated_at_ms={now}, updated_at_ms={now} \
             WHERE session_id={sid} AND profile={prof} AND active=1 AND generation={old};",
            sid = sql_text(session_id),
            prof = sql_text(&profile),
            old = row.generation,
        ))?;
        let after = self.require_row(session_id)?;
        if after.generation != generation || after.revision != 0 || after.sequence != sequence {
            return Err(SessionAuthorityError::StaleGeneration);
        }
        Ok(view_of(&after))
    }

    /// Retire a session so no later activation can fence on it. Idempotent for an already
    /// inactive row; still profile-qualified so no other profile can retire it.
    pub fn deactivate(&self, session_id: &str, profile: &str) -> AuthorityResult<AuthorityView> {
        let now = self.tick(self.now_ms.load(Ordering::Relaxed))?;
        let profile = normalize_profile(profile);
        let row = self.require_row(session_id)?;
        if row.profile != profile {
            return Err(SessionAuthorityError::ForeignProfile);
        }
        if row.active == 0 {
            return Ok(view_of(&row));
        }
        let sequence = row.sequence + 1;
        self.guarded(&format!(
            "UPDATE {TABLE} SET active=0, sequence={sequence}, updated_at_ms={now} \
             WHERE session_id={sid} AND profile={prof} AND active=1 \
               AND generation={gen} AND sequence={old};",
            sid = sql_text(session_id),
            prof = sql_text(&profile),
            gen = row.generation,
            old = row.sequence,
        ))?;
        let after = self.require_row(session_id)?;
        if after.active != 0 || after.sequence != sequence {
            return Err(SessionAuthorityError::StoreRejected);
        }
        Ok(view_of(&after))
    }

    /// Advance the revision by exactly one under a generation fence. The current revision is read
    /// from the durable row and used as the CAS value; a concurrent writer makes this fail closed
    /// rather than incrementing an unknown revision.
    pub fn bump_revision(
        &self,
        session_id: &str,
        expected_generation: i64,
        profile: &str,
    ) -> AuthorityResult<AuthorityView> {
        let profile = normalize_profile(profile);
        let row = self.require_row(session_id)?;
        if row.profile != profile {
            return Err(SessionAuthorityError::ForeignProfile);
        }
        self.settle_next(session_id, expected_generation, row.revision, &profile)
    }

    /// Settle one boundary: fence on the presented generation via the pure `settle_decision`,
    /// require the presented revision to match the durable row, then advance the revision exactly
    /// once (the pure `create_decision` mutation semantics) in one guarded transaction. A retry
    /// with the same expected values sees the new revision and is refused — no double advance.
    pub fn settle_next(
        &self,
        session_id: &str,
        expected_generation: i64,
        expected_revision: i64,
        profile: &str,
    ) -> AuthorityResult<AuthorityView> {
        let now = self.tick(self.now_ms.load(Ordering::Relaxed))?;
        let profile = normalize_profile(profile);
        let row = self.require_row(session_id)?;
        if row.profile != profile {
            return Err(SessionAuthorityError::ForeignProfile);
        }
        if row.active == 0 {
            return Err(SessionAuthorityError::InactiveSession);
        }
        let fence = settle_decision(&StateWriteFacts {
            st_outcome: "completed".to_string(),
            st_epoch: 0,
            st_runtime_epoch: 0,
            st_row_found: true,
            st_row_status: "started".to_string(),
            st_row_owner_epoch: 0,
            st_row_generation: expected_generation,
            st_runtime_generation: row.generation,
            st_runtime_revision: row.revision,
            ..Default::default()
        });
        if !fence.refusal.is_empty() {
            return Err(SessionAuthorityError::StaleGeneration);
        }
        if row.revision != expected_revision {
            return Err(SessionAuthorityError::StaleRevision);
        }
        let revision = create_decision(&SessionStateFacts {
            revision: row.revision,
            mutated: true,
            ..Default::default()
        })
        .revision;
        if revision != fence.runtime_revision_after {
            return Err(SessionAuthorityError::StoreRejected);
        }
        let sequence = row.sequence + 1;
        self.guarded(&format!(
            "UPDATE {TABLE} SET revision={revision}, sequence={sequence}, updated_at_ms={now} \
             WHERE session_id={sid} AND profile={prof} AND active=1 \
               AND generation={gen} AND revision={old};",
            sid = sql_text(session_id),
            prof = sql_text(&profile),
            gen = row.generation,
            old = row.revision,
        ))?;
        let after = self.require_row(session_id)?;
        if after.revision != revision
            || after.sequence != sequence
            || after.generation != row.generation
        {
            return Err(SessionAuthorityError::StaleRevision);
        }
        Ok(view_of(&after))
    }

    /// Decide a reconnect fence without writing. The generation fence is delegated to the pure
    /// `settle_decision`; the revision equality is a durable-row check (the cores carry no such
    /// fact). No error text is returned — only a typed verdict.
    pub fn check(
        &self,
        session_id: &str,
        generation: i64,
        revision: i64,
        profile: &str,
    ) -> AuthorityResult<CheckVerdict> {
        let profile = normalize_profile(profile);
        let Some(row) = self.read_row(session_id)? else {
            return Ok(CheckVerdict::Unknown);
        };
        if row.profile != profile {
            return Ok(CheckVerdict::Foreign);
        }
        if row.active == 0 {
            return Ok(CheckVerdict::Stale);
        }
        let fence = settle_decision(&StateWriteFacts {
            st_outcome: "completed".to_string(),
            st_epoch: 0,
            st_runtime_epoch: 0,
            st_row_found: true,
            st_row_status: "started".to_string(),
            st_row_owner_epoch: 0,
            st_row_generation: generation,
            st_runtime_generation: row.generation,
            st_runtime_revision: row.revision,
            ..Default::default()
        });
        if !fence.refusal.is_empty() || row.revision != revision {
            return Ok(CheckVerdict::Stale);
        }
        Ok(CheckVerdict::Admitted(view_of(&row)))
    }

    // --- internals ----------------------------------------------------------

    /// Validate and advance the injected clock; returns the accepted reading.
    fn tick(&self, now_ms: i64) -> AuthorityResult<i64> {
        if now_ms < 0 {
            return Err(SessionAuthorityError::ClockSkew);
        }
        let previous = self.last_now_ms.load(Ordering::Relaxed);
        if previous != i64::MIN && now_ms.saturating_add(CLOCK_SKEW_TOLERANCE_MS) < previous {
            return Err(SessionAuthorityError::ClockSkew);
        }
        self.last_now_ms.fetch_max(now_ms, Ordering::Relaxed);
        self.now_ms.store(now_ms, Ordering::Relaxed);
        Ok(now_ms)
    }

    /// One atomic guarded write. A zero-row `UPDATE` still commits; callers re-read to confirm.
    fn guarded(&self, update: &str) -> AuthorityResult<()> {
        let script = format!("BEGIN IMMEDIATE;\n{update}\nCOMMIT;\n");
        hermes_persistence::bridge::raw_sql(&self.path, &script)
            .map_err(|_| SessionAuthorityError::StoreRejected)
    }

    fn require_row(&self, session_id: &str) -> AuthorityResult<StoredRow> {
        self.read_row(session_id)?
            .ok_or(SessionAuthorityError::UnknownSession)
    }

    fn read_row(&self, session_id: &str) -> AuthorityResult<Option<StoredRow>> {
        let select = format!(
            "SELECT {COLUMNS} FROM {TABLE} WHERE session_id={}",
            sql_text(session_id)
        );
        let raw = hermes_persistence::bridge::read_sql(&self.path, &select)
            .map_err(|_| SessionAuthorityError::StoreRejected)?;
        let rows = match raw {
            serde_json::Value::Array(rows) => rows,
            _ => return Err(SessionAuthorityError::CorruptStore),
        };
        let mut rows = rows.into_iter();
        let Some(value) = rows.next() else {
            return Ok(None);
        };
        let row: StoredRow =
            serde_json::from_value(value).map_err(|_| SessionAuthorityError::CorruptStore)?;
        Ok(Some(row))
    }
}

// --------------------------------------------------------------------------- //
// Core delegation and small helpers
// --------------------------------------------------------------------------- //

fn view_of(row: &StoredRow) -> AuthorityView {
    AuthorityView {
        session_id: row.session_id.clone(),
        profile: row.profile.clone(),
        generation: row.generation,
        revision: row.revision,
        active: row.active != 0,
        sequence: row.sequence,
        activated_at_ms: row.activated_at_ms,
        updated_at_ms: row.updated_at_ms,
    }
}

/// Hex-encode a string as a SQLite blob literal cast to TEXT, so an id or profile can never become
/// SQL. Mirrors `session::sql_text_literal` and `live_delivery_ledger::sql_text`.
fn sql_text(value: &str) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut hex = String::with_capacity(value.len() * 2);
    for byte in value.as_bytes() {
        hex.push(DIGITS[(byte >> 4) as usize] as char);
        hex.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    format!("CAST(X'{hex}' AS TEXT)")
}

fn normalize_profile(profile: &str) -> String {
    if profile.is_empty() || profile == "default" {
        "default".to_string()
    } else {
        profile.to_string()
    }
}

/// The exact row shape read back from SQLite. Any mismatch fails closed.
#[derive(Debug, Deserialize)]
struct StoredRow {
    session_id: String,
    profile: String,
    generation: i64,
    revision: i64,
    active: i64,
    sequence: i64,
    activated_at_ms: i64,
    updated_at_ms: i64,
}

// --------------------------------------------------------------------------- //
// Tests — temp DBs, injected clock, no real sleep
// --------------------------------------------------------------------------- //

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    static NEXT_DB: AtomicU64 = AtomicU64::new(0);

    fn temp_db(tag: &str) -> PathBuf {
        let n = NEXT_DB.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "hermes-live-authority-{tag}-{}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir.join("authority.db")
    }

    fn cleanup(path: &Path) {
        if let Some(dir) = path.parent() {
            std::fs::remove_dir_all(dir).ok();
        }
    }

    fn facts(now_ms: i64) -> AuthorityFacts {
        AuthorityFacts { now_ms }
    }

    #[test]
    fn activate_and_bump_are_monotonic() {
        let db = temp_db("mono");
        let authority = SessionAuthority::open(&db, &facts(1_000)).expect("open");
        authority
            .register("s1", "default", &facts(1_000))
            .expect("register");

        let first = authority
            .activate("s1", "default", &facts(1_100))
            .expect("activate 1");
        assert_eq!(
            (first.generation, first.revision, first.sequence),
            (1, 0, 1)
        );
        assert!(first.active);

        let second = authority
            .activate("s1", "default", &facts(1_200))
            .expect("activate 2");
        assert_eq!(
            (second.generation, second.revision, second.sequence),
            (2, 0, 2)
        );

        let third = authority.bump_revision("s1", 2, "default").expect("bump 1");
        assert_eq!(
            (third.generation, third.revision, third.sequence),
            (2, 1, 3)
        );
        let fourth = authority.bump_revision("s1", 2, "default").expect("bump 2");
        assert_eq!(
            (fourth.generation, fourth.revision, fourth.sequence),
            (2, 2, 4)
        );
        cleanup(&db);
    }

    #[test]
    fn stale_generation_is_refused_without_a_blind_increment() {
        let db = temp_db("stale");
        let authority = SessionAuthority::open(&db, &facts(1_000)).expect("open");
        authority
            .register("s1", "default", &facts(1_000))
            .expect("register");
        authority
            .activate("s1", "default", &facts(1_100))
            .expect("activate");

        assert_eq!(
            authority.bump_revision("s1", 0, "default").unwrap_err(),
            SessionAuthorityError::StaleGeneration
        );
        assert_eq!(
            authority.settle_next("s1", 0, 0, "default").unwrap_err(),
            SessionAuthorityError::StaleGeneration
        );
        assert_eq!(
            authority.check("s1", 0, 0, "default").expect("check"),
            CheckVerdict::Stale
        );
        let CheckVerdict::Admitted(view) = authority
            .check("s1", 1, 0, "default")
            .expect("current check")
        else {
            panic!("matching generation and revision must be admitted");
        };
        assert_eq!((view.generation, view.revision), (1, 0));
        cleanup(&db);
    }

    #[test]
    fn foreign_profile_is_refused_everywhere() {
        let db = temp_db("foreign");
        let authority = SessionAuthority::open(&db, &facts(1_000)).expect("open");
        authority
            .register("s1", "alpha", &facts(1_000))
            .expect("register");
        authority
            .activate("s1", "alpha", &facts(1_100))
            .expect("activate");

        assert_eq!(
            authority.activate("s1", "beta", &facts(1_200)).unwrap_err(),
            SessionAuthorityError::ForeignProfile
        );
        assert_eq!(
            authority.bump_revision("s1", 1, "beta").unwrap_err(),
            SessionAuthorityError::ForeignProfile
        );
        assert_eq!(
            authority.settle_next("s1", 1, 0, "beta").unwrap_err(),
            SessionAuthorityError::ForeignProfile
        );
        assert_eq!(
            authority.check("s1", 1, 0, "beta").expect("check"),
            CheckVerdict::Foreign
        );
        // A foreign register may not take over the row either.
        assert_eq!(
            authority.register("s1", "beta", &facts(1_200)).unwrap_err(),
            SessionAuthorityError::ForeignProfile
        );
        cleanup(&db);
    }

    #[test]
    fn unknown_session_is_refused_everywhere() {
        let db = temp_db("unknown");
        let authority = SessionAuthority::open(&db, &facts(1_000)).expect("open");

        assert_eq!(
            authority
                .activate("missing", "default", &facts(1_100))
                .unwrap_err(),
            SessionAuthorityError::UnknownSession
        );
        assert_eq!(
            authority
                .bump_revision("missing", 0, "default")
                .unwrap_err(),
            SessionAuthorityError::UnknownSession
        );
        assert_eq!(
            authority
                .settle_next("missing", 0, 0, "default")
                .unwrap_err(),
            SessionAuthorityError::UnknownSession
        );
        assert_eq!(
            authority.check("missing", 0, 0, "default").expect("check"),
            CheckVerdict::Unknown
        );
        cleanup(&db);
    }

    #[test]
    fn reconnect_fence_needs_both_generation_and_revision() {
        let db = temp_db("reconnect");
        let authority = SessionAuthority::open(&db, &facts(1_000)).expect("open");
        authority
            .register("s1", "default", &facts(1_000))
            .expect("register");
        authority
            .activate("s1", "default", &facts(1_100))
            .expect("activate");

        assert!(matches!(
            authority.check("s1", 1, 0, "default").expect("check"),
            CheckVerdict::Admitted(_)
        ));
        assert_eq!(
            authority.check("s1", 1, 1, "default").expect("check"),
            CheckVerdict::Stale
        );
        assert_eq!(
            authority.check("s1", 2, 0, "default").expect("check"),
            CheckVerdict::Stale
        );

        let settled = authority
            .settle_next("s1", 1, 0, "default")
            .expect("settle once");
        assert_eq!(
            (settled.generation, settled.revision, settled.sequence),
            (1, 1, 2)
        );
        assert_eq!(
            authority.settle_next("s1", 1, 0, "default").unwrap_err(),
            SessionAuthorityError::StaleRevision
        );
        assert!(matches!(
            authority.check("s1", 1, 1, "default").expect("check"),
            CheckVerdict::Admitted(_)
        ));
        assert_eq!(
            authority.check("s1", 1, 0, "default").expect("check"),
            CheckVerdict::Stale
        );
        cleanup(&db);
    }

    #[test]
    fn crash_safe_reload_keeps_generation_revision_and_sequence() {
        let db = temp_db("reload");
        let authority = SessionAuthority::open(&db, &facts(1_000)).expect("open");
        authority
            .register("s1", "default", &facts(1_000))
            .expect("register");
        authority
            .activate("s1", "default", &facts(1_100))
            .expect("activate");
        let settled = authority
            .settle_next("s1", 1, 0, "default")
            .expect("settle");
        drop(authority);

        let reopened = SessionAuthority::open(&db, &facts(2_000)).expect("reopen");
        let CheckVerdict::Admitted(view) = reopened
            .check("s1", 1, 1, "default")
            .expect("check after reload")
        else {
            panic!("durable fence must survive a reopen");
        };
        assert_eq!(
            (
                view.generation,
                view.revision,
                view.sequence,
                view.activated_at_ms
            ),
            (
                settled.generation,
                settled.revision,
                settled.sequence,
                settled.activated_at_ms
            )
        );
        let next = reopened
            .activate("s1", "default", &facts(2_100))
            .expect("activate after reload");
        assert_eq!((next.generation, next.revision, next.sequence), (2, 0, 3));
        cleanup(&db);
    }

    #[test]
    fn inactive_session_and_backwards_clock_are_refused() {
        let db = temp_db("inactive");
        let authority = SessionAuthority::open(&db, &facts(10_000)).expect("open");
        authority
            .register("s1", "default", &facts(10_000))
            .expect("register");
        authority
            .activate("s1", "default", &facts(10_100))
            .expect("activate");
        authority.deactivate("s1", "default").expect("deactivate");

        assert_eq!(
            authority
                .activate("s1", "default", &facts(10_200))
                .unwrap_err(),
            SessionAuthorityError::InactiveSession
        );
        assert_eq!(
            authority.settle_next("s1", 1, 0, "default").unwrap_err(),
            SessionAuthorityError::InactiveSession
        );
        assert_eq!(
            authority.check("s1", 1, 0, "default").expect("check"),
            CheckVerdict::Stale
        );
        assert_eq!(
            authority.set_clock(1_000).unwrap_err(),
            SessionAuthorityError::ClockSkew
        );
        cleanup(&db);
    }
}
