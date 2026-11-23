//! Bounded error-body decisions (F3 bounded-response).
//!
//! Pure port of the *decision core* of
//! `agent/bounded_response.py::read_streaming_error_body`. That Python function
//! is deliberately impure — it streams a live `httpx.Response` on a daemon
//! thread, enforces a wall-clock deadline with `Event.wait` and closes the
//! response. None of that can be replayed byte-for-byte, so this module lifts
//! only the side-effect-free part:
//!
//!   * the `_drain` chunk loop — empty-chunk skipping, the
//!     `remaining = max_bytes - total` bound, the strict `len(chunk) >
//!     remaining` truncation check, the `chunk[:remaining]` prefix keep and the
//!     `break`; and
//!   * the final `b"".join(chunks).decode("utf-8", errors="replace")`.
//!
//! Every external observation is an injected fact: [`BoundedFacts::chunks`]
//! stands in for `response.iter_bytes()`, and `timed_out` / `transport_error`
//! carry what the impure outer function learned from its clock and socket. No
//! network, clock, env, filesystem or LLM is touched here.
//!
//! [`BoundedVerdict`] names Python's real outcome vocabulary (the states its
//! debug logs and `truncated` flag distinguish). Parity is enforced by
//! `tests/bounded_response_parity.rs` against fixtures recorded in
//! `migration/gen_bounded_response_fixtures.py`.
//!
//! Deliberately out of scope: the thread/deadline/close lifecycle and the
//! `logger.debug` calls, which are pure side effects rather than decisions.
//! Rust's `from_utf8_lossy` also groups malformed multi-byte sequences
//! differently from Python's `errors="replace"`; fixtures stay on ASCII,
//! well-formed UTF-8 and isolated invalid bytes so the recorded text is exact.

#![forbid(unsafe_code)]

/// `agent/bounded_response.py::DEFAULT_ERROR_BODY_MAX_BYTES`.
pub const DEFAULT_ERROR_BODY_MAX_BYTES: usize = 64 * 1024;
/// `agent/bounded_response.py::DEFAULT_ERROR_BODY_TIMEOUT_S` (metadata only —
/// this module never reads a clock).
pub const DEFAULT_ERROR_BODY_TIMEOUT_S: f64 = 10.0;

/// Python's real outcome vocabulary for a bounded body read: the full body
/// arrived (`Complete`), a chunk crossed the byte cap (`Truncated`), the hard
/// deadline fired (`TimedOut`), or the stream raised (`TransportError`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoundedVerdict {
    Complete,
    Truncated,
    TimedOut,
    TransportError,
}

impl BoundedVerdict {
    pub fn as_str(&self) -> &'static str {
        match self {
            BoundedVerdict::Complete => "Complete",
            BoundedVerdict::Truncated => "Truncated",
            BoundedVerdict::TimedOut => "TimedOut",
            BoundedVerdict::TransportError => "TransportError",
        }
    }
}

/// Injected facts for one bounded read. `chunks` is the recorded output of
/// `response.iter_bytes()`; `timed_out` and `transport_error` are the two
/// observations the impure Python wrapper makes outside `_drain`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundedFacts {
    pub max_bytes: usize,
    pub chunks: Vec<Vec<u8>>,
    pub timed_out: bool,
    pub transport_error: bool,
}

impl BoundedFacts {
    pub fn new(max_bytes: usize, chunks: Vec<Vec<u8>>) -> Self {
        Self {
            max_bytes,
            chunks,
            timed_out: false,
            transport_error: false,
        }
    }
}

/// Result of the pure drain: the kept bytes (lossily decoded), their count,
/// whether the cap was hit, and the classified verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundedResult {
    pub text: String,
    pub byte_count: usize,
    pub truncated: bool,
    pub verdict: BoundedVerdict,
}

impl BoundedResult {
    /// The inverse of the cap being hit.
    pub fn within_cap(&self) -> bool {
        !self.truncated
    }
}

/// `max_bytes - total` from the Python loop. In that loop `total` never exceeds
/// `max_bytes` (full chunks are only appended while they fit), so this is a
/// plain subtraction there; saturating keeps the helper total for any input.
pub fn remaining_budget(max_bytes: usize, total: usize) -> usize {
    max_bytes.saturating_sub(total)
}

/// Classify the dominant outcome. Python can log a timeout *and* a cap at once;
/// the exception/timeout observations take precedence in that order, matching
/// the flow in `read_streaming_error_body` (the wrapper logs those, then checks
/// `state["truncated"]`).
pub fn classify_verdict(truncated: bool, timed_out: bool, transport_error: bool) -> BoundedVerdict {
    if transport_error {
        BoundedVerdict::TransportError
    } else if timed_out {
        BoundedVerdict::TimedOut
    } else if truncated {
        BoundedVerdict::Truncated
    } else {
        BoundedVerdict::Complete
    }
}

/// `b"".join(chunks).decode("utf-8", errors="replace")`.
pub fn decode_replaced(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Pure core of `read_streaming_error_body`'s `_drain` plus its final decode.
/// See the module docs for the exact Python statements mirrored here.
pub fn drain_bounded(facts: &BoundedFacts) -> BoundedResult {
    let mut kept: Vec<u8> = Vec::new();
    let mut truncated = false;

    for chunk in &facts.chunks {
        // `if not chunk: continue`
        if chunk.is_empty() {
            continue;
        }
        let remaining = remaining_budget(facts.max_bytes, kept.len());
        // `if len(chunk) > remaining:` — strict `>`, so an exact fit is kept whole.
        if chunk.len() > remaining {
            // `if remaining > 0: chunks.append(chunk[:remaining])`
            if remaining > 0 {
                kept.extend_from_slice(&chunk[..remaining]);
            }
            truncated = true;
            break;
        }
        kept.extend_from_slice(chunk);
    }

    let verdict = classify_verdict(truncated, facts.timed_out, facts.transport_error);
    BoundedResult {
        text: decode_replaced(&kept),
        byte_count: kept.len(),
        truncated,
        verdict,
    }
}
