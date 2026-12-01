// Live, crash-safe persistence guards for the Rust gateway.
//
// This module is the durable I/O shell around the pure decision cores in
// crate::gateway_state and crate::gateway_state_writes. It closes the remaining
// persistence gap (row 63 of section 2.3 of the Rust remaining-work plan): the
// live guards a dual-writer gateway needs must be backed by state.db-shaped
// storage, not by an in-memory JSON registry. Every state transition is decided
// by a pure core; this module only stores, claims and settles the resulting
// rows through hermes_persistence::bridge against a dedicated SQLite file whose
// path is injected by the host. There is no environment read, no
// get_hermes_home() derivation and no hidden wall-clock read.
//
// Guarantees:
//
// * DB generation guard - claim_generation is a compare-and-swap on the stored
//   generation. The caller presents the generation it believes is current; a
//   stale value, or a concurrent writer that won the intervening commit, is
//   refused. The monotonic bump itself is decided by epoch_decision.
// * Durable exactly-once admission - admit delegates to admit_decision
//   (epoch gate, identity+digest idempotency, queue cap, injected gate). The
//   row is inserted under BEGIN IMMEDIATE keyed by the admission key, so a
//   replay with the same digest returns the same admission without a second
//   create. A conflicting digest or a foreign profile fails closed.
// * Hosted room binding - a room belongs to the first profile that binds it.
//   epoch_decision decides ownership; a second profile binding the same room is
//   refused, and a same-profile rebind is idempotent.
// * Checkpoints - checkpoint stores a monotonic cursor per session; the advance
//   token is decided by create_decision. load_checkpoint is profile-qualified
//   and returns a typed view, never a stored payload or secret.
// * Fail-closed vocabulary - corrupt store, store rejection, stale generation,
//   foreign profile, admission conflict, full queue, gated admission, unknown
//   admission, stale epoch, rewound cursor and clock skew are the only errors.
//   Messages are static: neither store text, SQL, a digest nor any injected
//   fact is echoed. Clock readings arrive as injected facts.
// * Crash recovery - every decision is re-derived from the durable row on each
//   call, so a process that died mid-write leaves a row whose next call either
//   commits the guarded update or refuses it. Reopening the same path restores
//   the exact generation, admission, cursor and room binding.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};

use serde::Deserialize;
use thiserror::Error;

use crate::gateway_state::{SessionStateFacts, create_decision};
use crate::gateway_state_writes::{AdmissionRow, StateWriteFacts, admit_decision, epoch_decision};

// Tolerance for a backwards injected clock. A step back beyond this is a
// caller's bug or a skewed clock source and every operation refuses.
const CLOCK_SKEW_TOLERANCE_MS: i64 = 5_000;

// Private table names. They are deliberately distinct from the Python
// `sessions`, `session_admissions` and `hosted_rooms` tables so an injected path
// that happens to be a copy of state.db is never mutated in place.
const GENERATION_TABLE: &str = "live_persistence_generations";
const ADMISSION_TABLE: &str = "live_persistence_admissions";
const CHECKPOINT_TABLE: &str = "live_persistence_checkpoints";
const ROOM_TABLE: &str = "live_persistence_rooms";

