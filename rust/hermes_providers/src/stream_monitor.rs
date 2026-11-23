//! Pure stream-monitor decisions — the port of the decision cores in
//! `agent/chat_completion_stream_monitor.py::StreamingWaitMonitor` (lines 38-206,
//! 293-294) plus the two genuinely pure helpers that file calls:
//! `agent/local_prompt_progress.py::prompt_progress_percent` (66-75) and
//! `agent/chat_completion_wait_notice.py` (`_near_deadline`, `WaitNoticeState.should_emit`).
//!
//! The Python methods read `time.time()`, mutate agent/monitor objects, emit notices and
//! touch activity. This module extracts ONLY their classification: every impure input
//! (now, chunk time, progress payload, local-load probe result, attempt bookkeeping,
//! worker presence) is injected through [`MonitorFacts`], and every outcome is returned
//! as a [`MonitorVerdict`] (optionally with the post-decision state). No clock, sleep,
//! thread, env, fs or network is read. Verified byte-for-byte against
//! `migration/fixtures/stream_monitor.json`.

use serde_json::Value;

/// `chat_completion_stream_monitor.py:22`.
pub const STALE_ABANDON_KILLS: i32 = 3;
/// `_show_prompt_progress`: `now - state["t"] > 60.0` (line 163).
pub const PROMPT_PROGRESS_MAX_AGE_SECS: f64 = 60.0;
/// `_show_prompt_progress` / `_poll_local_load_notice`: `< 1.0` poll gate (lines 163, 127).
pub const PROMPT_PROGRESS_POLL_GATE_SECS: f64 = 1.0;
/// `_poll_local_load_notice`: `now - last_chunk < 2.0` gate (line 127).
pub const LOCAL_LOAD_QUIET_GATE_SECS: f64 = 2.0;
/// `_heartbeat`: `waiting_secs >= 60.0` notice threshold (line 191).
pub const HEARTBEAT_NOTICE_SECS: f64 = 60.0;
/// `chat_completion_wait_notice.py:14`.
pub const NEAR_DEADLINE_SECS: f64 = 15.0;
/// `_poll_local_load_notice`: `load_notice_misses >= 3` clears the line (line 141).
pub const LOCAL_LOAD_MISS_LIMIT: i32 = 3;

/// `state` in `_show_prompt_progress` (line 153): its timestamp and the
/// `prompt_progress` payload. `progress = None` is Python's `None`.
#[derive(Debug, Clone, PartialEq)]
pub struct PromptProgressFacts {
    pub at_secs: f64,
    pub progress: Option<Value>,
}

/// `phase` in `chat_completion_wait_notice.py:21-30` / `_heartbeat:197`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitPhase {
    FirstChunk,
    PostChunk,
}

impl WaitPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            WaitPhase::FirstChunk => "first_chunk",
            WaitPhase::PostChunk => "post_chunk",
        }
    }
}

/// `WaitNoticeState` fields read by `should_emit` (chat_completion_wait_notice.py:79-85).
#[derive(Debug, Clone, PartialEq)]
pub struct WaitNoticeFacts {
    pub phase: Option<WaitPhase>,
    pub watchdog_label: Option<String>,
    pub near_shown: bool,
}

/// Post-`_poll_local_load_notice` monitor state (the fields that method mutates).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoadNoticeState {
    pub last_load_poll_secs: f64,
    pub load_notice_shown: bool,
    pub load_notice_misses: i32,
}

/// Post-`_note_attempt_kill` bookkeeping (the fields that method mutates).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KillState {
    pub last_killed_attempt: i64,
    pub same_attempt_kills: i32,
    pub liveness_withheld_at_secs: Option<f64>,
}

/// Every input the real monitor methods read from clocks, chunks, config and mutable
/// state. Constructing it reads nothing; callers supply all facts explicitly.
#[derive(Debug, Clone, PartialEq)]
pub struct MonitorFacts {
    pub now_secs: f64,
    pub last_chunk_secs: f64,
    pub last_heartbeat_secs: f64,
    /// `_stream_stale_timeout`; `None` is "no watchdog" (Python's `None`/`inf`).
    pub stale_timeout_secs: Option<f64>,
    /// `_liveness_withheld_at`: `Some(v)` only when Python's value is not `None`.
    pub liveness_withheld_at_secs: Option<f64>,
    pub last_load_poll_secs: f64,
    pub load_notice_shown: bool,
    pub load_notice_misses: i32,
    /// Injected result of `_managed_local_load_notice(...)` (line 130).
    pub load_notice_present: bool,
    pub prompt_progress: Option<PromptProgressFacts>,
    /// `Some` only when `bool(diag.get("first_chunk_at"))` is true (lines 155, 197).
    pub first_chunk_at_secs: Option<f64>,
    pub attempt: i64,
    pub released_attempt: i64,
    pub last_killed_attempt: i64,
    pub same_attempt_kills: i32,
    /// `self.worker is not None` (line 72).
    pub worker_present: bool,
    pub wait_notice: WaitNoticeFacts,
}

