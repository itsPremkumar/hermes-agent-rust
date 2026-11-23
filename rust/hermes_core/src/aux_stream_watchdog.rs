//! Pure auxiliary-stream watchdog decisions (F4).
//!
//! The CPU-bound, no-I/O decision layer behind `agent/auxiliary_stream_watchdog.py`'s
//! `ChatStreamWatchdog`: re-arm/heartbeat, fire classification, timeout wording, window
//! clamping and the post-stream "keep vs raise" decision. Every input is an injected fact —
//! no wall clock, sleep, thread, timer, socket, environment, filesystem, config loader or LLM
//! call. Nothing here arms or cancels a real timer, shuts down a socket or consumes a stream.
//!
//! # What is ported (with source citations)
//!
//! * [`rearm_deadline`] / [`rearm_needed`] — the pure slice of
//!   `ChatStreamWatchdog._rearm` (`agent/auxiliary_stream_watchdog.py:81-88`): the new deadline
//!   is `awake_seconds() + window`, and a timer is replaced only when none is pending or the new
//!   deadline is strictly earlier (the first token swaps the long first-token window for the
//!   short inter-chunk one). `_schedule`'s `threading.Timer` (`:90-94`) is deliberately absent.
//! * [`fire_remaining`] / [`fire_verdict`] — the pure classification of
//!   `_fire` (`:102-115`): a retired attempt (`_done`, no deadline or stale generation) does
//!   nothing; a positive remaining time reschedules; otherwise the stall has fired. The socket
//!   shutdown (`:113-115`) is a side effect and is not modelled.
//! * [`timeout_kind`] / [`timeout_message`] — `timeout_error` (`:124-134`): a zero-output stall
//!   is reported as a "no-progress timeout", a mid-stream stall as "stalled", with the exact
//!   wording and one-decimal formatting of the real `TimeoutError`.
//! * [`clamp_windows`] — the final clamp of `chat_stream_windows` (`:154-158`): a positive
//!   numeric request timeout bounds both the inter-chunk and first-token windows. Config/route
//!   resolution (`:144-153`) reads contextvars and config, so the resolved windows are injected.
//! * [`consume_verdict`] — the terminal-chunk rule of `consume_chat_stream` (`:179-180`): a fired
//!   watchdog raises only when `acc.finish_reason` is still absent; with a finish reason in hand
//!   the completed response and its billed usage are kept (teardown stall).
//! * [`watch_verdict`] / [`WatchFacts`] / [`WatchVerdict`] — the composed classification over all
//!   injected facts, in the same check order as the real methods.
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! * There is no standalone pure helper in the Python module: every ported rule is a pure slice
//!   of a real method above, with the clock, lock, timer and socket replaced by injected facts.
//!   `_stream_socket` (`:21-25`) and `_close_chunk_stream` (`:28-38`) are pure I/O dispatch and
//!   have no decision to port.
//! * `awake_seconds()` readings, `threading.Lock`, `threading.Timer`, the fenced release, the
//!   socket shutdown and the chunk iteration are side effects owned by the Python caller.
//! * Python's `f"{x:.1f}"` and Rust's `format!("{:.1}", x)` use the same round-half-to-even rule;
//!   fixtures stay in the exact subset where their output is byte-identical.
//! * Python `isinstance(timeout, (int, float))` also accepts a JSON bool; the injected
//!   `request_timeout` is an `Option<f64>`, so bool timeouts are out of scope.

use serde_json::Value;

/// `_AUX_STREAM_NO_PROGRESS_TIMEOUT_SECONDS` (`agent/auxiliary_client.py:405`).
pub const AUX_STREAM_NO_PROGRESS_TIMEOUT_SECONDS: f64 = 60.0;

/// `_fire`'s three-way outcome (`agent/auxiliary_stream_watchdog.py:102-115`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FireVerdict {
    /// `_done`, no deadline or a stale timer generation — the callback returns without acting.
    Retired,
    /// `remaining > 0` — the timer reschedules itself for the remainder.
    Reschedule,
    /// The deadline was reached: `fired = True` and the socket (in Python) is shut down.
    Fired,
}

impl FireVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Retired => "retired",
            Self::Reschedule => "reschedule",
            Self::Fired => "fired",
        }
    }
}

/// Pure clock slice of `_rearm` (`:84`): `awake_seconds() + window`.
pub fn rearm_deadline(now: f64, window: f64) -> f64 {
    now + window
}