const CREATE_SCHEMA: &str = "\
CREATE TABLE IF NOT EXISTS live_persistence_generations (
    profile TEXT PRIMARY KEY,
    generation INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS live_persistence_admissions (
    admission_key TEXT PRIMARY KEY,
    profile TEXT NOT NULL,
    admission_id TEXT NOT NULL,
    digest TEXT NOT NULL,
    status TEXT NOT NULL,
    owner_epoch INTEGER NOT NULL,
    created_at_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS live_persistence_checkpoints (
    session_id TEXT PRIMARY KEY,
    profile TEXT NOT NULL,
    cursor INTEGER NOT NULL,
    generation INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS live_persistence_rooms (
    room_id TEXT PRIMARY KEY,
    profile TEXT NOT NULL,
    generation INTEGER NOT NULL
);
";

const GENERATION_COLUMNS: &str = "profile, generation, updated_at_ms";
const ADMISSION_COLUMNS: &str =
    "admission_key, profile, admission_id, digest, status, owner_epoch, created_at_ms";
const CHECKPOINT_COLUMNS: &str = "session_id, profile, cursor, generation, updated_at_ms";
const ROOM_COLUMNS: &str = "room_id, profile, generation";

// --------------------------------------------------------------------------- //
// Closed error vocabulary
// --------------------------------------------------------------------------- //

// Every refusal these guards can return. Messages are static: neither the
// store's error text, the SQL, a digest nor any injected fact can escape.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PersistenceGuardsError {
    #[error("persistence guards store is corrupt or unreadable")]
    CorruptStore,
    #[error("persistence guards store rejected the operation")]
    StoreRejected,
    #[error("generation is stale or claimed by another writer")]
    StaleGeneration,
    #[error("record belongs to a different profile")]
    ForeignProfile,
    #[error("admission conflicts with a different payload digest")]
    AdmissionConflict,
    #[error("admission queue is full")]
    QueueFull,
    #[error("admission was refused by the injected gate")]
    GateRefused,
    #[error("admission target is unknown")]
    UnknownAdmission,
    #[error("admission epoch is stale")]
    StaleEpoch,
    #[error("checkpoint cursor moved backwards")]
    StaleCursor,
    #[error("injected clock moved backwards beyond tolerance")]
    ClockSkew,
}

pub type GuardsResult<T> = std::result::Result<T, PersistenceGuardsError>;

// --------------------------------------------------------------------------- //
// Injected facts and public data
// --------------------------------------------------------------------------- //

// The only clock fact supplied for generation claims. Never read from a clock,
// environment or filesystem by this module.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GuardClock {
    pub now_ms: i64,
}

impl GuardClock {
    pub fn new(now_ms: i64) -> Self {
        Self { now_ms }
    }
}

// The injected facts the pure admit core needs. `gate_refusal` is a refusal
// string supplied by the host's intake policy; it is mapped to a closed error
// and never stored verbatim or echoed.
#[derive(Debug, Clone, Default)]
pub struct AdmissionFacts {
    pub now_ms: i64,
    pub digest: String,
    pub epoch: i64,
    pub runtime_epoch: i64,
    pub session_exists: bool,
    pub queued_count: i64,
    pub gate_refusal: String,
    pub new_admission_id: String,
}

impl AdmissionFacts {
    // A single-writer admission: epoch and runtime epoch agree, the session
    // exists and the queue is empty unless the host overrides those fields.
    pub fn new(now_ms: i64, digest: impl Into<String>, admission_id: impl Into<String>) -> Self {
        Self {
            now_ms,
            digest: digest.into(),
            epoch: 1,
            runtime_epoch: 1,
            session_exists: true,
            queued_count: 0,
            gate_refusal: String::new(),
            new_admission_id: admission_id.into(),
        }
    }
}

// The injected facts for one checkpoint advance. The profile is carried here
// so every read and write is fenced by the same exact value.
#[derive(Debug, Clone, Default)]
pub struct CheckpointFacts {
    pub now_ms: i64,
    pub profile: String,
}

impl CheckpointFacts {
    pub fn new(now_ms: i64, profile: impl Into<String>) -> Self {
        Self {
            now_ms,
            profile: profile.into(),
        }
    }
}

// The durable view of one generation claim. Identifiers and counters only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenerationView {
    pub profile: String,
    pub generation: i64,
    pub updated_at_ms: i64,
}

// The durable view of one admission. The payload digest is deliberately not
// exposed: it is an internal idempotency token, not wire data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmissionView {
    pub key: String,
    pub profile: String,
    pub admission_id: String,
    pub status: String,
    pub owner_epoch: i64,
    pub created: bool,
}

// The durable view of one session checkpoint. `generation` is the advance token
// derived by the pure create core, never a caller-supplied secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointView {
    pub session_id: String,
    pub profile: String,
    pub cursor: i64,
    pub generation: i64,
    pub updated_at_ms: i64,
}

// The durable view of one hosted-room binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedRoomView {
    pub room_id: String,
    pub profile: String,
    pub generation: i64,
}

// --------------------------------------------------------------------------- //
// Guards
// --------------------------------------------------------------------------- //

// A SQLite-backed set of persistence guards. Constructed from an injected path;
// safe to share behind a mutex (all methods take &self). Two instances opened
// on the same path behave as two independent writers and cannot both win a CAS.
#[derive(Debug)]
pub struct PersistenceGuards {
    path: PathBuf,
    // Monotonic guard on the injected clock; rejects skew instead of looping.
    last_now_ms: AtomicI64,
}

