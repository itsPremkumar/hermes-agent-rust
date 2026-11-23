//! Pure activity/inactivity classification for the turn-activity tracker (F4).
//!
//! The CPU-bound, no-I/O decision layer around `agent/activity_tracking.py`: provenance and
//! description binding, the generation bump on a real activity stamp, the terminal-compression
//! persist bypass, the durable-heartbeat rate limit and the post-turn label reset. Every input is
//! an injected fact — no wall/monotonic clock, sleep, thread, event, lock, environment, filesystem,
//! config loader, DB, agent or LLM call. Nothing here writes a heartbeat, touches a session store
//! or aborts a turn.
//!
//! # What is ported (with source citations)
//!
//! * [`bound_activity_description`] — literal port of `bound_activity_description`
//!   (`agent/session_activity.py:60-63`): strip, then clamp to [`ACTIVITY_DESCRIPTION_MAX`]
//!   code points with a trailing ellipsis. The port counts Unicode scalar values, as Python
//!   counts code points, so a multi-byte description cannot be split mid-character.
//! * [`normalize_activity_provenance`] / [`ActivityProvenance`] — literal port of
//!   `normalize_activity_provenance` (`session_activity.py:66-73`) and the `ActivityProvenance`
//!   enum (`:24-34`): trim, match a known value, else `Unknown`.
//! * [`is_terminal_compression_provenance`] — literal port of
//!   `is_terminal_compression_provenance` (`session_activity.py:55-57`), i.e. membership in
//!   `TERMINAL_COMPRESSION_PROVENANCES` (`:46-52`).
//! * [`persist_activity_due`] — the cadence gate of
//!   `ActivityTrackingMixin._persist_session_activity_if_due` (`activity_tracking.py:110-115`):
//!   `0.0` is the never-persisted sentinel that always writes; otherwise a delta strictly below
//!   [`SESSION_ACTIVITY_HEARTBEAT_MIN_INTERVAL_SECONDS`] is rate-limited.
//! * [`activity_verdict`] / [`ActivityVerdict`] — the composed heartbeat decision of
//!   `_persist_session_activity_if_due` (`:97-130`) and the force-persist branch of
//!   `_touch_activity` (`:83-89`): eligibility, terminal/forced bypass, cadence, write.
//! * [`touch_activity`] / [`TouchOutcome`] — the pure write slice of `_touch_activity`
//!   (`:63-73`): normalized provenance, bounded description, generation bump, abort-claim clear
//!   and the heartbeat verdict. `facts.now` is the injected wall-clock reading.
//! * [`build_activity_snapshot`] — literal port of `build_activity_snapshot`
//!   (`session_activity.py:97-118`), including its legacy alias keys. With `now` injected there
//!   is no clock read; `seconds_since_activity` is `round(clock - when, 1)` and is `None` without
//!   a last-activity stamp.
//! * [`labels_after_turn`] / [`ActivityLabels`] — the pure label slice of
//!   `_reset_activity_labels_after_turn` (`activity_tracking.py:132-154`): clear description and
//!   provenance to `UNKNOWN`, keep the timestamp, and only attempt the durable clear when a
//!   session id and a session store are present.
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! * Real clock/monotonic reads, the lazy activity lock, agent attribute mutation, the kanban
//!   heartbeat bridge, `os.environ` lookups, the DB `touch_activity` / `clear_activity_labels`
//!   callbacks, `call_off_event_loop` and logger emits: their observable outcomes are injected or
//!   returned as plain data, so no side effect is reproduced or faked.
//! * The stateful clock-drift accumulation of `AwakeIdleMeter.measure`
//!   (`session_activity.py:135-148`) is a watchdog concern already handled by `turn_liveness`;
//!   this module does not duplicate it.
//! * Python `round(x, 1)` uses round-half-to-even while Rust `f64::round` uses half-away-from-zero.
//!   Recorded cases avoid exact tenths ties, where the two agree.
//! * Python `str.strip()` and Rust `str::trim()` both trim Unicode whitespace but use slightly
//!   different character sets; fixtures stay in the ASCII-whitespace subset where both agree.

use serde_json::{Map, Value};

/// `ACTIVITY_DESCRIPTION_MAX` (`session_activity.py:15`).
pub const ACTIVITY_DESCRIPTION_MAX: usize = 120;
/// `SESSION_ACTIVITY_HEARTBEAT_MIN_INTERVAL_SECONDS` (`session_activity.py:21`).
pub const SESSION_ACTIVITY_HEARTBEAT_MIN_INTERVAL_SECONDS: f64 = 60.0;

/// `ActivityProvenance` (`session_activity.py:24-34`): the closed set of stamp sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityProvenance {
    Unknown,
    AgentCompression,
    AgentCompressionTimeout,
    AgentCompressionCooldown,
    AgentCompressionTurnhold,
}