/// Pure condition of `_rearm` (`:85`): replace the timer when none is pending, or when the new
/// deadline is strictly earlier than the previous one.
pub fn rearm_needed(
    timer_pending: bool,
    previous_deadline: Option<f64>,
    new_deadline: f64,
) -> bool {
    !timer_pending || matches!(previous_deadline, Some(previous) if new_deadline < previous)
}

/// Pure clock slice of `_fire` (`:108`): `deadline - now`. A missing deadline has no real
/// counterpart (the callback returns before computing `remaining`); the caller uses `0.0`.
pub fn fire_remaining(deadline: f64, now: f64) -> f64 {
    deadline - now
}

/// Pure classification of `_fire` (`:106-112`), in the real check order.
pub fn fire_verdict(
    done: bool,
    deadline: Option<f64>,
    generation: u64,
    timer_generation: u64,
    remaining: f64,
) -> FireVerdict {
    if done || deadline.is_none() || timer_generation != generation {
        return FireVerdict::Retired;
    }
    if remaining > 0.0 {
        FireVerdict::Reschedule
    } else {
        FireVerdict::Fired
    }
}

/// The two `TimeoutError` flavours of `timeout_error` (`:124-134`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeoutKind {
    /// No substantive chunk ever arrived (same-provider retry stays allowed).
    NoProgress,
    /// The stream went quiet after progress (straight to fallback).
    Stalled,
}

impl TimeoutKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoProgress => "no_progress",
            Self::Stalled => "stalled",
        }
    }
}

/// Pure branch of `timeout_error` (`:128`): `saw_progress` decides the error flavour.
pub fn timeout_kind(saw_progress: bool) -> TimeoutKind {
    if saw_progress {
        TimeoutKind::Stalled
    } else {
        TimeoutKind::NoProgress
    }
}

/// Pure wording of `timeout_error` (`:124-134`), with `elapsed = now - started`.
///
/// `first_token_window or 0` (Python) maps to `unwrap_or(0.0)` here; `None` and `0.0` both
/// format as `0.0` in the real f-string.
pub fn timeout_message(
    kind: TimeoutKind,
    first_token_window: Option<f64>,
    window: f64,
    elapsed: f64,
) -> String {
    match kind {
        TimeoutKind::NoProgress => format!(
            "Auxiliary chat stream produced no output within {:.1}s (no-progress timeout, {:.1}s elapsed)",
            first_token_window.unwrap_or(0.0),
            elapsed
        ),
        TimeoutKind::Stalled => format!(
            "Auxiliary chat stream stalled: no new output for {:.1}s ({:.1}s elapsed, timed out)",
            window, elapsed
        ),
    }
}

/// Pure final clamp of `chat_stream_windows` (`:154-158`).
///
/// Returns `(window, first_token_window)`. Only a strictly positive numeric request timeout
/// bounds the windows; `None` / non-positive leaves them untouched.
pub fn clamp_windows(
    window: f64,
    first_token_window: Option<f64>,
    request_timeout: Option<f64>,
) -> (f64, Option<f64>) {
    match request_timeout {
        Some(timeout) if timeout > 0.0 => (
            window.min(timeout),
            first_token_window.map(|first| first.min(timeout)),
        ),
        _ => (window, first_token_window),
    }
}

/// `consume_chat_stream`'s post-loop decision (`:179-180`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsumeVerdict {
    /// `fired and not acc.finish_reason` — the `TimeoutError` is raised outside the handler.
    RaiseTimeout,
    /// A fired watchdog with a finish reason is teardown: keep the response and billed usage.
    KeepResponse,
}

impl ConsumeVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RaiseTimeout => "raise_timeout",
            Self::KeepResponse => "keep_response",
        }
    }
}

/// Pure slice of the final `if watchdog.fired and not acc.finish_reason` (`:179`).
pub fn consume_verdict(fired: bool, finish_reason: bool) -> ConsumeVerdict {
    if fired && !finish_reason {
        ConsumeVerdict::RaiseTimeout
    } else {
        ConsumeVerdict::KeepResponse
    }
}

/// The full emitted verdict vocabulary of the watchdog slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchVerdict {
    /// `_fire` returned without acting (done / unarmed / stale generation).
    Retired,
    /// The deadline is still in the future; the timer reschedules (heartbeat).
    Reschedule,
    /// Fired, no finish reason, no progress — "no-progress timeout".
    NoProgress,
    /// Fired, no finish reason, progress seen — "stalled".
    Stalled,
    /// Fired but the terminal chunk arrived — keep the completed response.
    KeepResponse,
}