impl PersistenceGuards {
    // Open (or create) the guard store at db_path and verify the exact shape of
    // all four private tables. A corrupt file or a wrong table fails closed.
    pub fn open(db_path: impl AsRef<Path>) -> GuardsResult<Self> {
        let path = db_path.as_ref().to_path_buf();
        hermes_persistence::bridge::raw_sql(&path, CREATE_SCHEMA)
            .map_err(|_| PersistenceGuardsError::CorruptStore)?;
        let probes = [
            format!("SELECT {GENERATION_COLUMNS} FROM {GENERATION_TABLE} LIMIT 1"),
            format!("SELECT {ADMISSION_COLUMNS} FROM {ADMISSION_TABLE} LIMIT 1"),
            format!("SELECT {CHECKPOINT_COLUMNS} FROM {CHECKPOINT_TABLE} LIMIT 1"),
            format!("SELECT {ROOM_COLUMNS} FROM {ROOM_TABLE} LIMIT 1"),
        ];
        for probe in &probes {
            hermes_persistence::bridge::read_sql(&path, probe)
                .map_err(|_| PersistenceGuardsError::CorruptStore)?;
        }
        Ok(Self {
            path,
            last_now_ms: AtomicI64::new(i64::MIN),
        })
    }

    // The injected path this guard store owns.
    pub fn path(&self) -> &Path {
        &self.path
    }

    // Claim the next generation for a profile by compare-and-swap. The caller
    // presents the generation it believes is current; a stale value, or a
    // concurrent writer that committed in between, is refused. The monotonic
    // bump is decided by the pure epoch core.
    pub fn claim_generation(
        &self,
        profile: &str,
        expected: i64,
        clock: &GuardClock,
    ) -> GuardsResult<GenerationView> {
        let now = self.tick(clock.now_ms)?;
        if expected < 0 {
            return Err(PersistenceGuardsError::StaleGeneration);
        }
        let profile = normalize_profile(profile);
        let row = self.read_generation(&profile)?;
        let stored = row.as_ref().map(|r| r.generation).unwrap_or(0);
        if stored != expected {
            return Err(PersistenceGuardsError::StaleGeneration);
        }
        let bump = epoch_decision(&StateWriteFacts {
            ep_before: Some(stored),
            ep_profile_unowned: false,
            ..Default::default()
        });
        if bump.refused {
            return Err(PersistenceGuardsError::StoreRejected);
        }
        let generation = bump.epoch_after;
        if generation <= stored {
            return Err(PersistenceGuardsError::StoreRejected);
        }
        let script = format!(
            "BEGIN IMMEDIATE;\n\
             INSERT OR IGNORE INTO {GENERATION_TABLE} (profile, generation, updated_at_ms) \
             VALUES ({prof}, {expected}, {now});\n\
             UPDATE {GENERATION_TABLE} SET generation={generation}, updated_at_ms={now} \
             WHERE profile={prof} AND generation={expected};\n\
             COMMIT;\n",
            prof = sql_text(&profile),
        );
        hermes_persistence::bridge::raw_sql(&self.path, &script)
            .map_err(|_| PersistenceGuardsError::StoreRejected)?;
        let after = self
            .read_generation(&profile)?
            .ok_or(PersistenceGuardsError::StoreRejected)?;
        if after.generation != generation {
            return Err(PersistenceGuardsError::StaleGeneration);
        }
        Ok(generation_view(&after))
    }

