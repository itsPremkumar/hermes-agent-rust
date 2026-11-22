//! F3 usage-gauge pure helpers.
//!
//! Ports the deterministic, side-effect-free half of `agent/usage_gauges.py`:
//! the window-gauge value model (threshold and percentage math), wire parsing,
//! scope/binding selection, the payment-pause status verdict and the known-id
//! word table. All decisions are made over injected wire facts; there is no
//! clock, env, file, network or live-account lookup here.
//!
//! The Python source's only impure read is `time.time()` inside
//! `_plausible_reset_ms`; on this side it arrives as [`GaugeFacts::now_ms`].
//! Byte parity is replayed by `tests/usage_gauges_parity.rs` against
//! `migration/fixtures/usage_gauges.json`.
//!
//! NOT PORTED (honest gaps):
//! - Python's `parse_gauges` short-circuits on a `tuple[WindowGauge, ...]`
//!   (already-parsed Python objects). A Rust caller only ever receives the
//!   wire form (a JSON array or its header string), so that branch has no
//!   counterpart.
//! - `agent/usage_gauges.py` contains no bar/segment glyph rendering and no
//!   colour selection. The closest real pure primitives are
//!   [`WindowGauge::used_fraction`] (percentage/clamp) and
//!   [`WindowGauge::full`] (threshold); [`paused_for_payment`] is the status
//!   verdict. Segment fill / colour mapping stays a surface concern.
//! - `paused_for_payment` is total here: a non-string reason (unhashable in
//!   Python's `frozenset` membership) yields `false` instead of raising.

#![forbid(unsafe_code)]

use serde_json::{Value, json};

/// `BP_FULL` in Python: basis points for a fully consumed allowance.
pub const BP_FULL: i64 = 10_000;
/// `SCOPE_ALL` in Python: a gauge that stops every paid model.
pub const SCOPE_ALL: &str = "all";
/// `SCOPE_TOP_TIER` in Python: a gauge that stops only gateway top-tier models.
pub const SCOPE_TOP_TIER: &str = "top_tier";
/// `_RESET_MAX_AHEAD_MS` in Python (366 days): a reset beyond this is a bad stamp.
pub const RESET_MAX_AHEAD_MS: i64 = 366 * 86_400_000;
/// `PAYMENT_PAUSE_REASONS` in Python.
pub const PAYMENT_PAUSE_REASONS: &[&str] = &["payment_past_due"];

/// Injected facts for the pure helpers. Python reads the clock inside
/// `_plausible_reset_ms`; callers pass that instant explicitly instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GaugeFacts {
    /// Wall-clock now in milliseconds, standing in for `time.time() * 1000`.
    pub now_ms: i64,
}

/// Mirror of Python's frozen `WindowGauge` dataclass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowGauge {
    pub id: String,
    pub scope: String,
    /// Server display fallback (used for ids Hermes does not know).
    pub label: String,
    /// Basis points used, `0..=BP_FULL` on the wire.
    pub used_bp: i64,
    pub resets_at_ms: Option<i64>,
}

impl WindowGauge {
    /// Python `WindowGauge.full`: `used_bp >= BP_FULL`.
    pub fn full(&self) -> bool {
        self.used_bp >= BP_FULL
    }

    /// Python `WindowGauge.used_fraction`: `min(1.0, max(0.0, used_bp / BP_FULL))`.
    pub fn used_fraction(&self) -> f64 {
        let raw = self.used_bp as f64 / BP_FULL as f64;
        raw.clamp(0.0, 1.0)
    }

    /// Wire projection of the dataclass, used by parity replay and callers.
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "scope": self.scope,
            "label": self.label,
            "used_bp": self.used_bp,
            "resets_at_ms": self.resets_at_ms.map(Value::from).unwrap_or(Value::Null),
        })
    }

    /// Total reader for an already-decoded gauge record.
    pub fn from_json(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        let resets_at_ms = match object.get("resets_at_ms") {
            None | Some(Value::Null) => None,
            Some(number) => number.as_i64(),
        };
        Some(Self {
            id: object.get("id")?.as_str()?.to_string(),
            scope: object.get("scope")?.as_str()?.to_string(),
            label: object.get("label")?.as_str()?.to_string(),
            used_bp: object.get("used_bp")?.as_i64()?,
            resets_at_ms,
        })
    }
}

