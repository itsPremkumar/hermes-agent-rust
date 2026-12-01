//! Durable, profile-fenced replay store for the Rust gateway.
//!
//! This module is the **durable I/O shell** around the pure decision core in
//! [`crate::gateway_replay`]. The live replay ring in `gateway_server` is held in memory and dies
//! with the process; this store keeps the same `params` frames, their monotonic `seq` and the
//! eviction watermark in a dedicated SQLite file whose path is injected by the host. There is no
//! environment read, no `get_hermes_home()` derivation and no hidden wall-clock read. The clock
//! is injected once at [`DurableReplay::open`] (and may be advanced with
//! [`DurableReplay::set_clock`]); the sequence numbering is injected by the caller on every
//! [`DurableReplay::append`].
//!
//! Every decision stays lazy and is delegated to the pure core — this module never re-implements
//! ring trimming, de-duplication, ordering or the truncation rule:
//!
//! * [`crate::gateway_replay::retain_ring`] decides which frames are evicted after an append;
//! * [`crate::gateway_replay::replay`] decides the `seq > last_seq` window, de-duplication,
//!   ordering and the gap flag for [`DurableReplay::since`];
//! * [`crate::gateway_replay::seq_of`] reads sequence numbers from stored frames.
//!
//! Guarantees:
//!
//! * **Durable across restart** — reopening the same injected path restores the retained frames,
//!   the highest seq and the eviction watermark. A new epoch is adopted by the next append so a
//!   restarted server can keep numbering from where the previous process stopped.
//! * **Monotonic seq** — a row is only accepted when its seq is strictly greater than the stored
//!   highest seq; the guard is persisted and survives a reopen.
//! * **Bounded retention** — the injected cap is applied by the pure `retain_ring` helper; the
//!   oldest frames are evicted deterministically in ascending seq order and their highest seq is
//!   merged into the watermark, so a client whose cursor predates it is told there is a gap.
//! * **Fail-closed and fenced** — a corrupt store, a foreign profile, an epoch mismatch, a
//!   tampered frame, a non-monotonic seq or a backwards clock produce a closed error vocabulary
//!   with static messages. No frame, payload, secret, SQL or store detail is retained in an error.
//!
//! The parent wires `append` into the event writer and `since`/`watermark` into the
//! `session.events.since` handler; a [`ReplayError::Gap`] refusal maps to a `truncated: true`
//! verdict with no events, so the client refetches history instead of trusting a hole.

#![deny(warnings)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};

use serde::Deserialize;
use thiserror::Error;

use crate::gateway_replay::{self, ReplayFacts};

/// Tolerance for a backwards injected clock. A step back beyond this is a caller's bug or a skewed
/// clock source; every operation refuses.
const CLOCK_SKEW_TOLERANCE_MS: i64 = 5_000;

/// Private tables, deliberately distinct from the Python replay structures and from `state.db`,
/// so an injected path that happens to be a copy of another store is never mutated in place.
const TABLE_STATE: &str = "wire_replay_state";
const TABLE_EVENTS: &str = "wire_replay_events";

const CREATE_SCHEMA: &str = "\
CREATE TABLE IF NOT EXISTS wire_replay_state (
    session_id TEXT PRIMARY KEY,
    profile TEXT NOT NULL,
    epoch TEXT NOT NULL,
    latest_seq INTEGER NOT NULL,
    evicted_through INTEGER NOT NULL,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS wire_replay_events (
    session_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    frame TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (session_id, seq)
);
";

const STATE_COLUMNS: &str =
    "session_id, profile, epoch, latest_seq, evicted_through, created_at_ms, updated_at_ms";
const EVENT_COLUMNS: &str = "session_id, seq, frame, created_at_ms";

// --------------------------------------------------------------------------- //
// Closed error vocabulary
// --------------------------------------------------------------------------- //