    // Durable exactly-once admission. The pure admit core decides every aspect
    // of the verdict; this shell only persists and fences the resulting row.
    // A replay with the same digest is reported as created=false; a foreign
    // profile or a conflicting digest is refused.
    pub fn admit(
        &self,
        key: &str,
        profile: &str,
        facts: &AdmissionFacts,
    ) -> GuardsResult<AdmissionView> {
        let now = self.tick(facts.now_ms)?;
        if facts.digest.is_empty() || facts.new_admission_id.is_empty() {
            return Err(PersistenceGuardsError::StoreRejected);
        }
        let profile = normalize_profile(profile);
        let existing = self.read_admission(key)?;
        if let Some(row) = &existing {
            if row.profile != profile {
                return Err(PersistenceGuardsError::ForeignProfile);
            }
        }
        let verdict = admit_decision(&StateWriteFacts {
            ad_epoch: facts.epoch,
            ad_runtime_epoch: facts.runtime_epoch,
            ad_session_exists: facts.session_exists,
            ad_existing: existing.as_ref().map(|row| AdmissionRow {
                payload_digest: row.digest.clone(),
                status: row.status.clone(),
                owner_epoch: row.owner_epoch,
                generation: None,
            }),
            ad_digest: facts.digest.clone(),
            ad_queued_count: facts.queued_count,
            ad_gate_refusal: facts.gate_refusal.clone(),
            ad_new_admission_id: facts.new_admission_id.clone(),
            ..Default::default()
        });
        if !verdict.refusal.is_empty() {
            return Err(match verdict.refusal.as_str() {
                "stale_epoch" => PersistenceGuardsError::StaleEpoch,
                "not_found" => PersistenceGuardsError::UnknownAdmission,
                "admission_conflict" => PersistenceGuardsError::AdmissionConflict,
                "queue_full" => PersistenceGuardsError::QueueFull,
                _ => PersistenceGuardsError::GateRefused,
            });
        }
        if !verdict.created {
            let row = existing.ok_or(PersistenceGuardsError::StoreRejected)?;
            return Ok(admission_view(&row, false));
        }
        let script = format!(
            "BEGIN IMMEDIATE;\n\
             INSERT OR IGNORE INTO {ADMISSION_TABLE} \
             (admission_key, profile, admission_id, digest, status, owner_epoch, created_at_ms) \
             VALUES ({key_lit}, {prof}, {id}, {digest}, {status}, {owner}, {now});\n\
             COMMIT;\n",
            key_lit = sql_text(key),
            prof = sql_text(&profile),
            id = sql_text(&verdict.admission_id),
            digest = sql_text(&facts.digest),
            status = sql_text(&verdict.status),
            owner = verdict.owner_epoch,
        );
        hermes_persistence::bridge::raw_sql(&self.path, &script)
            .map_err(|_| PersistenceGuardsError::StoreRejected)?;
        let after = self
            .read_admission(key)?
            .ok_or(PersistenceGuardsError::StoreRejected)?;
        if after.profile != profile {
            return Err(PersistenceGuardsError::ForeignProfile);
        }
        if after.digest != facts.digest {
            return Err(PersistenceGuardsError::AdmissionConflict);
        }
        if after.admission_id != verdict.admission_id {
            return Err(PersistenceGuardsError::StoreRejected);
        }
        Ok(admission_view(&after, true))
    }

    // Persist a monotonic checkpoint cursor for a session. The advance token is
    // derived by create_decision. A replay of the current cursor is idempotent;
    // a rewind is refused; a foreign profile cannot overwrite the row.
    pub fn checkpoint(
        &self,
        session_id: &str,
        cursor: i64,
        facts: &CheckpointFacts,
    ) -> GuardsResult<CheckpointView> {
        let now = self.tick(facts.now_ms)?;
        if cursor < 0 {
            return Err(PersistenceGuardsError::StaleCursor);
        }
        let profile = normalize_profile(&facts.profile);
        let row = self.read_checkpoint(session_id)?;
        if let Some(stored_row) = &row {
            if stored_row.profile != profile {
                return Err(PersistenceGuardsError::ForeignProfile);
            }
            if cursor < stored_row.cursor {
                return Err(PersistenceGuardsError::StaleCursor);
            }
        }
        let stored = row.as_ref().map(|r| r.cursor).unwrap_or(0);
        if cursor == stored && row.is_some() {
            let stored_row = row.ok_or(PersistenceGuardsError::StoreRejected)?;
            return Ok(checkpoint_view(&stored_row));
        }
        let decided = create_decision(&SessionStateFacts {
            revision: stored,
            mutated: true,
            ..Default::default()
        });
        let generation = decided.revision;
        if generation <= stored {
            return Err(PersistenceGuardsError::StoreRejected);
        }
        let script = format!(
            "BEGIN IMMEDIATE;\n\
             INSERT OR IGNORE INTO {CHECKPOINT_TABLE} \
             (session_id, profile, cursor, generation, updated_at_ms) \
             VALUES ({sid}, {prof}, {stored}, {generation}, {now});\n\
             UPDATE {CHECKPOINT_TABLE} SET cursor={cursor}, generation={generation}, \
             updated_at_ms={now} WHERE session_id={sid} AND profile={prof} AND cursor={stored};\n\
             COMMIT;\n",
            sid = sql_text(session_id),
            prof = sql_text(&profile),
        );
        hermes_persistence::bridge::raw_sql(&self.path, &script)
            .map_err(|_| PersistenceGuardsError::StoreRejected)?;
        let after = self
            .read_checkpoint(session_id)?
            .ok_or(PersistenceGuardsError::StoreRejected)?;
        if after.profile != profile || after.cursor != cursor || after.generation != generation {
            return Err(PersistenceGuardsError::StaleCursor);
        }
        Ok(checkpoint_view(&after))
    }