/// Python `_plausible_reset_ms`: only a strictly positive integer stamp no
/// further than a year ahead is kept. `value` is the raw wire scalar.
pub fn plausible_reset_ms(value: &Value, facts: GaugeFacts) -> Option<i64> {
    // `as_i64` rejects bools and floats just like Python's
    // `isinstance(value, int) and not isinstance(value, bool)`.
    let stamp = value.as_i64()?;
    let cap = facts.now_ms.checked_add(RESET_MAX_AHEAD_MS)?;
    (stamp > 0 && stamp <= cap).then_some(stamp)
}

/// Python `parse_gauges`: wire list (JSON array or its header string) into
/// gauges in display order. `None` when absent, unreadable or empty. Entries
/// with an unknown scope, a repeated id or a bad percentage are dropped so an
/// older Hermes never misreads a kind of limit it does not know.
pub fn parse_gauges(value: &Value, facts: GaugeFacts) -> Option<Vec<WindowGauge>> {
    let items: Vec<Value> = match value {
        Value::String(text) => {
            let decoded: Value = serde_json::from_str(text).ok()?;
            decoded.as_array().cloned()?
        }
        Value::Array(items) => items.clone(),
        _ => return None,
    };

    let mut out: Vec<WindowGauge> = Vec::new();
    let mut seen: Vec<&str> = Vec::new();
    for item in &items {
        let Some(object) = item.as_object() else {
            continue;
        };
        let Some(id) = object.get("id").and_then(Value::as_str) else {
            continue;
        };
        if id.is_empty() || seen.contains(&id) {
            continue;
        }
        let Some(scope) = object.get("scope").and_then(Value::as_str) else {
            continue;
        };
        if scope != SCOPE_ALL && scope != SCOPE_TOP_TIER {
            continue;
        }
        let Some(used_bp) = object.get("used_bp").and_then(Value::as_i64) else {
            continue;
        };
        if !(0..=BP_FULL).contains(&used_bp) {
            continue;
        }
        let resets_at_ms =
            plausible_reset_ms(object.get("resets_at_ms").unwrap_or(&Value::Null), facts);
        let label = match object.get("label").and_then(Value::as_str) {
            Some(text) if !text.trim().is_empty() => text.trim().to_string(),
            _ => id.to_string(),
        };
        seen.push(id);
        out.push(WindowGauge {
            id: id.to_string(),
            scope: scope.to_string(),
            label,
            used_bp,
            resets_at_ms,
        });
    }
    (!out.is_empty()).then_some(out)
}

/// Python `all_scope`: the gauges that bind every paid model.
pub fn all_scope(gauges: &[WindowGauge]) -> Vec<WindowGauge> {
    gauges
        .iter()
        .filter(|gauge| gauge.scope == SCOPE_ALL)
        .cloned()
        .collect()
}

/// Python `top_tier_gauge`: the first top-tier-scoped gauge, if any.
pub fn top_tier_gauge(gauges: &[WindowGauge]) -> Option<WindowGauge> {
    gauges
        .iter()
        .find(|gauge| gauge.scope == SCOPE_TOP_TIER)
        .cloned()
}

/// Python `max(..., key=...)` keeps the *first* element on ties; Rust's
/// `Iterator::max_by_key` keeps the last, so fold with a strict `>`.
fn first_max_by<'a, K, F>(
    items: impl Iterator<Item = &'a WindowGauge>,
    key: F,
) -> Option<&'a WindowGauge>
where
    K: PartialOrd,
    F: Fn(&WindowGauge) -> K,
{
    items.fold(None, |best: Option<&'a WindowGauge>, gauge| {
        if best.is_none_or(|current| key(gauge) > key(current)) {
            Some(gauge)
        } else {
            best
        }
    })
}