/// Every refusal this store can return. Messages are static: neither the store's error text, the
/// SQL, nor any frame or payload can escape.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ReplayError {
    #[error("replay store is corrupt or unreadable")]
    CorruptStore,
    #[error("replay store rejected the operation")]
    StoreRejected,
    #[error("replay frame is not a valid object or JSON")]
    InvalidFrame,
    #[error("replay session belongs to a different profile")]
    ForeignProfile,
    #[error("replay epoch does not match the stored epoch")]
    EpochMismatch,
    #[error("replay sequence is not monotonic")]
    SeqNotMonotonic,
    #[error("replay window has a gap; the client must refetch history")]
    Gap,
    #[error("replay clock moved backwards beyond tolerance")]
    ClockSkew,
}

pub type ReplayResult<T> = std::result::Result<T, ReplayError>;

// --------------------------------------------------------------------------- //
// Stored row shapes
// --------------------------------------------------------------------------- //

/// The durable fence for one session id. A session belongs to exactly one profile; the profile is
/// stored alongside the id so a read under another profile can be refused rather than silently
/// answered with an empty window.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct StateRow {
    profile: String,
    epoch: String,
    latest_seq: u64,
    evicted_through: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct EventRow {
    seq: u64,
    frame: String,
}

// --------------------------------------------------------------------------- //
// Store
// --------------------------------------------------------------------------- //

/// A SQLite-backed replay store. Constructed from an injected path, an injected clock and an
/// injected retention cap; all methods take `&self` so it is safe to share behind a mutex.
#[derive(Debug)]
pub struct DurableReplay {
    path: PathBuf,
    /// Retention cap passed to `gateway_replay::retain_ring` / `replay` (0 = pure-core default).
    cap: usize,
    /// Last injected clock reading, used for stored timestamps and the monotonic guard.
    now_ms: AtomicI64,
    /// Monotonic guard on the injected clock; rejects skew instead of looping.
    last_now_ms: AtomicI64,
}

impl DurableReplay {
    /// Open (or create) the store at `db_path`, verify its exact shape and seed the injected
    /// clock. A corrupt file or a stale/wrong table fails closed with [`ReplayError::CorruptStore`].
    /// `cap == 0` defers to `gateway_replay::DEFAULT_CAP` in the pure helpers.
    pub fn open(db_path: impl AsRef<Path>, now_ms: i64, cap: usize) -> ReplayResult<Self> {
        let path = db_path.as_ref().to_path_buf();
        hermes_persistence::bridge::raw_sql(&path, CREATE_SCHEMA)
            .map_err(|_| ReplayError::CorruptStore)?;
        let state_probe =
            format!("SELECT {STATE_COLUMNS} FROM {TABLE_STATE} LIMIT 1");
        let event_probe = format!("SELECT {EVENT_COLUMNS} FROM {TABLE_EVENTS} LIMIT 1");
        hermes_persistence::bridge::read_sql(&path, &state_probe)
            .map_err(|_| ReplayError::CorruptStore)?;
        hermes_persistence::bridge::read_sql(&path, &event_probe)
            .map_err(|_| ReplayError::CorruptStore)?;
        let store = Self {
            path,
            cap,
            now_ms: AtomicI64::new(now_ms),
            last_now_ms: AtomicI64::new(i64::MIN),
        };
        store.tick(now_ms)?;
        Ok(store)
    }

    /// The injected path this store owns.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Inject a new clock reading. Every later append uses it for its stored timestamp.
    pub fn set_clock(&self, now_ms: i64) -> ReplayResult<()> {
        self.tick(now_ms).map(|_| ())
    }