impl WatchVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Retired => "retired",
            Self::Reschedule => "reschedule",
            Self::NoProgress => "no_progress",
            Self::Stalled => "stalled",
            Self::KeepResponse => "keep_response",
        }
    }

    /// Only the two fired-without-finish-reason outcomes surface a `TimeoutError`.
    pub fn is_timeout(self) -> bool {
        matches!(self, Self::NoProgress | Self::Stalled)
    }
}

/// All injected facts for the pure watchdog decisions — the observed state of one fire tick,
/// plus the window inputs. No live objects.
#[derive(Debug, Clone, PartialEq)]
pub struct WatchFacts {
    /// `_done`: set by `finish()` or the fenced release.
    pub done: bool,
    /// `_deadline`: `None` means the watchdog was never armed.
    pub deadline: Option<f64>,
    /// `_generation`: the watchdog's current generation.
    pub generation: u64,
    /// The generation carried by the timer callback that is firing.
    pub timer_generation: u64,
    /// Injected `awake_seconds()` reading at the fire tick.
    pub now: f64,
    /// Whether a timer is currently pending (for the `_rearm` condition).
    pub timer_pending: bool,
    /// `_deadline` before the re-arm (for the `_rearm` condition).
    pub previous_deadline: Option<f64>,
    /// `_window`: the effective inter-chunk window.
    pub window: f64,
    /// `_first_token_window`: the effective silent-prefill window, if any.
    pub first_token_window: Option<f64>,
    /// `_started`: injected `awake_seconds()` reading at construction.
    pub started: f64,
    /// `_saw_progress`: whether any substantive chunk was fed.
    pub saw_progress: bool,
    /// `acc.finish_reason` truthiness at the end of the stream.
    pub finish_reason: bool,
    /// The request timeout used by `chat_stream_windows`' final clamp, if numeric and positive.
    pub request_timeout: Option<f64>,
}

impl WatchFacts {
    /// Parse injected facts from a JSON object. Numbers and counters are required; optional
    /// timestamps/windows mirror the Python `getattr(..., None)` reads.
    pub fn from_value(value: &Value) -> Option<Self> {
        let number = |key: &str| value.get(key)?.as_f64();
        let flag = |key: &str| value.get(key)?.as_bool();
        let uint = |key: &str| value.get(key)?.as_u64();
        Some(Self {
            done: flag("done")?,
            deadline: value.get("deadline").and_then(Value::as_f64),
            generation: uint("generation")?,
            timer_generation: uint("timer_generation")?,
            now: number("now")?,
            timer_pending: flag("timer_pending")?,
            previous_deadline: value.get("previous_deadline").and_then(Value::as_f64),
            window: number("window")?,
            first_token_window: value.get("first_token_window").and_then(Value::as_f64),
            started: number("started")?,
            saw_progress: flag("saw_progress")?,
            finish_reason: flag("finish_reason")?,
            request_timeout: value.get("request_timeout").and_then(Value::as_f64),
        })
    }
}

/// Composed pure classification of one watchdog observation.
///
/// Mirrors the real check order: `_fire` decides retired / reschedule / fired; only a fired
/// attempt reaches `consume_chat_stream`'s finish-reason guard, and `timeout_error` supplies
/// the no-progress versus stalled flavour.
pub fn watch_verdict(facts: &WatchFacts) -> WatchVerdict {
    let remaining = facts
        .deadline
        .map(|deadline| fire_remaining(deadline, facts.now))
        .unwrap_or(0.0);
    match fire_verdict(
        facts.done,
        facts.deadline,
        facts.generation,
        facts.timer_generation,
        remaining,
    ) {
        FireVerdict::Retired => WatchVerdict::Retired,
        FireVerdict::Reschedule => WatchVerdict::Reschedule,
        FireVerdict::Fired => match consume_verdict(true, facts.finish_reason) {
            ConsumeVerdict::KeepResponse => WatchVerdict::KeepResponse,
            ConsumeVerdict::RaiseTimeout => match timeout_kind(facts.saw_progress) {
                TimeoutKind::NoProgress => WatchVerdict::NoProgress,
                TimeoutKind::Stalled => WatchVerdict::Stalled,
            },
        },
    }
}