impl ActivityProvenance {
    /// The enum's string value (`session_activity.py:27-34`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::AgentCompression => "agent.compression",
            Self::AgentCompressionTimeout => "agent.compression_timeout",
            Self::AgentCompressionCooldown => "agent.compression_cooldown",
            Self::AgentCompressionTurnhold => "agent.compression_turnhold",
        }
    }

    /// Membership in `TERMINAL_COMPRESSION_PROVENANCES` (`session_activity.py:46-52`).
    pub fn is_terminal_compression(self) -> bool {
        matches!(
            self,
            Self::AgentCompressionTimeout
                | Self::AgentCompressionCooldown
                | Self::AgentCompressionTurnhold
        )
    }
}

/// Literal port of `normalize_activity_provenance` (`session_activity.py:66-73`): trim, match a
/// known value, else `Unknown`. `None` and empty/whitespace-only text are `Unknown`.
pub fn normalize_activity_provenance(provenance: Option<&str>) -> ActivityProvenance {
    match provenance.unwrap_or("").trim() {
        "agent.compression" => ActivityProvenance::AgentCompression,
        "agent.compression_timeout" => ActivityProvenance::AgentCompressionTimeout,
        "agent.compression_cooldown" => ActivityProvenance::AgentCompressionCooldown,
        "agent.compression_turnhold" => ActivityProvenance::AgentCompressionTurnhold,
        _ => ActivityProvenance::Unknown,
    }
}

/// Literal port of `is_terminal_compression_provenance` (`session_activity.py:55-57`).
pub fn is_terminal_compression_provenance(provenance: Option<&str>) -> bool {
    normalize_activity_provenance(provenance).is_terminal_compression()
}

/// Literal port of `bound_activity_description` (`session_activity.py:60-63`).
///
/// `None` and empty text both become `""`; overlong text keeps the first
/// [`ACTIVITY_DESCRIPTION_MAX`] - 1 code points and appends `…`.
pub fn bound_activity_description(description: Option<&str>) -> String {
    let text = description.unwrap_or("").trim();
    if text.chars().count() <= ACTIVITY_DESCRIPTION_MAX {
        return text.to_string();
    }
    let mut bounded: String = text.chars().take(ACTIVITY_DESCRIPTION_MAX - 1).collect();
    bounded.push('…');
    bounded
}

/// Cadence gate of `_persist_session_activity_if_due` (`activity_tracking.py:110-115`).
///
/// A `last_persist_mono` of `0.0` (the never-persisted / reset sentinel) always writes through:
/// host uptime can itself be below the interval on a freshly booted VM. A clock regression is
/// inside the window and is therefore rate-limited, as in the Python strict-`<` comparison.
pub fn persist_activity_due(last_persist_mono: f64, now_mono: f64) -> bool {
    let within_window = last_persist_mono != 0.0
        && (now_mono - last_persist_mono) < SESSION_ACTIVITY_HEARTBEAT_MIN_INTERVAL_SECONDS;
    !within_window
}

/// The real heartbeat outcome vocabulary: `_persist_session_activity_if_due` (`:97-130`) plus
/// the force-persist branch of `_touch_activity` (`:83-89`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityVerdict {
    /// No session id or no session store — no durable heartbeat is attempted.
    NoSession,
    /// Inside the 60 s cadence — the write is skipped.
    RateLimited,
    /// The heartbeat is due — write it.
    Persist,
    /// `force_persist` or a terminal compression provenance reset the window; write through.
    ForcePersist,
}

impl ActivityVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoSession => "no_session",
            Self::RateLimited => "rate_limited",
            Self::Persist => "persist",
            Self::ForcePersist => "force_persist",
        }
    }

    /// Whether this decision reaches the durable activity projection.
    pub fn writes_durable(self) -> bool {
        matches!(self, Self::Persist | Self::ForcePersist)
    }

    /// Whether `_session_activity_last_persist_mono` is reset to `0.0` first (`:88`).
    pub fn resets_window(self) -> bool {
        self == Self::ForcePersist
    }
}

/// All injected facts for the pure activity decisions. The `*_present` flags replace the Python
/// `getattr(self, "session_id" | "_session_db", None)` truthiness checks; the two `now*` fields are
/// injected clock readings; the remaining fields are the current in-memory activity labels.
#[derive(Debug, Clone, PartialEq)]
pub struct ActivityFacts {
    pub generation: u64,
    pub description: Option<String>,
    pub provenance: Option<String>,
    pub force_persist: bool,
    pub session_id_present: bool,
    pub session_db_present: bool,
    pub last_persist_mono: f64,
    pub now_mono: f64,
    /// Injected `time.time()` reading for the stamp / snapshot.
    pub now: f64,
    pub last_activity_at: Option<f64>,
}