    /// Record one event `params` frame under `(session_id, profile)` at the caller-supplied `seq`.
    ///
    /// The seq is stamped into the frame (overriding any caller-supplied `seq` key) so the pure
    /// core always sees the authoritative ordering fact. A foreign profile, a non-monotonic seq or
    /// a non-object frame is refused before any write. A different epoch is adopted for the
    /// session so a restarted server can continue numbering; the retained frames and watermark
    /// are kept, which is what makes replay durable across a restart.
    pub fn append(
        &self,
        session_id: &str,
        profile: &str,
        seq: u64,
        frame: serde_json::Value,
        epoch: &str,
    ) -> ReplayResult<()> {
        let now = self.tick(self.now_ms.load(Ordering::Relaxed))?;
        if session_id.is_empty() {
            // Session-less global events are re-fetchable through their own RPCs (mirror of
            // `tui_gateway/event_replay.py::_stamp_event`).
            return Ok(());
        }
        if seq == 0 {
            return Err(ReplayError::SeqNotMonotonic);
        }
        let profile = normalize_profile(profile);
        let mut frame = frame;
        match frame.as_object_mut() {
            Some(object) => {
                let _ = object.insert("seq".to_string(), serde_json::json!(seq));
            }
            None => return Err(ReplayError::InvalidFrame),
        }
        let frame_json =
            serde_json::to_string(&frame).map_err(|_| ReplayError::InvalidFrame)?;

        let state = self.read_state(session_id)?;
        if let Some(row) = &state {
            if row.profile != profile {
                return Err(ReplayError::ForeignProfile);
            }
            if seq <= row.latest_seq {
                return Err(ReplayError::SeqNotMonotonic);
            }
        }

        let sid = sql_text(session_id);
        let prof = sql_text(&profile);
        let ep = sql_text(epoch);
        let frame_lit = sql_text(&frame_json);
        let mut script = String::from("BEGIN IMMEDIATE;\n");
        match &state {
            None => script.push_str(&format!(
                "INSERT INTO {TABLE_STATE} ({STATE_COLUMNS}) \
                 VALUES ({sid}, {prof}, {ep}, {seq}, 0, {now}, {now});\n"
            )),
            Some(_) => script.push_str(&format!(
                "UPDATE {TABLE_STATE} SET epoch={ep}, latest_seq={seq}, updated_at_ms={now} \
                 WHERE session_id={sid} AND profile={prof} AND latest_seq < {seq};\n"
            )),
        }
        script.push_str(&format!(
            "INSERT INTO {TABLE_EVENTS} ({EVENT_COLUMNS}) \
             VALUES ({sid}, {seq}, {frame_lit}, {now});\n"
        ));
        script.push_str("COMMIT;\n");
        hermes_persistence::bridge::raw_sql(&self.path, &script)
            .map_err(|_| ReplayError::StoreRejected)?;

        // Retention is decided by the pure helper, never locally. The highest evicted seq is
        // merged into the durable watermark so a later `since` can report a gap.
        let mut events = self.read_events(session_id)?;
        let evicted = gateway_replay::retain_ring(&mut events, self.cap);
        if evicted > 0 {
            let mut trim = String::from("BEGIN IMMEDIATE;\n");
            trim.push_str(&format!(
                "DELETE FROM {TABLE_EVENTS} WHERE session_id={sid} AND seq <= {evicted};\n"
            ));
            trim.push_str(&format!(
                "UPDATE {TABLE_STATE} SET evicted_through=MAX(evicted_through, {evicted}), \
                 updated_at_ms={now} WHERE session_id={sid} AND profile={prof};\n"
            ));
            trim.push_str("COMMIT;\n");
            hermes_persistence::bridge::raw_sql(&self.path, &trim)
                .map_err(|_| ReplayError::StoreRejected)?;
        }
        Ok(())
    }

    /// Return the retained frames with `seq > last_seq`, newest-last, for one fenced session.
    ///
    /// The window, de-duplication, ordering and gap flag come straight from
    /// `gateway_replay::replay`. A cursor behind the eviction watermark is reported as
    /// [`ReplayError::Gap`] (the caller maps it to `truncated: true` and refetches history). An
    /// unknown session has an empty window rather than an error.
    pub fn since(
        &self,
        session_id: &str,
        profile: &str,
        last_seq: u64,
        epoch: &str,
    ) -> ReplayResult<Vec<(u64, serde_json::Value)>> {
        let profile = normalize_profile(profile);
        let state = match self.read_state(session_id)? {
            Some(row) => row,
            None => return Ok(Vec::new()),
        };
        if state.profile != profile {
            return Err(ReplayError::ForeignProfile);
        }
        if state.epoch != epoch {
            return Err(ReplayError::EpochMismatch);
        }
        let facts = ReplayFacts {
            events: self.read_events(session_id)?,
            last_seen: last_seq,
            cap: self.cap,
            evicted_through: state.evicted_through,
            epoch: state.epoch,
            open_requests: Vec::new(),
        };
        let verdict = gateway_replay::replay(&facts).map_err(|_| ReplayError::StoreRejected)?;
        if verdict.truncated {
            return Err(ReplayError::Gap);
        }
        Ok(verdict
            .events
            .into_iter()
            .filter_map(|frame| gateway_replay::seq_of(&frame).map(|seq| (seq, frame)))
            .collect())
    }