impl MonitorFacts {
    /// Neutral facts; override only the fields a decision reads.
    pub fn new(now_secs: f64) -> Self {
        Self {
            now_secs,
            last_chunk_secs: 0.0,
            last_heartbeat_secs: 0.0,
            stale_timeout_secs: None,
            liveness_withheld_at_secs: None,
            last_load_poll_secs: 0.0,
            load_notice_shown: false,
            load_notice_misses: 0,
            load_notice_present: false,
            prompt_progress: None,
            first_chunk_at_secs: None,
            attempt: 0,
            released_attempt: 0,
            last_killed_attempt: 0,
            same_attempt_kills: 0,
            worker_present: false,
            wait_notice: WaitNoticeFacts {
                phase: None,
                watchdog_label: None,
                near_shown: false,
            },
        }
    }
}

/// The real outcome vocabulary of the ported decisions. Each variant is the label
/// recorded in `migration/fixtures/stream_monitor.json`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MonitorVerdict {
    // `_claims_liveness` (line 38)
    ClaimsLiveness,
    WithholdsLiveness,
    // stale check in `_poll_until_done` (line 294)
    NotStale {
        elapsed_secs: f64,
    },
    Stale {
        elapsed_secs: f64,
    },
    // `_show_prompt_progress` (line 146)
    PromptProgress,
    NoPromptProgress,
    // `_poll_local_load_notice` (line 116)
    LoadNoticeShown,
    SkipLocalLoad,
    ClearLoadNotice,
    KeepLoadNotice,
    // `_skip_sleep` (line 174)
    SleepUnchanged,
    SleepSkipped {
        last_chunk_secs: f64,
        last_heartbeat_secs: f64,
    },
    // `_note_attempt_kill` (line 54)
    KillNotCounted,
    AbandonWorker,
    WithholdInlineLiveness,
    // `_heartbeat` (line 186)
    HeartbeatWithheld,
    HeartbeatTouch,
    HeartbeatEmit {
        phase: WaitPhase,
        watchdog_remaining_secs: Option<f64>,
    },
}

impl MonitorVerdict {
    pub fn label(&self) -> &'static str {
        match self {
            MonitorVerdict::ClaimsLiveness => "claims_liveness",
            MonitorVerdict::WithholdsLiveness => "withholds_liveness",
            MonitorVerdict::NotStale { .. } => "not_stale",
            MonitorVerdict::Stale { .. } => "stale",
            MonitorVerdict::PromptProgress => "prompt_progress",
            MonitorVerdict::NoPromptProgress => "no_prompt_progress",
            MonitorVerdict::LoadNoticeShown => "load_notice_shown",
            MonitorVerdict::SkipLocalLoad => "skip_local_load",
            MonitorVerdict::ClearLoadNotice => "clear_load_notice",
            MonitorVerdict::KeepLoadNotice => "keep_load_notice",
            MonitorVerdict::SleepUnchanged => "sleep_unchanged",
            MonitorVerdict::SleepSkipped { .. } => "sleep_skipped",
            MonitorVerdict::KillNotCounted => "kill_not_counted",
            MonitorVerdict::AbandonWorker => "abandon_worker",
            MonitorVerdict::WithholdInlineLiveness => "withhold_inline_liveness",
            MonitorVerdict::HeartbeatWithheld => "heartbeat_withheld",
            MonitorVerdict::HeartbeatTouch => "heartbeat_touch",
            MonitorVerdict::HeartbeatEmit { .. } => "heartbeat_emit",
        }
    }
}

/// `_claims_liveness` (lines 38-40): `since is None or last_chunk_time["t"] > since`.
pub fn claims_liveness(facts: &MonitorFacts) -> MonitorVerdict {
    let claims = facts
        .liveness_withheld_at_secs
        .is_none_or(|since| facts.last_chunk_secs > since);
    if claims {
        MonitorVerdict::ClaimsLiveness
    } else {
        MonitorVerdict::WithholdsLiveness
    }
}

/// `_poll_until_done` (line 293): `_stale_elapsed = now - last_chunk_time["t"]`.
pub fn stale_elapsed_secs(facts: &MonitorFacts) -> f64 {
    facts.now_secs - facts.last_chunk_secs
}

/// `_poll_until_done` (line 294): `if _stale_elapsed > self._stream_stale_timeout`.
/// `None` (and Python's `inf`) never trips the stale kill.
pub fn is_stream_stale(elapsed_secs: f64, stale_timeout_secs: Option<f64>) -> MonitorVerdict {
    let stale = stale_timeout_secs.is_some_and(|timeout| elapsed_secs > timeout);
    if stale {
        MonitorVerdict::Stale { elapsed_secs }
    } else {
        MonitorVerdict::NotStale { elapsed_secs }
    }
}

