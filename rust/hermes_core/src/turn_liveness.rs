//! Pure turn-liveness decisions (F4).
//!
//! The CPU-bound, no-I/O decision layer around the agent's liveness watchdog: config
//! validation, clamp, sample idle and the per-poll classification. Every input is an
//! injected fact — no wall clock, sleep, thread, event, environment, filesystem, config
//! loader, agent or LLM call. Nothing here runs a watchdog or aborts a turn.
//!
//! # What is ported (with source citations)
//!
//! * [`resolve_finite_seconds`] — literal port of
//!   `agent/turn_liveness.py::_resolve_finite_seconds` (`:44-57`): coerce one duration knob
//!   with `float(raw)`, rejecting typos / NaN / Inf and returning the default. The `key`
//!   argument of the Python function exists only for its warning log; logging is a side
//!   effect, so the port keeps the value decision and drops the log.
//! * [`resolve_turn_liveness_settings`] — literal port of
//!   `agent/turn_liveness.py::resolve_turn_liveness_settings` (`:60-87`): resolve
//!   `(timeout_s, poll_s)`, opt out with `None` when `timeout_s <= 0`, and fall back to the
//!   default poll when it is non-positive. Non-dict `agent` / `turn_liveness` sections are
//!   treated as empty, exactly as the Python `isinstance` guards do.
//! * [`effective_poll_s`] — the constructor clamp at `turn_liveness.py:107`
//!   (`max(MIN_TURN_LIVENESS_POLL_S, float(poll_s))`).
//! * [`sample_activity`] / [`ActivitySnapshot`] — the pure slice of
//!   `TurnLivenessWatchdog._sample` (`turn_liveness.py:150-157`): the snapshot and
//!   `idle_seconds = 0.0 if activity_ts is None else max(0.0, now - activity_ts)`.
//! * [`awake_idle_seconds`] — the pure clamp at the end of
//!   `agent/session_activity.py::AwakeIdleMeter.measure` (`:149`):
//!   `max(0.0, idle_seconds - asleep_credit_s)`.
//! * [`should_surface_stall`] — the per-generation rate-limit of
//!   `TurnLivenessWatchdog._surface_stall` (`turn_liveness.py:208-211`).
//! * [`liveness_verdict`] / [`LivenessVerdict`] — the pure classification of
//!   `TurnLivenessWatchdog._tick` (`turn_liveness.py:123-148`): stop-event finish, inactive
//!   turn, awake-idle below timeout (keep polling), vetoed abort (keep polling) and
//!   committed abort, plus the `timeout_s is None` opt-out (the watchdog is not constructed
//!   at `agent/turn_facade_lease.py:77`). [`LivenessVerdict::tick_continues`] mirrors
//!   `_tick`'s `False` (finished) versus `None` (still scheduled) return value.
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! * Warning logs (`_warn_invalid_value`, the two `_surface_*` emitters) and the UI warning /
//!   metrics side effects are not modelled; only the value decisions are.
//! * The stateful clock-drift accumulation inside `AwakeIdleMeter.measure`
//!   (`session_activity.py:135-148`) needs real `time.time()` / `time.monotonic()` readings.
//!   Its already-clamped sleep credit is injected as a fact; the pure final clamp at `:149`
//!   is ported.
//! * `commit_abort` revalidates the `(generation, activity_ts)` under the activity lock in
//!   Python (`turn_liveness.py:132-141`). Its boolean result is injected; the lock, the
//!   callback and the lease/TTL side effects are not.
//! * Python `float()` accepts some numeric strings Rust's `parse::<f64>` rejects (digit
//!   separators, `Infinity` spellings). Fixtures stay in the strict subset where both agree.

use serde_json::Value;

/// `DEFAULT_TURN_LIVENESS_TIMEOUT_S` (`turn_liveness.py:23`).
pub const DEFAULT_TURN_LIVENESS_TIMEOUT_S: f64 = 600.0;
/// `DEFAULT_TURN_LIVENESS_POLL_S` (`turn_liveness.py:24`).
pub const DEFAULT_TURN_LIVENESS_POLL_S: f64 = 15.0;
/// `MIN_TURN_LIVENESS_POLL_S` (`turn_liveness.py:25`).
pub const MIN_TURN_LIVENESS_POLL_S: f64 = 0.01;