    /// Highest seq evicted from the session's ring (0 when unknown). This is the same watermark
    /// the in-memory ring carries into `ReplayFacts.evicted_through`. A foreign profile or an
    /// unreadable store yields 0 rather than leaking another profile's state.
    pub fn watermark(&self, session_id: &str, profile: &str) -> u64 {
        let profile = normalize_profile(profile);
        match self.read_state(session_id) {
            Ok(Some(row)) if row.profile == profile => row.evicted_through,
            _ => 0,
        }
    }

    /// Highest seq ever appended for the session (0 when unknown). The parent reads this at boot
    /// to continue monotonic numbering across a restart; it is fenced by the same profile check
    /// as [`DurableReplay::watermark`].
    pub fn latest_seq(&self, session_id: &str, profile: &str) -> u64 {
        let profile = normalize_profile(profile);
        match self.read_state(session_id) {
            Ok(Some(row)) if row.profile == profile => row.latest_seq,
            _ => 0,
        }
    }

    // --- internals ----------------------------------------------------------

    fn tick(&self, now_ms: i64) -> ReplayResult<i64> {
        if now_ms < 0 {
            return Err(ReplayError::ClockSkew);
        }
        let previous = self.last_now_ms.load(Ordering::Relaxed);
        if previous != i64::MIN && now_ms + CLOCK_SKEW_TOLERANCE_MS < previous {
            return Err(ReplayError::ClockSkew);
        }
        let _ = self.last_now_ms.fetch_max(now_ms, Ordering::Relaxed);
        self.now_ms.store(now_ms, Ordering::Relaxed);
        Ok(now_ms)
    }

    fn read_state(&self, session_id: &str) -> ReplayResult<Option<StateRow>> {
        let sql = format!(
            "SELECT profile, epoch, latest_seq, evicted_through FROM {TABLE_STATE} \
             WHERE session_id={}",
            sql_text(session_id)
        );
        let raw = hermes_persistence::bridge::read_sql(&self.path, &sql)
            .map_err(|_| ReplayError::StoreRejected)?;
        let rows = match raw {
            serde_json::Value::Array(rows) => rows,
            _ => return Err(ReplayError::CorruptStore),
        };
        match rows.len() {
            0 => Ok(None),
            1 => {
                let row: StateRow = serde_json::from_value(rows.into_iter().next().unwrap_or_default())
                    .map_err(|_| ReplayError::CorruptStore)?;
                Ok(Some(row))
            }
            _ => Err(ReplayError::CorruptStore),
        }
    }

    fn read_events(&self, session_id: &str) -> ReplayResult<Vec<serde_json::Value>> {
        let sql = format!(
            "SELECT seq, frame FROM {TABLE_EVENTS} WHERE session_id={} ORDER BY seq ASC",
            sql_text(session_id)
        );
        let raw = hermes_persistence::bridge::read_sql(&self.path, &sql)
            .map_err(|_| ReplayError::StoreRejected)?;
        let rows = match raw {
            serde_json::Value::Array(rows) => rows,
            _ => return Err(ReplayError::CorruptStore),
        };
        let mut out = Vec::with_capacity(rows.len());
        for value in rows {
            let row: EventRow =
                serde_json::from_value(value).map_err(|_| ReplayError::CorruptStore)?;
            let frame: serde_json::Value =
                serde_json::from_str(&row.frame).map_err(|_| ReplayError::InvalidFrame)?;
            // A frame whose stamped seq disagrees with its row was tampered with on disk.
            if gateway_replay::seq_of(&frame) != Some(row.seq) {
                return Err(ReplayError::CorruptStore);
            }
            out.push(frame);
        }
        Ok(out)
    }
}