pub fn stale_verdict(facts: &MonitorFacts) -> MonitorVerdict {
    is_stream_stale(stale_elapsed_secs(facts), facts.stale_timeout_secs)
}

/// `_show_prompt_progress` (lines 146-172). The display/emission tail is an outcome of
/// [`MonitorVerdict::PromptProgress`]; no notice is emitted here.
pub fn show_prompt_progress(facts: &MonitorFacts) -> MonitorVerdict {
    let Some(state) = facts.prompt_progress.as_ref() else {
        return MonitorVerdict::NoPromptProgress;
    };
    if state.progress.is_none() || facts.first_chunk_at_secs.is_some() {
        return MonitorVerdict::NoPromptProgress;
    }
    if facts.now_secs - state.at_secs > PROMPT_PROGRESS_MAX_AGE_SECS {
        return MonitorVerdict::NoPromptProgress;
    }
    if facts.now_secs - facts.last_load_poll_secs < PROMPT_PROGRESS_POLL_GATE_SECS {
        return MonitorVerdict::NoPromptProgress;
    }
    MonitorVerdict::PromptProgress
}

/// `_poll_local_load_notice` (lines 116-144): progress line first, then the
/// 2s-quiet / 1s-poll gates, then the 3-miss escalation. `load_notice_present`
/// stands in for the in-memory `_managed_local_load_notice` probe.
pub fn poll_local_load_notice(facts: &MonitorFacts) -> (MonitorVerdict, LoadNoticeState) {
    let start = LoadNoticeState {
        last_load_poll_secs: facts.last_load_poll_secs,
        load_notice_shown: facts.load_notice_shown,
        load_notice_misses: facts.load_notice_misses,
    };
    if show_prompt_progress(facts) == MonitorVerdict::PromptProgress {
        return (MonitorVerdict::PromptProgress, start);
    }
    if facts.now_secs - facts.last_chunk_secs < LOCAL_LOAD_QUIET_GATE_SECS
        || facts.now_secs - facts.last_load_poll_secs < PROMPT_PROGRESS_POLL_GATE_SECS
    {
        return (MonitorVerdict::SkipLocalLoad, start);
    }
    let polled = LoadNoticeState {
        last_load_poll_secs: facts.now_secs,
        ..start
    };
    if facts.load_notice_present {
        return (
            MonitorVerdict::LoadNoticeShown,
            LoadNoticeState {
                load_notice_shown: true,
                load_notice_misses: 0,
                ..polled
            },
        );
    }
    if !polled.load_notice_shown {
        return (MonitorVerdict::KeepLoadNotice, polled);
    }
    let misses = polled.load_notice_misses + 1;
    if misses >= LOCAL_LOAD_MISS_LIMIT {
        (
            MonitorVerdict::ClearLoadNotice,
            LoadNoticeState {
                load_notice_shown: false,
                load_notice_misses: 0,
                ..polled
            },
        )
    } else {
        (
            MonitorVerdict::KeepLoadNotice,
            LoadNoticeState {
                load_notice_misses: misses,
                ..polled
            },
        )
    }
}

/// `_skip_sleep` (lines 174-184): `min(old + slept, now)` for both stall clocks,
/// with `now` injected (Python reads `time.time()` at line 180).
pub fn skip_sleep(facts: &MonitorFacts, slept_secs: f64) -> MonitorVerdict {
    if slept_secs <= 0.0 {
        return MonitorVerdict::SleepUnchanged;
    }
    MonitorVerdict::SleepSkipped {
        last_chunk_secs: (facts.last_chunk_secs + slept_secs).min(facts.now_secs),
        last_heartbeat_secs: (facts.last_heartbeat_secs + slept_secs).min(facts.now_secs),
    }
}

/// `_note_attempt_kill` (lines 54-81): the three bookkeeping outcomes (not counted,
/// abandon a wedged worker, withhold liveness for an inline call) plus the mutated
/// state. The `logger.error` branch has no state effect and is omitted.
pub fn note_attempt_kill(facts: &MonitorFacts) -> (MonitorVerdict, KillState) {
    let state = KillState {
        last_killed_attempt: facts.last_killed_attempt,
        same_attempt_kills: facts.same_attempt_kills,
        liveness_withheld_at_secs: facts.liveness_withheld_at_secs,
    };
    if facts.attempt == facts.released_attempt {
        return (MonitorVerdict::KillNotCounted, state);
    }
    let rekill = facts.attempt != 0 && facts.attempt == facts.last_killed_attempt;
    let mut next = KillState {
        last_killed_attempt: facts.attempt,
        same_attempt_kills: if rekill {
            facts.same_attempt_kills + 1
        } else {
            1
        },
        liveness_withheld_at_secs: if rekill {
            state.liveness_withheld_at_secs
        } else {
            None
        },
    };
    if facts.attempt == 0 || next.same_attempt_kills < STALE_ABANDON_KILLS {
        return (MonitorVerdict::KillNotCounted, next);
    }
    if facts.worker_present {
        return (MonitorVerdict::AbandonWorker, next);
    }
    next.liveness_withheld_at_secs = Some(facts.last_chunk_secs);
    (MonitorVerdict::WithholdInlineLiveness, next)
}

