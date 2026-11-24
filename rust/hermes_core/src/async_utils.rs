//! Pure async/sync bridging decisions (`agent/async_utils.py`).
//!
//! Port of the CPU-bound decision layer of the two real helpers in `agent/async_utils.py`: the
//! leak-safe scheduling gate [`safe_schedule_decision`] (`async_utils.py:20-40`) and the detached
//! task result consumer [`consume_detached_task_decision`] (`async_utils.py:43-50`). Every read is
//! injected as a literal fact — no event loop, coroutine, Future, thread, clock, logger, env,
//! filesystem, network or LLM call happens here. Source citations are in each item's doc comment.
//!
//! # What is ported (with source citations)
//!
//! * [`safe_schedule_decision`] — the branch structure of `safe_schedule_threadsafe`:
//!   the explicit `loop is None` raise (`:33-34`), the `run_coroutine_threadsafe` call (`:35`),
//!   and the `except Exception` recovery that conditionally closes the coroutine (`:37-38`),
//!   emits one `log.log` call (`:39`) and returns `None` (`:40`). The two facts that come from
//!   runtime objects (`asyncio.iscoroutine(coro)` and whether `run_coroutine_threadsafe` raises a
//!   caught `Exception` versus a propagating `BaseException`) are injected as literal facts.
//! * [`consume_detached_task_decision`] — the `add_done_callback` body of
//!   `consume_detached_task_result`: `task.exception()` (`:48`) and the
//!   `except (asyncio.CancelledError, Exception): pass` swallow (`:49-50`), with the raised-error
//!   family injected as [`AsyncFacts::exception_kind`].
//! * [`async_verdict`] — the combined, serializable verdict used for byte replay.
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! No real event loop is created or inspected; no coroutine, `concurrent.futures.Future`, task,
//! logger or exception object is constructed, closed, awaited or logged. Those are side effects
//! represented by the outcome fields (`future_returned`, `coroutine_closed`, `log_call`,
//! `consume`). Per the Python module docstring, `future.result()` failures are deliberately NOT
//! handled — once the loop accepts the coroutine its lifecycle belongs to the loop, so no such
//! branch exists here either. The concrete `RuntimeError("loop is None")` and
//! `TypeError("A coroutine object is required")` texts originate in CPython's `asyncio` and are
//! injected as [`AsyncFacts::exception_text`] rather than synthesised in Rust. There is no Python
//! helper named `safe_schedule_decision`, `consume_detached_task_decision` or `async_verdict`:
//! each is the pure slice of a real side-effecting helper, inlined with the same rules rather than
//! inventing a new rule.

use serde_json::Value;

/// Outcome of `safe_schedule_threadsafe` (`async_utils.py:20-40`). `Suppressed` is the `None`
/// return of `:40`; `Propagated` is a `BaseException` the `except Exception` of `:36` does not catch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleOutcome {
    /// `run_coroutine_threadsafe` returned a Future (`:35`).
    Scheduled,
    /// A caught failure closed the coroutine (when it is one), logged and returned `None`
    /// (`:36-40`).
    Suppressed,
    /// A `BaseException` from the scheduling call escaped the `except Exception` handler (`:36`).
    Propagated,
}

/// Outcome of `consume_detached_task_result` (`async_utils.py:43-50`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsumeOutcome {
    /// `task.exception()` returned normally (`:48`); nothing further happens.
    Observed,
    /// `CancelledError` or `Exception` was raised and swallowed by `pass` (`:49-50`).
    Swallowed,
    /// Some other `BaseException` escaped the `except` clause (`:49`).
    Propagated,
}

/// The single `log.log(log_level, "%s: %s", log_message, exc)` call of `async_utils.py:39`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct LogCall {
    pub level: i64,
    pub message: String,
    /// `"%s: %s" % (log_message, exc)`, i.e. the string `str(exc)` interpolated by `logging`.
    pub rendered: String,
    /// `logger is None` (`:31`) — the module-level `_DEFAULT_LOGGER` received the call.
    pub used_default_logger: bool,
}

/// The pure decision core of `safe_schedule_threadsafe` (`async_utils.py:20-40`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ScheduleVerdict {
    pub outcome: ScheduleOutcome,
    /// A Future was returned (`:35`).
    pub future_returned: bool,
    /// `coro.close()` ran on a caught failure because `asyncio.iscoroutine(coro)` was true
    /// (`:37-38`).
    pub coroutine_closed: bool,
    /// The log call of `:39`; present only on a caught failure.
    pub log_call: Option<LogCall>,
}

/// Combined, serializable verdict of both helpers — the shape replayed by the parity test.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct AsyncVerdict {
    pub schedule: ScheduleOutcome,
    pub future_returned: bool,
    pub coroutine_closed: bool,
    pub log_call: Option<LogCall>,
    pub consume: ConsumeOutcome,
}