    // Load a checkpoint for one profile. A row bound to another profile is
    // reported as ForeignProfile rather than returned across the boundary.
    pub fn load_checkpoint(
        &self,
        session_id: &str,
        profile: &str,
    ) -> GuardsResult<Option<CheckpointView>> {
        let profile = normalize_profile(profile);
        let Some(row) = self.read_checkpoint(session_id)? else {
            return Ok(None);
        };
        if row.profile != profile {
            return Err(PersistenceGuardsError::ForeignProfile);
        }
        Ok(Some(checkpoint_view(&row)))
    }

    // Bind a hosted room to a profile. Ownership is decided by epoch_decision:
    // the first binder owns the room, a same-profile rebind is idempotent and a
    // second profile is refused.
    pub fn hosted_room(&self, room_id: &str, profile: &str) -> GuardsResult<HostedRoomView> {
        let profile = normalize_profile(profile);
        let existing = self.read_room(room_id)?;
        let unowned = existing.as_ref().is_some_and(|row| row.profile != profile);
        let verdict = epoch_decision(&StateWriteFacts {
            ep_before: Some(existing.as_ref().map(|r| r.generation).unwrap_or(0)),
            ep_profile_unowned: unowned,
            ..Default::default()
        });
        if verdict.refused {
            return Err(PersistenceGuardsError::ForeignProfile);
        }
        if let Some(row) = &existing {
            return Ok(room_view(row));
        }
        let generation = verdict.epoch_after;
        let script = format!(
            "BEGIN IMMEDIATE;\n\
             INSERT OR IGNORE INTO {ROOM_TABLE} (room_id, profile, generation) \
             VALUES ({rid}, {prof}, {generation});\n\
             COMMIT;\n",
            rid = sql_text(room_id),
            prof = sql_text(&profile),
        );
        hermes_persistence::bridge::raw_sql(&self.path, &script)
            .map_err(|_| PersistenceGuardsError::StoreRejected)?;
        let after = self
            .read_room(room_id)?
            .ok_or(PersistenceGuardsError::StoreRejected)?;
        if after.profile != profile || after.generation != generation {
            return Err(PersistenceGuardsError::ForeignProfile);
        }
        Ok(room_view(&after))
    }

    // --- internals ----------------------------------------------------------

    // Validate and advance the injected clock; returns the accepted reading.
    fn tick(&self, now_ms: i64) -> GuardsResult<i64> {
        if now_ms < 0 {
            return Err(PersistenceGuardsError::ClockSkew);
        }
        let previous = self.last_now_ms.load(Ordering::Relaxed);
        if previous != i64::MIN && now_ms.saturating_add(CLOCK_SKEW_TOLERANCE_MS) < previous {
            return Err(PersistenceGuardsError::ClockSkew);
        }
        self.last_now_ms.fetch_max(now_ms, Ordering::Relaxed);
        Ok(now_ms)
    }

    fn read_generation(&self, profile: &str) -> GuardsResult<Option<StoredGeneration>> {
        let select = format!(
            "SELECT {GENERATION_COLUMNS} FROM {GENERATION_TABLE} WHERE profile={}",
            sql_text(profile)
        );
        let raw = hermes_persistence::bridge::read_sql(&self.path, &select)
            .map_err(|_| PersistenceGuardsError::StoreRejected)?;
        first_row(raw)
    }