impl ActivityFacts {
    /// Parse injected facts from a JSON object. Missing optional keys default to the Python
    /// `getattr(..., default)` reads they replace; the three clock counters and `generation` are
    /// required. Numeric strings are accepted for `last_activity_at`, matching Python `float()`.
    pub fn from_value(value: &Value) -> Option<Self> {
        let number = |key: &str| value.get(key)?.as_f64();
        let flag = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
        let text = |key: &str| match value.get(key) {
            Some(Value::String(value)) => Some(value.clone()),
            _ => None,
        };
        let optional_number = |key: &str| match value.get(key) {
            None | Some(Value::Null) => None,
            Some(Value::Number(number)) => number.as_f64(),
            Some(Value::String(text)) => text.trim().parse::<f64>().ok(),
            Some(_) => None,
        };
        Some(Self {
            generation: value.get("generation")?.as_u64()?,
            description: text("description"),
            provenance: text("provenance"),
            force_persist: flag("force_persist"),
            session_id_present: flag("session_id_present"),
            session_db_present: flag("session_db_present"),
            last_persist_mono: number("last_persist_mono")?,
            now_mono: number("now_mono")?,
            now: number("now")?,
            last_activity_at: optional_number("last_activity_at"),
        })
    }
}

/// Composed heartbeat decision, mirroring `_persist_session_activity_if_due` (`:97-130`) and the
/// force-persist branch of `_touch_activity` (`:83-89`). Eligibility is checked first, then the
/// terminal/forced bypass (which resets the cadence window), then the rate limit.
pub fn activity_verdict(facts: &ActivityFacts) -> ActivityVerdict {
    if !facts.session_id_present || !facts.session_db_present {
        return ActivityVerdict::NoSession;
    }
    if facts.force_persist || is_terminal_compression_provenance(facts.provenance.as_deref()) {
        return ActivityVerdict::ForcePersist;
    }
    if !persist_activity_due(facts.last_persist_mono, facts.now_mono) {
        return ActivityVerdict::RateLimited;
    }
    ActivityVerdict::Persist
}

/// Pure write slice of `_touch_activity` (`activity_tracking.py:63-73, 83-89`).
#[derive(Debug, Clone, PartialEq)]
pub struct TouchOutcome {
    pub generation: u64,
    /// The injected `time.time()` reading the real method stamps as `_last_activity_ts`.
    pub activity_ts: f64,
    pub description: String,
    pub provenance: ActivityProvenance,
    /// The real method always clears `_turn_liveness_abort_claim` here (`:73`).
    pub abort_claim_cleared: bool,
    pub verdict: ActivityVerdict,
}

/// Pure write slice of `_touch_activity` (`activity_tracking.py:41-89`).
pub fn touch_activity(facts: &ActivityFacts) -> TouchOutcome {
    TouchOutcome {
        generation: facts.generation.saturating_add(1),
        activity_ts: facts.now,
        description: bound_activity_description(facts.description.as_deref()),
        provenance: normalize_activity_provenance(facts.provenance.as_deref()),
        abort_claim_cleared: true,
        verdict: activity_verdict(facts),
    }
}

/// Python `round(value, 1)` for the non-tie inputs the fixtures use (half-away-from-zero here,
/// half-to-even in Python).
fn round_tenths(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

fn nullable_number(value: Option<f64>) -> Value {
    match value {
        Some(value) => Value::from(value),
        None => Value::Null,
    }
}

/// Literal port of `build_activity_snapshot` (`session_activity.py:97-118`) with an injected
/// `now`, including its eight keys and the legacy aliases used by gateway/delegate readers.
pub fn build_activity_snapshot(facts: &ActivityFacts) -> Value {
    let description = bound_activity_description(facts.description.as_deref());
    let provenance = normalize_activity_provenance(facts.provenance.as_deref()).as_str();
    let seconds_since_activity = facts
        .last_activity_at
        .map(|when| round_tenths(facts.now - when));

    let mut snapshot = Map::new();
    snapshot.insert(
        "last_activity_at".to_string(),
        nullable_number(facts.last_activity_at),
    );
    snapshot.insert(
        "last_activity_description".to_string(),
        Value::from(description.as_str()),
    );
    snapshot.insert(
        "last_activity_provenance".to_string(),
        Value::from(provenance),
    );
    snapshot.insert(
        "seconds_since_activity".to_string(),
        nullable_number(seconds_since_activity),
    );
    snapshot.insert(
        "last_activity_ts".to_string(),
        nullable_number(facts.last_activity_at),
    );
    snapshot.insert(
        "last_activity_desc".to_string(),
        Value::from(description.as_str()),
    );
    snapshot.insert("description".to_string(), Value::from(description));
    snapshot.insert("provenance".to_string(), Value::from(provenance));
    Value::Object(snapshot)
}

/// Pure label slice of `_reset_activity_labels_after_turn` (`activity_tracking.py:132-154`).
#[derive(Debug, Clone, PartialEq)]
pub struct ActivityLabels {
    pub description: String,
    pub provenance: ActivityProvenance,
    /// `_last_activity_ts` is deliberately kept so idle/watchdog clocks stay continuous.
    pub activity_ts_kept: bool,
    /// The durable `clear_activity_labels` call is only attempted with a session and a store.
    pub durable_clear_needed: bool,
}

/// Pure label reset of `_reset_activity_labels_after_turn` (`activity_tracking.py:132-154`).
pub fn labels_after_turn(facts: &ActivityFacts) -> ActivityLabels {
    ActivityLabels {
        description: String::new(),
        provenance: ActivityProvenance::Unknown,
        activity_ts_kept: true,
        durable_clear_needed: facts.session_id_present && facts.session_db_present,
    }
}