/// `_CONFIG_TIMEOUT_KEY` (`turn_liveness.py:27`).
pub const CONFIG_TIMEOUT_KEY: &str = "agent.turn_liveness.timeout_s";
/// `_CONFIG_POLL_KEY` (`turn_liveness.py:28`).
pub const CONFIG_POLL_KEY: &str = "agent.turn_liveness.poll_s";

/// Literal port of `_resolve_finite_seconds` (`turn_liveness.py:44-57`).
///
/// `None`, arrays, objects, typos and non-finite numbers/strings all return `default`.
/// JSON booleans follow Python `float(True) == 1.0` / `float(False) == 0.0`.
pub fn resolve_finite_seconds(raw: &Value, default: f64) -> f64 {
    let value = match raw {
        Value::Number(number) => match number.as_f64() {
            Some(value) => value,
            None => return default,
        },
        Value::String(text) => match text.trim().parse::<f64>() {
            Ok(value) => value,
            Err(_) => return default,
        },
        Value::Bool(true) => 1.0,
        Value::Bool(false) => 0.0,
        _ => return default,
    };
    if value.is_finite() { value } else { default }
}

/// Resolved `(timeout_s, poll_s)` — the return of `resolve_turn_liveness_settings`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LivenessSettings {
    /// `None` is the documented opt-out (`timeout_s <= 0`).
    pub timeout_s: Option<f64>,
    pub poll_s: f64,
}

/// Literal port of `resolve_turn_liveness_settings` (`turn_liveness.py:60-87`).
///
/// `config` is the injected already-loaded config tree; no config file is read. The
/// `raw_section is not None and not isinstance(raw_section, dict)` warning at `:71-72` is
/// dropped with the rest of the logging — it does not affect the returned values.
pub fn resolve_turn_liveness_settings(config: Option<&Value>) -> LivenessSettings {
    let section = config
        .and_then(|tree| tree.get("agent"))
        .filter(|agent| agent.is_object())
        .and_then(|agent| agent.get("turn_liveness"))
        .filter(|section| section.is_object());

    let timeout_s = section
        .and_then(|section| section.get("timeout_s"))
        .map(|raw| resolve_finite_seconds(raw, DEFAULT_TURN_LIVENESS_TIMEOUT_S))
        .unwrap_or(DEFAULT_TURN_LIVENESS_TIMEOUT_S);
    let poll_s = section
        .and_then(|section| section.get("poll_s"))
        .map(|raw| resolve_finite_seconds(raw, DEFAULT_TURN_LIVENESS_POLL_S))
        .unwrap_or(DEFAULT_TURN_LIVENESS_POLL_S);

    let poll_s = if poll_s <= 0.0 {
        DEFAULT_TURN_LIVENESS_POLL_S
    } else {
        poll_s
    };
    LivenessSettings {
        timeout_s: (timeout_s > 0.0).then_some(timeout_s),
        poll_s,
    }
}

/// Constructor clamp at `turn_liveness.py:107`: `max(MIN, poll_s)`.
pub fn effective_poll_s(poll_s: f64) -> f64 {
    poll_s.max(MIN_TURN_LIVENESS_POLL_S)
}

/// Port of `ActivitySnapshot` (`turn_liveness.py:31-38`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ActivitySnapshot {
    pub generation: u64,
    pub activity_ts: Option<f64>,
    pub idle_seconds: f64,
}

/// Pure clock slice of `TurnLivenessWatchdog._sample` (`turn_liveness.py:150-157`).
///
/// `now` is the injected `time.time()` reading; no clock is read here. A missing activity
/// stamp means "fresh" (idle zero), and a clock regression is clamped to zero.
pub fn sample_activity(generation: u64, activity_ts: Option<f64>, now: f64) -> ActivitySnapshot {
    let idle_seconds = match activity_ts {
        Some(activity_ts) => (now - activity_ts).max(0.0),
        None => 0.0,
    };
    ActivitySnapshot {
        generation,
        activity_ts,
        idle_seconds,
    }
}

/// Pure clamp of `AwakeIdleMeter.measure` (`session_activity.py:149`).
///
/// `asleep_credit_s` is the already-clamped host-sleep credit observed between polls; only
/// the subtraction and clamp are reproduced here.
pub fn awake_idle_seconds(idle_seconds: f64, asleep_credit_s: f64) -> f64 {
    (idle_seconds - asleep_credit_s).max(0.0)
}