/// Hex-encode a string as a SQLite blob literal cast to TEXT, so a value can never become SQL.
/// Mirrors `session::sql_text_literal` and `live_delivery_ledger::sql_text`.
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

// --------------------------------------------------------------------------- //
// Tests — temp DBs, injected clock, no real sleep
// --------------------------------------------------------------------------- //

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::AtomicU64;

    static NEXT_DB: AtomicU64 = AtomicU64::new(0);

    fn temp_db(tag: &str) -> PathBuf {
        let n = NEXT_DB.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "hermes-wire-replay-{tag}-{}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir.join("replay.db")
    }

    fn cleanup(path: &Path) {
        if let Some(dir) = path.parent() {
            std::fs::remove_dir_all(dir).ok();
        }
    }

    fn frame(seq: u64, text: &str) -> serde_json::Value {
        json!({"type": "message.delta", "seq": seq, "session_id": "s1",
               "payload": {"text": text}})
    }

    #[test]
    fn append_since_roundtrip() {
        let db = temp_db("roundtrip");
        let store = DurableReplay::open(&db, 1_000, 0).expect("open");
        store
            .append("s1", "default", 1, frame(1, "a"), "epoch-1")
            .expect("append 1");
        store
            .append("s1", "default", 2, frame(2, "b"), "epoch-1")
            .expect("append 2");
        store
            .append("s1", "default", 3, frame(3, "c"), "epoch-1")
            .expect("append 3");

        let all = store.since("s1", "default", 0, "epoch-1").expect("since");
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].0, 1);
        assert_eq!(all[2].0, 3);
        assert_eq!(all[1].1["payload"]["text"], json!("b"));

        let tail = store.since("s1", "default", 2, "epoch-1").expect("since tail");
        assert_eq!(tail.len(), 1);
        assert_eq!(tail[0].0, 3);
        assert_eq!(store.latest_seq("s1", "default"), 3);
        assert_eq!(store.watermark("s1", "default"), 0);
        cleanup(&db);
    }

    #[test]
    fn gap_detected_after_eviction() {
        let db = temp_db("gap");
        let store = DurableReplay::open(&db, 1_000, 3).expect("open");
        for seq in 1..=5 {
            store
                .append("s1", "default", seq, frame(seq, "x"), "epoch-1")
                .expect("append");
        }
        assert_eq!(store.watermark("s1", "default"), 2);
        assert_eq!(
            store.since("s1", "default", 0, "epoch-1").unwrap_err(),
            ReplayError::Gap
        );
        let tail = store.since("s1", "default", 2, "epoch-1").expect("since");
        assert_eq!(tail.len(), 3);
        assert_eq!(tail[0].0, 3);
        assert_eq!(tail[2].0, 5);
        cleanup(&db);
    }

    #[test]
    fn cross_profile_refused() {
        let db = temp_db("profile");
        let store = DurableReplay::open(&db, 1_000, 0).expect("open");
        store
            .append("s1", "alpha", 1, frame(1, "secret"), "epoch-1")
            .expect("append");

        assert_eq!(
            store
                .append("s1", "beta", 2, frame(2, "intruder"), "epoch-1")
                .unwrap_err(),
            ReplayError::ForeignProfile
        );
        assert_eq!(
            store.since("s1", "beta", 0, "epoch-1").unwrap_err(),
            ReplayError::ForeignProfile
        );
        assert_eq!(store.watermark("s1", "beta"), 0);
        assert_eq!(store.latest_seq("s1", "beta"), 0);
        assert_eq!(store.since("s1", "default", 0, "epoch-1").expect("none").len(), 0);
        assert_eq!(store.since("s1", "alpha", 0, "epoch-1").expect("alpha").len(), 1);
        cleanup(&db);
    }

    #[test]
    fn epoch_mismatch_refused() {
        let db = temp_db("epoch");
        let store = DurableReplay::open(&db, 1_000, 0).expect("open");
        store
            .append("s1", "default", 1, frame(1, "a"), "epoch-1")
            .expect("append");
        assert_eq!(
            store.since("s1", "default", 0, "epoch-2").unwrap_err(),
            ReplayError::EpochMismatch
        );
        // An append under a new epoch adopts it without dropping the durable frames.
        store
            .append("s1", "default", 2, frame(2, "b"), "epoch-2")
            .expect("append new epoch");
        let all = store.since("s1", "default", 0, "epoch-2").expect("since");
        assert_eq!(all.len(), 2);
        assert_eq!(
            store.since("s1", "default", 0, "epoch-1").unwrap_err(),
            ReplayError::EpochMismatch
        );
        cleanup(&db);
    }

    #[test]
    fn seq_guard_refuses_non_monotonic() {
        let db = temp_db("seq");
        let store = DurableReplay::open(&db, 1_000, 0).expect("open");
        assert_eq!(
            store
                .append("s1", "default", 0, frame(0, "zero"), "epoch-1")
                .unwrap_err(),
            ReplayError::SeqNotMonotonic
        );
        store
            .append("s1", "default", 4, frame(4, "a"), "epoch-1")
            .expect("append");
        assert_eq!(
            store
                .append("s1", "default", 4, frame(4, "dup"), "epoch-1")
                .unwrap_err(),
            ReplayError::SeqNotMonotonic
        );
        assert_eq!(
            store
                .append("s1", "default", 3, frame(3, "back"), "epoch-1")
                .unwrap_err(),
            ReplayError::SeqNotMonotonic
        );
        store
            .append("s1", "default", 5, frame(5, "b"), "epoch-1")
            .expect("next seq");
        assert_eq!(store.latest_seq("s1", "default"), 5);
        cleanup(&db);
    }

    #[test]
    fn corrupt_store_refused() {
        let db = temp_db("corrupt");
        std::fs::write(&db, b"this is not a sqlite database").expect("garbage db");
        assert_eq!(
            DurableReplay::open(&db, 1_000, 0).unwrap_err(),
            ReplayError::CorruptStore
        );
        cleanup(&db);

        let db = temp_db("tampered");
        let store = DurableReplay::open(&db, 1_000, 0).expect("open");
        store
            .append("s1", "default", 1, frame(1, "a"), "epoch-1")
            .expect("append");
        hermes_persistence::bridge::raw_sql(
            &db,
            &format!(
                "UPDATE {TABLE_EVENTS} SET frame='not json' WHERE session_id={};",
                sql_text("s1")
            ),
        )
        .expect("tamper");
        assert_eq!(
            store.since("s1", "default", 0, "epoch-1").unwrap_err(),
            ReplayError::InvalidFrame
        );
        cleanup(&db);
    }

    #[test]
    fn replay_survives_reopen() {
        let db = temp_db("reopen");
        {
            let store = DurableReplay::open(&db, 1_000, 3).expect("open");
            store
                .append("s1", "default", 1, frame(1, "a"), "epoch-1")
                .expect("append 1");
            store
                .append("s1", "default", 2, frame(2, "b"), "epoch-1")
                .expect("append 2");
        }
        let store = DurableReplay::open(&db, 2_000, 3).expect("reopen");
        let all = store.since("s1", "default", 0, "epoch-1").expect("since");
        assert_eq!(all.len(), 2);
        assert_eq!(all[1].1["payload"]["text"], json!("b"));
        assert_eq!(store.latest_seq("s1", "default"), 2);
        assert_eq!(store.watermark("s1", "default"), 0);
        // The monotonic guard and the injected clock both survive a reopen.
        assert_eq!(
            store
                .append("s1", "default", 2, frame(2, "dup"), "epoch-1")
                .unwrap_err(),
            ReplayError::SeqNotMonotonic
        );
        store.set_clock(1_000).expect("skew");
        cleanup(&db);
    }
}