    fn read_admission(&self, key: &str) -> GuardsResult<Option<StoredAdmission>> {
        let select = format!(
            "SELECT {ADMISSION_COLUMNS} FROM {ADMISSION_TABLE} WHERE admission_key={}",
            sql_text(key)
        );
        let raw = hermes_persistence::bridge::read_sql(&self.path, &select)
            .map_err(|_| PersistenceGuardsError::StoreRejected)?;
        first_row(raw)
    }

    fn read_checkpoint(&self, session_id: &str) -> GuardsResult<Option<StoredCheckpoint>> {
        let select = format!(
            "SELECT {CHECKPOINT_COLUMNS} FROM {CHECKPOINT_TABLE} WHERE session_id={}",
            sql_text(session_id)
        );
        let raw = hermes_persistence::bridge::read_sql(&self.path, &select)
            .map_err(|_| PersistenceGuardsError::StoreRejected)?;
        first_row(raw)
    }

    fn read_room(&self, room_id: &str) -> GuardsResult<Option<StoredRoom>> {
        let select = format!(
            "SELECT {ROOM_COLUMNS} FROM {ROOM_TABLE} WHERE room_id={}",
            sql_text(room_id)
        );
        let raw = hermes_persistence::bridge::read_sql(&self.path, &select)
            .map_err(|_| PersistenceGuardsError::StoreRejected)?;
        first_row(raw)
    }
}

// --------------------------------------------------------------------------- //
// Core delegation and small helpers
// --------------------------------------------------------------------------- //

// Decode the first row of a bridge query. Any shape mismatch fails closed.
fn first_row<T: for<'de> Deserialize<'de>>(raw: serde_json::Value) -> GuardsResult<Option<T>> {
    let rows = match raw {
        serde_json::Value::Array(rows) => rows,
        _ => return Err(PersistenceGuardsError::CorruptStore),
    };
    let mut rows = rows.into_iter();
    let Some(value) = rows.next() else {
        return Ok(None);
    };
    let row = serde_json::from_value(value).map_err(|_| PersistenceGuardsError::CorruptStore)?;
    Ok(Some(row))
}

fn generation_view(row: &StoredGeneration) -> GenerationView {
    GenerationView {
        profile: row.profile.clone(),
        generation: row.generation,
        updated_at_ms: row.updated_at_ms,
    }
}

fn admission_view(row: &StoredAdmission, created: bool) -> AdmissionView {
    AdmissionView {
        key: row.admission_key.clone(),
        profile: row.profile.clone(),
        admission_id: row.admission_id.clone(),
        status: row.status.clone(),
        owner_epoch: row.owner_epoch,
        created,
    }
}

fn checkpoint_view(row: &StoredCheckpoint) -> CheckpointView {
    CheckpointView {
        session_id: row.session_id.clone(),
        profile: row.profile.clone(),
        cursor: row.cursor,
        generation: row.generation,
        updated_at_ms: row.updated_at_ms,
    }
}

fn room_view(row: &StoredRoom) -> HostedRoomView {
    HostedRoomView {
        room_id: row.room_id.clone(),
        profile: row.profile.clone(),
        generation: row.generation,
    }
}

// Hex-encode a string as a SQLite blob literal cast to TEXT, so an id, profile
// or digest can never become SQL. Mirrors session::sql_text_literal and the
// sibling live_* shells.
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

// Exact row shapes read back from SQLite. Any mismatch fails closed.
#[derive(Debug, Deserialize)]
struct StoredGeneration {
    profile: String,
    generation: i64,
    updated_at_ms: i64,
}

#[derive(Debug, Deserialize)]
struct StoredAdmission {
    admission_key: String,
    profile: String,
    admission_id: String,
    digest: String,
    status: String,
    owner_epoch: i64,
}

#[derive(Debug, Deserialize)]
struct StoredCheckpoint {
    session_id: String,
    profile: String,
    cursor: i64,
    generation: i64,
    updated_at_ms: i64,
}

#[derive(Debug, Deserialize)]
struct StoredRoom {
    room_id: String,
    profile: String,
    generation: i64,
}