/// Rate-limit of `_surface_stall` (`turn_liveness.py:208-211`): surface once per generation.
pub fn should_surface_stall(generation: u64, last_surfaced_generation: Option<u64>) -> bool {
    last_surfaced_generation != Some(generation)
}

/// The real outcome vocabulary of the liveness slice: `_tick` (`turn_liveness.py:123-148`)
/// plus the opt-out that prevents the watchdog from being built (`turn_facade_lease.py:77`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LivenessVerdict {
    /// `timeout_s <= 0` resolved to `None`; no watchdog is constructed.
    Disabled,
    /// `_stop_event.is_set()` — `_tick` returns `False` (`:125-126`).
    Stopped,
    /// `_sample()` returned `None` because the turn is no longer active (`:128-129`).
    Inactive,
    /// Awake idle is below the timeout — `_tick` returns `None`, keep polling (`:130-131`).
    Continuing,
    /// `commit_abort(...)` returned `False` — vetoed; `_tick` returns `None` (`:141-142`).
    Vetoed,
    /// `commit_abort(...)` succeeded; lease renewal is stopped and the abort surfaced
    /// (`:143-148`) — `_tick` returns `False`.
    Aborted,
}

impl LivenessVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Stopped => "stopped",
            Self::Inactive => "inactive",
            Self::Continuing => "continuing",
            Self::Vetoed => "vetoed",
            Self::Aborted => "aborted",
        }
    }

    /// `_tick`'s return: `False` ends the watchdog; `None` leaves it scheduled.
    pub fn tick_continues(self) -> bool {
        matches!(self, Self::Continuing | Self::Vetoed)
    }
}

/// All injected facts for the pure liveness decisions.
///
/// This is the observed state of one poll: the resolved settings, the injected clock and
/// activity facts, the sleep credit and the commit result — no live objects.
#[derive(Debug, Clone, PartialEq)]
pub struct LivenessFacts {
    pub timeout_s: Option<f64>,
    pub poll_s: f64,
    pub stop_requested: bool,
    pub turn_active: bool,
    pub now: f64,
    pub activity_ts: Option<f64>,
    pub generation: u64,
    pub asleep_credit_s: f64,
    pub commit_abort_succeeds: bool,
    pub last_surfaced_generation: Option<u64>,
}

impl LivenessFacts {
    /// Parse injected facts from a JSON object. `now`, `poll_s` and `generation` are
    /// required; the remaining flags/counters default to off/zero/empty like the Python
    /// `getattr(..., default)` reads they replace.
    pub fn from_value(value: &Value) -> Option<Self> {
        let number = |key: &str| value.get(key)?.as_f64();
        let flag = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
        Some(Self {
            timeout_s: value.get("timeout_s").and_then(Value::as_f64),
            poll_s: number("poll_s")?,
            stop_requested: flag("stop_requested"),
            turn_active: flag("turn_active"),
            now: number("now")?,
            activity_ts: value.get("activity_ts").and_then(Value::as_f64),
            generation: value.get("generation")?.as_u64()?,
            asleep_credit_s: value
                .get("asleep_credit_s")
                .and_then(Value::as_f64)
                .unwrap_or(0.0),
            commit_abort_succeeds: flag("commit_abort_succeeds"),
            last_surfaced_generation: value
                .get("last_surfaced_generation")
                .and_then(Value::as_u64),
        })
    }
}

/// Pure classification of one poll, mirroring `_tick` (`turn_liveness.py:123-148`).
///
/// The check order is the real one: opt-out, stop event, inactive turn, then the awake-idle
/// timeout comparison (strict `<`, so exactly at the timeout is a stall), then the abort
/// commit result. Side-effectful surfaces, the interrupt publication and the metrics call
/// are deliberately outside this function.
pub fn liveness_verdict(facts: &LivenessFacts) -> LivenessVerdict {
    let Some(timeout_s) = facts.timeout_s else {
        return LivenessVerdict::Disabled;
    };
    if facts.stop_requested {
        return LivenessVerdict::Stopped;
    }
    if !facts.turn_active {
        return LivenessVerdict::Inactive;
    }
    let snapshot = sample_activity(facts.generation, facts.activity_ts, facts.now);
    let awake = awake_idle_seconds(snapshot.idle_seconds, facts.asleep_credit_s);
    if awake < timeout_s {
        return LivenessVerdict::Continuing;
    }
    if facts.commit_abort_succeeds {
        LivenessVerdict::Aborted
    } else {
        LivenessVerdict::Vetoed
    }
}
