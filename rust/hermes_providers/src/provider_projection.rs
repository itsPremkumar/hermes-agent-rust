//! F3 provider-projection PURE subset.
//!
//! Ports the pure decision core of
//! `agent/provider_projection.py::splice_provider_projection` — the module's only
//! public helper. The Python function is a side-effecting shell around three
//! decisions: which `hermes_projected_messages` rows qualify (dicts only), what
//! `int(hermes_provider_tool_iterations or 0)` yields (with a `(TypeError,
//! ValueError) -> 0` fallback), and whether the nudge counter ticks (`> 0`).
//! This module computes those three decisions from injected response facts only;
//! `append_message`, the debug log and the `agent._iters_since_skill` assignment
//! stay Python-owned. No network, clock, env, fs or LLM reads.
//!
//! Byte-parity is enforced by
//! `tests/provider_projection_parity.rs` against fixtures recorded from the
//! pinned Python (`migration/gen_provider_projection_fixtures.py`).
//!
//! Deliberately out of scope: Python big integers beyond `i64` (they saturate for
//! numbers and map to 0 for oversized unsigned ints) and non-ASCII decimal digits
//! in iteration strings, neither of which occurs on the JSON wire slice the
//! fixtures cover.

#![forbid(unsafe_code)]

use serde_json::Value;

/// Python truthiness over a JSON value. Drives `x or 0` in the iteration norm.
fn py_truthy(v: &Value) -> bool {
    match v {
        Value::Null | Value::Bool(false) => false,
        Value::Bool(true) => true,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
    }
}

/// Python `[m for m in projected if isinstance(m, dict)] if isinstance(projected,
/// list) else []`. Non-dict members are discarded, order is preserved.
pub fn projected_rows(projected: Option<&Value>) -> Vec<Value> {
    match projected {
        Some(Value::Array(items)) => items.iter().filter(|v| v.is_object()).cloned().collect(),
        _ => Vec::new(),
    }
}

/// Base-10 `int(str)` parsing: surrounding whitespace, one optional sign and ASCII
/// digits with single underscores between digits. Anything else raises
/// `ValueError` in Python and maps to `None` here.
fn parse_py_int_text(s: &str) -> Option<i64> {
    let text = s.trim();
    if text.is_empty() {
        return None;
    }
    let (negative, digits) = match text.as_bytes()[0] {
        b'+' => (false, &text[1..]),
        b'-' => (true, &text[1..]),
        _ => (false, text),
    };
    if digits.is_empty() {
        return None;
    }
    let mut value: i64 = 0;
    let mut saw_digit = false;
    let mut after_underscore = false;
    for (index, byte) in digits.bytes().enumerate() {
        match byte {
            b'0'..=b'9' => {
                value = value.checked_mul(10)?.checked_add(i64::from(byte - b'0'))?;
                saw_digit = true;
                after_underscore = false;
            }
            b'_' if index > 0 && !after_underscore => after_underscore = true,
            _ => return None,
        }
    }
    if !saw_digit || after_underscore {
        return None;
    }
    Some(if negative { -value } else { value })
}

/// Python `int(x)` over JSON values. `None` means Python raised `TypeError` or
/// `ValueError` (the caller maps that to 0); JSON null, arrays and objects cannot
/// be converted by `int()`.
fn py_int(v: &Value) -> Option<i64> {
    match v {
        Value::Bool(b) => Some(i64::from(*b)),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Some(i)
            } else if let Some(u) = n.as_u64() {
                Some(u.min(i64::MAX as u64) as i64)
            } else {
                n.as_f64().map(|f| f.trunc() as i64)
            }
        }
        Value::String(s) => parse_py_int_text(s),
        _ => None,
    }
}

/// `int(getattr(response, "hermes_provider_tool_iterations", 0) or 0)` with
/// Python's `(TypeError, ValueError) -> 0` fallback, over an injected fact.
/// `None` means the attribute was absent, which Python defaults to `0`.
pub fn normalize_iterations(attr: Option<&Value>) -> i64 {
    match attr {
        Some(v) if py_truthy(v) => py_int(v).unwrap_or(0),
        _ => 0,
    }
}

/// The two response attributes `splice_provider_projection` reads. `None` means
/// the attribute is absent (Python `getattr` takes its default); JSON null is the
/// present-but-None case and collapses to the same outcome.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProjectionFacts {
    /// `hermes_projected_messages`.
    pub projected_messages: Option<Value>,
    /// `hermes_provider_tool_iterations`.
    pub provider_tool_iterations: Option<Value>,
}