/// Python `binding_gauge`: of the full all-scope gauges, the one that frees up
/// LAST (its reset wins); else the fullest (ties go to the first listed).
pub fn binding_gauge(gauges: &[WindowGauge]) -> Option<WindowGauge> {
    let alls: Vec<&WindowGauge> = gauges
        .iter()
        .filter(|gauge| gauge.scope == SCOPE_ALL)
        .collect();
    if alls.is_empty() {
        return None;
    }
    let full: Vec<&WindowGauge> = alls.iter().copied().filter(|gauge| gauge.full()).collect();
    if !full.is_empty() {
        first_max_by(full.into_iter(), |gauge| gauge.resets_at_ms.unwrap_or(0)).cloned()
    } else {
        first_max_by(alls.into_iter(), |gauge| gauge.used_bp).cloned()
    }
}

/// Python `paused_for_payment`: whether a pause reason means the subscription
/// payment failed. Any other reason is still a pause, just not a payment one.
pub fn paused_for_payment(reason: &Value) -> bool {
    reason
        .as_str()
        .is_some_and(|text| PAYMENT_PAUSE_REASONS.contains(&text))
}

/// Hermes's words for the gauge ids it knows: row title, "for <phrase>",
/// "your <name> limit", picker short name (Python `_WORDS`).
const WORDS: [(&str, [&str; 4]); 4] = [
    ("day", ["Today", "today", "daily", "today"]),
    ("week", ["This week", "this week", "weekly", "week"]),
    ("month", ["This month", "this month", "monthly", "month"]),
    (
        "top_tier",
        [
            "Large models (monthly)",
            "your monthly large-model usage",
            "monthly large-model",
            "large models (monthly)",
        ],
    ),
];

fn words(gauge: &WindowGauge) -> Option<&'static [&'static str; 4]> {
    WORDS
        .iter()
        .find(|(id, _)| *id == gauge.id.as_str())
        .map(|(_, w)| w)
}

/// Python `gauge_title`: the `/usage` row title; an unknown id uses the label.
pub fn gauge_title(gauge: &WindowGauge) -> &str {
    words(gauge).map(|w| w[0]).unwrap_or(&gauge.label)
}

/// Python `gauge_limit_name`: the "You've hit your <name> limit" word.
pub fn gauge_limit_name(gauge: &WindowGauge) -> &str {
    words(gauge).map(|w| w[2]).unwrap_or(&gauge.label)
}

/// Python `gauge_short`: the picker summary row name.
pub fn gauge_short(gauge: &WindowGauge) -> &str {
    words(gauge).map(|w| w[3]).unwrap_or(&gauge.label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threshold_and_percentage_are_clamped() {
        let half = WindowGauge {
            id: "day".into(),
            scope: SCOPE_ALL.into(),
            label: "day".into(),
            used_bp: 5_000,
            resets_at_ms: None,
        };
        assert!(!half.full());
        assert_eq!(half.used_fraction(), 0.5);
        let over = WindowGauge {
            used_bp: BP_FULL + 1,
            ..half.clone()
        };
        assert!(over.full());
        assert_eq!(over.used_fraction(), 1.0);
    }

    #[test]
    fn binding_prefers_latest_full_reset_then_first_on_ties() {
        let day = WindowGauge {
            id: "day".into(),
            scope: SCOPE_ALL.into(),
            label: "day".into(),
            used_bp: BP_FULL,
            resets_at_ms: Some(1_000),
        };
        let week = WindowGauge {
            id: "week".into(),
            resets_at_ms: Some(2_000),
            ..day.clone()
        };
        assert_eq!(
            binding_gauge(&[day.clone(), week.clone()])
                .map(|g| g.id)
                .as_deref(),
            Some("week")
        );
        assert_eq!(
            binding_gauge(&[week.clone(), day.clone()])
                .map(|g| g.id)
                .as_deref(),
            Some("week")
        );
        assert!(paused_for_payment(&json!("payment_past_due")));
        assert!(!paused_for_payment(&json!("unknown")));
    }
}