/// Every read both helpers make, injected as literal facts.
#[derive(Debug, Clone, PartialEq)]
pub struct AsyncFacts {
    // `safe_schedule_threadsafe` inputs (:20-40).
    /// `loop is None` (`:33`) — the explicit `RuntimeError("loop is None")` branch.
    pub loop_is_none: bool,
    /// `asyncio.iscoroutine(coro)` (`:37`) — gates `coro.close()` and is also checked by
    /// `run_coroutine_threadsafe` before it calls the loop.
    pub is_coroutine: bool,
    /// `loop.call_soon_threadsafe(callback)` raised (reached only when `loop` exists and `coro`
    /// is a coroutine).
    pub loop_call_raises: bool,
    /// The raised error from `loop.call_soon_threadsafe` is an `Exception`, so `except Exception`
    /// (`:36`) catches it. `asyncio.CancelledError` / `KeyboardInterrupt` are `BaseException`s and
    /// propagate instead.
    pub loop_call_error_is_exception: bool,
    /// `logger is None` (`:31`) — the default logger receives the log call.
    pub logger_is_none: bool,
    /// The `log_message` keyword argument (`:23`, `:39`).
    pub log_message: String,
    /// The `log_level` keyword argument (`:23`, `:39`); `logging.DEBUG` is 10.
    pub log_level: i64,
    /// `str(exc)` interpolated into the `%s: %s` log format (`:39`).
    pub exception_text: String,

    // `consume_detached_task_result` inputs (:43-50).
    /// The family of the error `task.exception()` raises (`:48-49`): `"none"` (no raise),
    /// `"cancelled"` (`asyncio.CancelledError`), `"exception"` (an `Exception` subclass), or
    /// `"other_base"` (a `BaseException` outside the `except` tuple).
    pub exception_kind: String,
}

impl AsyncFacts {
    pub fn from_value(value: &Value) -> Option<Self> {
        let bool_field = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
        let str_field = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        Some(Self {
            loop_is_none: bool_field("loop_is_none"),
            is_coroutine: bool_field("is_coroutine"),
            loop_call_raises: bool_field("loop_call_raises"),
            // A loop callback failure is an `Exception` in the normal case; only
            // the explicit `false` fact models a `BaseException` that propagates.
            loop_call_error_is_exception: value
                .get("loop_call_error_is_exception")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            logger_is_none: bool_field("logger_is_none"),
            // Python's `log_message` default (:23).
            log_message: value
                .get("log_message")
                .and_then(Value::as_str)
                .unwrap_or("Failed to schedule coroutine on loop")
                .to_string(),
            // `logging.DEBUG`, the real default of `log_level` (:23).
            log_level: value.get("log_level").and_then(Value::as_i64).unwrap_or(10),
            exception_text: str_field("exception_text"),
            // No error is the normal case for `consume_detached_task_result`.
            exception_kind: value
                .get("exception_kind")
                .and_then(Value::as_str)
                .unwrap_or("none")
                .to_string(),
        })
    }
}

/// The `except Exception` body of `async_utils.py:36-40`: conditional close, one log call, `None`.
fn suppressed(facts: &AsyncFacts) -> ScheduleVerdict {
    ScheduleVerdict {
        outcome: ScheduleOutcome::Suppressed,
        future_returned: false,
        coroutine_closed: facts.is_coroutine,
        log_call: Some(LogCall {
            level: facts.log_level,
            message: facts.log_message.clone(),
            rendered: format!("{}: {}", facts.log_message, facts.exception_text),
            used_default_logger: facts.logger_is_none,
        }),
    }
}

/// Decision core of `safe_schedule_threadsafe` (`async_utils.py:20-40`).
///
/// `loop is None` raises at `:33-34`; a non-coroutine is rejected by
/// `run_coroutine_threadsafe` at `:35`; a raising `loop.call_soon_threadsafe` is caught only when
/// its error is an `Exception` (`:36`). Every caught failure closes a real coroutine, logs once and
/// returns `None`; everything else returns the Future.
pub fn safe_schedule_decision(facts: &AsyncFacts) -> ScheduleVerdict {
    if facts.loop_is_none || !facts.is_coroutine {
        return suppressed(facts);
    }
    if facts.loop_call_raises {
        if !facts.loop_call_error_is_exception {
            return ScheduleVerdict {
                outcome: ScheduleOutcome::Propagated,
                future_returned: false,
                coroutine_closed: false,
                log_call: None,
            };
        }
        return suppressed(facts);
    }
    ScheduleVerdict {
        outcome: ScheduleOutcome::Scheduled,
        future_returned: true,
        coroutine_closed: false,
        log_call: None,
    }
}

/// Decision core of `consume_detached_task_result` (`async_utils.py:43-50`).
///
/// Mirrors `except (asyncio.CancelledError, Exception): pass` (`:49-50`) exactly: those two
/// families are swallowed, no exception family is observed, and any other `BaseException`
/// propagates past the callback.
pub fn consume_detached_task_decision(facts: &AsyncFacts) -> ConsumeOutcome {
    match facts.exception_kind.as_str() {
        "none" => ConsumeOutcome::Observed,
        "cancelled" | "exception" => ConsumeOutcome::Swallowed,
        _ => ConsumeOutcome::Propagated,
    }
}

/// Compose both decision cores into the serializable verdict replayed by the parity test.
pub fn async_verdict(facts: &AsyncFacts) -> AsyncVerdict {
    let schedule = safe_schedule_decision(facts);
    AsyncVerdict {
        schedule: schedule.outcome,
        future_returned: schedule.future_returned,
        coroutine_closed: schedule.coroutine_closed,
        log_call: schedule.log_call,
        consume: consume_detached_task_decision(facts),
    }
}