/// Outcome vocabulary of `splice_provider_projection`: rows spliced and/or the
/// `agent._iters_since_skill` nudge counter ticked. A normalized iteration value
/// of zero or less never ticks (Python's `if iterations > 0` guard).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectionVerdict {
    /// No dict rows and no positive tick: returns 0, changes nothing.
    Noop,
    /// Transcript rows appended; nudge counter untouched.
    Rows { count: usize },
    /// No transcript rows; nudge counter ticked by `iterations`.
    Tick { iterations: i64 },
    /// Both: transcript rows appended and nudge counter ticked.
    RowsAndTick { count: usize, iterations: i64 },
}

impl ProjectionVerdict {
    /// Python's return value: `len(rows)` — the nudge tick is not counted.
    pub fn spliced_count(&self) -> usize {
        match self {
            Self::Noop | Self::Tick { .. } => 0,
            Self::Rows { count } | Self::RowsAndTick { count, .. } => *count,
        }
    }

    /// The delta added to `agent._iters_since_skill` (0 when Python does not tick).
    pub fn iteration_delta(&self) -> i64 {
        match self {
            Self::Noop | Self::Rows { .. } => 0,
            Self::Tick { iterations } | Self::RowsAndTick { iterations, .. } => *iterations,
        }
    }

    /// Stable snake_case kind, used for fixture replay.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Noop => "noop",
            Self::Rows { .. } => "rows",
            Self::Tick { .. } => "tick",
            Self::RowsAndTick { .. } => "rows_and_tick",
        }
    }
}

/// Pure fold of the injected facts into the verdict. Mirrors the ordering of the
/// Python function: rows are projected first, the iteration value is normalized
/// next, and the counter ticks only when that value is strictly positive.
pub fn project(facts: &ProjectionFacts) -> ProjectionVerdict {
    let rows = projected_rows(facts.projected_messages.as_ref());
    let iterations = normalize_iterations(facts.provider_tool_iterations.as_ref());
    match (rows.is_empty(), iterations > 0) {
        (true, false) => ProjectionVerdict::Noop,
        (false, false) => ProjectionVerdict::Rows { count: rows.len() },
        (true, true) => ProjectionVerdict::Tick { iterations },
        (false, true) => ProjectionVerdict::RowsAndTick {
            count: rows.len(),
            iterations,
        },
    }
}

/// The number of transcript rows `splice_provider_projection` would append
/// (its `return len(rows)`), without computing the rest of the verdict.
pub fn projected_row_count(facts: &ProjectionFacts) -> usize {
    projected_rows(facts.projected_messages.as_ref()).len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rows_are_dict_members_only() {
        let rows = projected_rows(Some(&json!([
            {"role": "user"}, "junk", 7, null, [], {"role": "assistant"}
        ])));
        assert_eq!(
            rows,
            vec![json!({"role": "user"}), json!({"role": "assistant"})]
        );
        assert_eq!(
            projected_rows(Some(&json!({"role": "user"}))),
            Vec::<Value>::new()
        );
        assert_eq!(projected_rows(None), Vec::<Value>::new());
    }

    #[test]
    fn iteration_normalization_follows_python_int_or_zero() {
        assert_eq!(normalize_iterations(None), 0);
        assert_eq!(normalize_iterations(Some(&json!(null))), 0);
        assert_eq!(normalize_iterations(Some(&json!(2.7))), 2);
        assert_eq!(normalize_iterations(Some(&json!(" 5_0 "))), 50);
        assert_eq!(normalize_iterations(Some(&json!("abc"))), 0);
        assert_eq!(normalize_iterations(Some(&json!([1]))), 0);
        assert_eq!(normalize_iterations(Some(&json!(true))), 1);
    }

    #[test]
    fn negative_iterations_do_not_tick() {
        let facts = ProjectionFacts {
            projected_messages: Some(json!([{"role": "tool"}])),
            provider_tool_iterations: Some(json!(-3)),
        };
        let verdict = project(&facts);
        assert_eq!(verdict.as_str(), "rows");
        assert_eq!(verdict.iteration_delta(), 0);
        assert_eq!(verdict.spliced_count(), 1);
        assert_eq!(
            normalize_iterations(facts.provider_tool_iterations.as_ref()),
            -3
        );
    }
}
