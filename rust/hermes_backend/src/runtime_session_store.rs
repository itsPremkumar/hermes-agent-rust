//! F8 runtime session store — pure row/call decisions over injected facts.
//!
//! Source of truth: `agent/runtime_session_store.py`. The four real top-level
//! helpers there are all coupled to process or interpreter state:
//!
//! * `is_worker_process()` reads the module global `_worker_process`;
//! * `apply_row_annotations` mutates caller-owned message dicts in place and its
//!   `zip(..., strict=True)` raises on a row-count mismatch;
//! * `_caller_summary` walks `sys._getframe(2)` and its `f_back` chain;
//! * `call_off_event_loop` probes `asyncio.get_running_loop`, copies the
//!   `contextvars` context and may submit to a real `ThreadPoolExecutor`.
//!
//! None of that state exists here. The observed values (worker flag, message and
//! annotation rows, the already-walked stack frames, the loop probe result) are
//! injected through [`SessionStoreFacts`]. There is no filesystem, database,
//! environment, clock, network, thread pool or real secret access in this
//! module, and no exception can escape a decision.
//!
//! Honest mapping to the real helpers:
//! * [`is_worker_process`] — returns the injected `_worker_process` value.
//! * [`apply_row_annotations`] — the row-stamp core: for each strict-zipped
//!   `(message, annotation)` pair, a `null` annotation value removes that key
//!   from the message (`pop(key, None)`), every other value inserts/replaces it.
//!   A row-count mismatch yields [`SessionStoreVerdict::AnnotationLengthMismatch`]
//!   instead of Python's `ValueError`, with no partial mutation. Non-object rows
//!   are passed through (Python would raise `TypeError`; fixtures never inject
//!   them). Injected values are JSON, so annotation keys are strings.
//! * [`caller_summary`] — the frame-rendering core of `_caller_summary`: skip
//!   frames whose module starts with `agent.runtime_session_`, render the rest
//!   as `module:function:line` and join with ` <- `. Frames skipped by the
//!   filter do NOT consume the `limit`, matching Python's `len(frames) < limit`.
//!   A missing module renders as `?`; a non-positive limit renders `""`.
//! * [`call_off_event_loop`] — the pure branch of the real helper: no running
//!   loop calls the function inline; a running loop hops to a worker thread with
//!   a copied context. The thread hop itself is side effectful and stays
//!   Python-owned; only the branch decision is ported.
//!
//! Fixtures: `migration/gen_runtime_session_store_fixtures.py` records
//! `migration/fixtures/runtime_session_store.json`; replay:
//! `rust/hermes_backend/tests/runtime_session_store_parity.rs`.

#![forbid(unsafe_code)]

use serde::Serialize;
use serde_json::Value;

/// One already-collected stack frame, injected in the order returned by
/// Python's `sys._getframe(2)` (head first, `f_back` tail last).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallFrame {
    /// `frame.f_globals.get('__name__', '?')`; `None` models a missing key.
    pub module: Option<String>,
    /// `frame.f_code.co_name`.
    pub function: String,
    /// `frame.f_lineno`.
    pub line: i64,
}

/// Every observation the session-store decisions read. Nothing here is derived
/// from the process, environment, filesystem, clock, network or a secret.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionStoreFacts {
    /// Injected value of the real module global `_worker_process`.
    pub worker_process: bool,
    /// Injected `messages` rows for `apply_row_annotations` (JSON objects).
    pub messages: Vec<Value>,
    /// Injected `annotations` rows, one per message (JSON objects).
    pub annotations: Vec<Value>,
    /// Injected answer to `asyncio.get_running_loop()` (success vs `RuntimeError`).
    pub event_loop_running: bool,
    /// Injected `f_back` chain starting at `sys._getframe(2)`.
    pub caller_frames: Vec<CallFrame>,
    /// Injected `_caller_summary(limit=...)` argument.
    pub caller_limit: i64,
}

/// Stable decision names recorded in the parity fixtures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStoreVerdict {
    /// `call_off_event_loop` with no running loop: call `fn` on this thread.
    CallInline,
    /// `call_off_event_loop` on a loop: submit `fn` to a copied-context thread.
    HopToThread,
    /// `apply_row_annotations` applied every strict-zipped row.
    AnnotationsApplied,
    /// Python's `zip(strict=True)` would raise `ValueError` (row-count differs).
    AnnotationLengthMismatch,
}

impl SessionStoreVerdict {
    /// Stable wire name used by the parity fixtures.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CallInline => "call_inline",
            Self::HopToThread => "hop_to_thread",
            Self::AnnotationsApplied => "annotations_applied",
            Self::AnnotationLengthMismatch => "annotation_length_mismatch",
        }
    }
}

/// The pure outcome of `apply_row_annotations`: the branch taken and the
/// annotated messages (empty when the strict zip rejects the row counts).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AnnotationOutcome {
    /// Whether all rows were stamped or the strict zip rejected them.
    pub verdict: SessionStoreVerdict,
    /// The annotated rows, in the injected order.
    pub messages: Vec<Value>,
}

/// Pure port of `is_worker_process`: a successful self-registration is
/// process-scoped, so the flag is injected rather than read from a global.
pub fn is_worker_process(facts: &SessionStoreFacts) -> bool {
    facts.worker_process
}

/// Pure decision core of `apply_row_annotations`: mirror the owner's row stamps
/// onto the worker's rows. `null` means the owner popped the key; any other
/// value sets it. The strict zip is checked up front so a rejected batch leaves
/// no partial stamps behind.
pub fn apply_row_annotations(facts: &SessionStoreFacts) -> AnnotationOutcome {
    if facts.messages.len() != facts.annotations.len() {
        return AnnotationOutcome {
            verdict: SessionStoreVerdict::AnnotationLengthMismatch,
            messages: Vec::new(),
        };
    }
    let mut messages = facts.messages.clone();
    for (message, annotation) in messages.iter_mut().zip(facts.annotations.iter()) {
        let (Value::Object(fields), Value::Object(rows)) = (message, annotation) else {
            continue;
        };
        for (key, value) in rows {
            if value.is_null() {
                // `dict.pop(key, None)` keeps the remaining keys' order.
                fields.shift_remove(key);
            } else {
                fields.insert(key.clone(), value.clone());
            }
        }
    }
    AnnotationOutcome {
        verdict: SessionStoreVerdict::AnnotationsApplied,
        messages,
    }
}

/// Pure port of `_caller_summary`'s rendering loop. The frame chain starts at
/// the real helper's `sys._getframe(2)`, so no stack inspection happens here.
pub fn caller_summary(facts: &SessionStoreFacts) -> String {
    let limit = usize::try_from(facts.caller_limit).unwrap_or(0);
    let mut rendered: Vec<String> = Vec::new();
    for frame in &facts.caller_frames {
        if rendered.len() >= limit {
            break;
        }
        let module = frame.module.as_deref().unwrap_or("?");
        if module.starts_with("agent.runtime_session_") {
            continue;
        }
        rendered.push(format!("{}:{}:{}", module, frame.function, frame.line));
    }
    rendered.join(" <- ")
}

/// Pure branch of `call_off_event_loop`. The actual context copy and thread
/// submission are Python-owned; only the no-loop vs on-loop decision is ported.
pub fn call_off_event_loop(facts: &SessionStoreFacts) -> SessionStoreVerdict {
    if facts.event_loop_running {
        SessionStoreVerdict::HopToThread
    } else {
        SessionStoreVerdict::CallInline
    }
}