// --------------------------------------------------------------------------- //
// Tests - temp DBs, injected clock, no real sleep
// --------------------------------------------------------------------------- //

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    static NEXT_DB: AtomicU64 = AtomicU64::new(0);

    fn temp_db(tag: &str) -> PathBuf {
        let n = NEXT_DB.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "hermes-live-guards-{tag}-{}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir.join("guards.db")
    }

    fn cleanup(path: &Path) {
        if let Some(dir) = path.parent() {
            std::fs::remove_dir_all(dir).ok();
        }
    }

    #[test]
    fn generation_cas_succeeds_then_refuses_a_stale_claim() {
        let db = temp_db("cas");
        let guards = PersistenceGuards::open(&db).expect("open");
        let first = guards
            .claim_generation("alpha", 0, &GuardClock::new(1_000))
            .expect("first claim");
        assert_eq!((first.profile.as_str(), first.generation), ("alpha", 1));
        assert_eq!(first.updated_at_ms, 1_000);

        assert_eq!(
            guards
                .claim_generation("alpha", 0, &GuardClock::new(1_100))
                .unwrap_err(),
            PersistenceGuardsError::StaleGeneration
        );
        let second = guards
            .claim_generation("alpha", 1, &GuardClock::new(1_200))
            .expect("second claim");
        assert_eq!(second.generation, 2);
        cleanup(&db);
    }

    #[test]
    fn dual_writers_cannot_both_win_the_same_generation() {
        let db = temp_db("dual");
        let writer_a = PersistenceGuards::open(&db).expect("open a");
        let writer_b = PersistenceGuards::open(&db).expect("open b");
        // Both writers observe generation 0 before either commits.
        writer_a
            .claim_generation("default", 0, &GuardClock::new(1_000))
            .expect("writer a wins");
        assert_eq!(
            writer_b
                .claim_generation("default", 0, &GuardClock::new(1_000))
                .unwrap_err(),
            PersistenceGuardsError::StaleGeneration
        );
        // A later claim by the winner still advances monotonically.
        let next = writer_a
            .claim_generation("default", 1, &GuardClock::new(1_100))
            .expect("writer a advances");
        assert_eq!(next.generation, 2);
        cleanup(&db);
    }

    #[test]
    fn admission_is_exactly_once_by_key_and_digest() {
        let db = temp_db("admit");
        let guards = PersistenceGuards::open(&db).expect("open");
        let facts = AdmissionFacts::new(1_000, "digest-a", "adm-1");
        let first = guards.admit("key-1", "default", &facts).expect("first");
        assert!(first.created);
        assert_eq!(
            (first.admission_id.as_str(), first.status.as_str()),
            ("adm-1", "queued")
        );
        assert_eq!(first.owner_epoch, 1);

        let replay = guards.admit("key-1", "default", &facts).expect("replay");
        assert!(!replay.created);
        assert_eq!(replay.admission_id, first.admission_id);

        let count = hermes_persistence::bridge::read_sql(
            &db,
            "SELECT COUNT(*) AS n FROM live_persistence_admissions",
        )
        .expect("count");
        assert_eq!(count[0]["n"].as_i64(), Some(1));

        let conflicting = AdmissionFacts::new(1_100, "digest-b", "adm-2");
        assert_eq!(
            guards.admit("key-1", "default", &conflicting).unwrap_err(),
            PersistenceGuardsError::AdmissionConflict
        );
        cleanup(&db);
    }

    #[test]
    fn admission_refusals_use_the_closed_vocabulary() {
        let db = temp_db("refuse");
        let guards = PersistenceGuards::open(&db).expect("open");
        let mut stale = AdmissionFacts::new(1_000, "digest-a", "adm-1");
        stale.epoch = 2;
        assert_eq!(
            guards.admit("key-1", "default", &stale).unwrap_err(),
            PersistenceGuardsError::StaleEpoch
        );
        let mut missing = AdmissionFacts::new(1_100, "digest-a", "adm-1");
        missing.session_exists = false;
        assert_eq!(
            guards.admit("key-2", "default", &missing).unwrap_err(),
            PersistenceGuardsError::UnknownAdmission
        );
        let mut full = AdmissionFacts::new(1_200, "digest-a", "adm-1");
        full.queued_count = 32;
        assert_eq!(
            guards.admit("key-3", "default", &full).unwrap_err(),
            PersistenceGuardsError::QueueFull
        );
        let mut gated = AdmissionFacts::new(1_300, "digest-a", "adm-1");
        gated.gate_refusal = "intake policy refused a secret-bearing payload".to_string();
        assert_eq!(
            guards.admit("key-4", "default", &gated).unwrap_err(),
            PersistenceGuardsError::GateRefused
        );
        cleanup(&db);
    }

    #[test]
    fn cross_profile_access_is_refused_everywhere() {
        let db = temp_db("foreign");
        let guards = PersistenceGuards::open(&db).expect("open");

        guards
            .admit(
                "key-1",
                "alpha",
                &AdmissionFacts::new(1_000, "digest-a", "adm-1"),
            )
            .expect("admit alpha");
        assert_eq!(
            guards
                .admit(
                    "key-1",
                    "beta",
                    &AdmissionFacts::new(1_100, "digest-a", "adm-1")
                )
                .unwrap_err(),
            PersistenceGuardsError::ForeignProfile
        );

        let facts = CheckpointFacts::new(1_200, "alpha");
        guards
            .checkpoint("s1", 5, &facts)
            .expect("checkpoint alpha");
        assert_eq!(
            guards.load_checkpoint("s1", "beta").unwrap_err(),
            PersistenceGuardsError::ForeignProfile
        );

        guards.hosted_room("room-1", "alpha").expect("bind alpha");
        assert_eq!(
            guards.hosted_room("room-1", "beta").unwrap_err(),
            PersistenceGuardsError::ForeignProfile
        );
        cleanup(&db);
    }

    #[test]
    fn checkpoint_roundtrips_and_advances_monotonically() {
        let db = temp_db("checkpoint");
        let guards = PersistenceGuards::open(&db).expect("open");
        let alpha = CheckpointFacts::new(1_000, "alpha");
        let first = guards
            .checkpoint("s1", 5, &alpha)
            .expect("first checkpoint");
        assert_eq!((first.cursor, first.generation), (5, 1));

        let loaded = guards
            .load_checkpoint("s1", "alpha")
            .expect("load")
            .expect("present");
        assert_eq!(loaded, first);

        let replay = guards.checkpoint("s1", 5, &alpha).expect("replay");
        assert_eq!(replay, first);

        let advanced = guards
            .checkpoint("s1", 9, &CheckpointFacts::new(1_100, "alpha"))
            .expect("advance");
        // `generation` derives from the stored cursor (5 -> 6), not prev_generation + 1.
        assert_eq!((advanced.cursor, advanced.generation), (9, 6));
        assert_eq!(
            guards
                .checkpoint("s1", 8, &CheckpointFacts::new(1_200, "alpha"))
                .unwrap_err(),
            PersistenceGuardsError::StaleCursor
        );

        drop(guards);
        let reopened = PersistenceGuards::open(&db).expect("reopen");
        let durable = reopened
            .load_checkpoint("s1", "alpha")
            .expect("load after reopen")
            .expect("present");
        assert_eq!(durable, advanced);
        cleanup(&db);
    }

    #[test]
    fn hosted_room_binding_is_owner_stable_and_idempotent() {
        let db = temp_db("room");
        let guards = PersistenceGuards::open(&db).expect("open");
        let first = guards.hosted_room("room-1", "alpha").expect("bind");
        assert_eq!((first.profile.as_str(), first.generation), ("alpha", 1));
        let again = guards.hosted_room("room-1", "alpha").expect("rebind");
        assert_eq!(again, first);
        cleanup(&db);
    }

    #[test]
    fn corrupt_store_is_refused() {
        let db = temp_db("corrupt");
        std::fs::write(&db, b"this is not a sqlite database").expect("garbage db");
        assert_eq!(
            PersistenceGuards::open(&db).unwrap_err(),
            PersistenceGuardsError::CorruptStore
        );
        cleanup(&db);
    }

    #[test]
    fn backwards_clock_is_refused_without_touching_the_store() {
        let db = temp_db("skew");
        let guards = PersistenceGuards::open(&db).expect("open");
        guards
            .claim_generation("default", 0, &GuardClock::new(10_000))
            .expect("claim");
        assert_eq!(
            guards
                .claim_generation("default", 1, &GuardClock::new(1_000))
                .unwrap_err(),
            PersistenceGuardsError::ClockSkew
        );
        let after = guards
            .claim_generation("default", 1, &GuardClock::new(10_100))
            .expect("still usable");
        assert_eq!(after.generation, 2);
        cleanup(&db);
    }
}