/// `chat_completion_wait_notice.py:17-18`: `watchdog is not None and watchdog[1] <= 15.0`.
pub fn near_deadline(watchdog_remaining_secs: Option<f64>) -> bool {
    watchdog_remaining_secs.is_some_and(|remaining| remaining <= NEAR_DEADLINE_SECS)
}

/// `WaitNoticeState.should_emit` (chat_completion_wait_notice.py:87-94). The only
/// watchdog label the stream monitor builds is `"stream stale"` (line 195).
pub fn wait_notice_should_emit(
    notice: &WaitNoticeFacts,
    phase: WaitPhase,
    watchdog_remaining_secs: Option<f64>,
) -> (bool, WaitNoticeFacts) {
    let label = watchdog_remaining_secs.map(|_| "stream stale".to_string());
    let near = near_deadline(watchdog_remaining_secs);
    let emit = notice.phase != Some(phase)
        || notice.watchdog_label != label
        || (near && !notice.near_shown);
    let next = WaitNoticeFacts {
        phase: Some(phase),
        watchdog_label: label,
        near_shown: notice.near_shown || near,
    };
    (emit, next)
}

/// `_heartbeat` (lines 186-206): withheld → touch → (emit | touch) for a 60s+ silence.
/// `waiting_secs` is the int the caller passes (`int(now - last_chunk_time["t"])`).
pub fn heartbeat(facts: &MonitorFacts, waiting_secs: i64) -> MonitorVerdict {
    if claims_liveness(facts) == MonitorVerdict::WithholdsLiveness {
        return MonitorVerdict::HeartbeatWithheld;
    }
    let waiting = waiting_secs as f64;
    if waiting < HEARTBEAT_NOTICE_SECS {
        return MonitorVerdict::HeartbeatTouch;
    }
    let phase = if facts.first_chunk_at_secs.is_some() {
        WaitPhase::PostChunk
    } else {
        WaitPhase::FirstChunk
    };
    // Pinned guard at line 195: `stale is not None and stale != float("inf")`.
    let remaining = facts.stale_timeout_secs.and_then(|stale| {
        if stale != f64::INFINITY {
            Some(stale - waiting)
        } else {
            None
        }
    });
    let (emit, _) = wait_notice_should_emit(&facts.wait_notice, phase, remaining);
    if emit {
        MonitorVerdict::HeartbeatEmit {
            phase,
            watchdog_remaining_secs: remaining,
        }
    } else {
        MonitorVerdict::HeartbeatTouch
    }
}

/// Python `int(x or 0)` coercion used by `prompt_progress_percent` (line 69-70).
fn py_int_or_zero(value: Option<&Value>) -> Option<i64> {
    match value {
        None | Some(Value::Null) => Some(0),
        Some(Value::Bool(flag)) => Some(i64::from(*flag)),
        Some(Value::Number(n)) => n.as_i64().or_else(|| n.as_f64().map(|f| f.trunc() as i64)),
        Some(Value::String(s)) if s.is_empty() => Some(0),
        Some(Value::String(s)) => s.trim().parse::<i64>().ok(),
        Some(Value::Array(a)) if a.is_empty() => Some(0),
        Some(Value::Object(o)) if o.is_empty() => Some(0),
        _ => None,
    }
}

/// Python's banker's rounding (`round`), distinct from Rust's `f64::round`.
fn py_round_half_even(value: f64) -> i64 {
    let floor = value.floor();
    let frac = value - floor;
    if frac > 0.5 {
        floor as i64 + 1
    } else if frac < 0.5 {
        floor as i64
    } else {
        let lower = floor as i64;
        if lower % 2 == 0 { lower } else { lower + 1 }
    }
}

/// `agent/local_prompt_progress.py:66-75` — pure progress classification over an
/// injected progress payload. `None` without a usable total (or an un-coercible value).
pub fn prompt_progress_percent(progress: &Value) -> Option<i32> {
    let total = py_int_or_zero(progress.get("total"))?;
    let processed = py_int_or_zero(progress.get("processed"))?;
    if total <= 0 {
        return None;
    }
    let pct = (processed as f64) / (total as f64) * 100.0;
    Some(py_round_half_even(pct).clamp(0, 100) as i32)
}
