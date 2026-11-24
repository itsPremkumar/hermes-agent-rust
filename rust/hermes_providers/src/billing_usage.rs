//! F3 billing-usage pure helpers.
//!
//! Ports the deterministic, side-effect-free half of `agent/billing_usage.py`:
//! finite-number filtering (`_finite`), dollar display (`_fmt_usd`), ISO renewal
//! formatting (`format_renews`), `UsageBar.pct_used` / `fill_fraction`,
//! `UsageModel.has_topup`, the dollar usage/credit fold
//! (`usage_model_from_account`) and the wire round-trip (`usage_model_wire` /
//! `usage_model_from_wire`).
//!
//! Every decision is made over injected facts: [`BillingUsageFacts`] carries the
//! already-resolved scalars (the two impure dependencies of the Python fold —
//! the portal fetch and `credits_tracker._window_seed_fields` — are injected as
//! `logged_in` / `window_plan`), and [`billing_usage_verdict`] folds them into a
//! [`BillingUsageVerdict`]. There is no network, clock, env, file or credential
//! lookup here. Byte parity is replayed by `tests/billing_usage_parity.rs`
//! against `migration/fixtures/billing_usage.json`.
//!
//! PARTIAL (honest gaps, none reachable from the recorded shapes):
//! - serde_json numbers are always finite, so `_finite`'s bare-NaN/Inf rejection
//!   (Python `json.loads` admits those) can only be exercised on the Python side.
//! - `format_renews` recognises `YYYY-MM-DD`, `YYYY-M-D` and compact `YYYYMMDD`
//!   with optional trailing text; exotic ISO forms (week dates, basic times,
//!   fractional offsets) are returned unchanged, as Python's `strptime` fallback
//!   does for an unreadable date.
//! - `f"{{:, .2f}}"` grouping uses Rust's shortest float spelling for extreme
//!   magnitudes; server dollars are ordinary finite decimals.

#![forbid(unsafe_code)]

use std::cmp::Ordering;

use serde_json::{Map, Value, json};

/// Below this TOTAL spendable ($) a paid account is flagged "low" (Python's
/// `LOW_BALANCE_THRESHOLD_USD`).
const LOW_BALANCE_THRESHOLD_USD: f64 = 5.0;

const MONTH_ABBR: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

// ---------------------------------------------------------------------------
// Scalar helpers (Python `_finite`, `_fmt_usd`)
// ---------------------------------------------------------------------------

/// Python `_finite`: `float(value)` iff it is a real finite number, never a
/// bool or NaN/Inf. JSON numbers are always finite; bools are rejected.
pub fn finite(value: &Value) -> Option<f64> {
    value
        .as_number()?
        .as_f64()
        .filter(|number| number.is_finite())
}

/// Insert `,` every three digits from the right (Python's `",f"` spec).
fn group_digits(digits: &str) -> String {
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// Python `_fmt_usd`: `$X,XXX.YY` (exactly 2dp). `None` and zero render
/// `$0.00`, as do callers that gate on presence on the Python side.
pub fn fmt_usd(value: Option<f64>) -> String {
    let amount = value.filter(|number| *number != 0.0).unwrap_or(0.0);
    let sign = if amount < 0.0 { "-" } else { "" };
    let fixed = format!("{:.2}", amount.abs());
    let (whole, cents) = fixed.split_once('.').unwrap_or((fixed.as_str(), "00"));
    format!("${sign}{}.{}", group_digits(whole), cents)
}

// ---------------------------------------------------------------------------
// Renewal-date display (Python `format_renews`)
// ---------------------------------------------------------------------------

fn is_leap(year: i32) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn days_in_month(year: i32, month: usize) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// A zero-padded `YYYY-MM-DD` prefix, the shape Python's fallback
/// `strptime(text[:10], "%Y-%m-%d")` accepts regardless of trailing text.
fn padded_prefix(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() >= 10
        && bytes[..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'-'
        && bytes[8..10].iter().all(u8::is_ascii_digit)
}

/// Leading ISO date -> `(year, month, day, consumed_bytes)`. Accepts
/// `YYYY-MM-DD`, `YYYY-M-D` and compact `YYYYMMDD` (Python 3.11+ `fromisoformat`).
fn leading_date(text: &str) -> Option<(i32, usize, u32, usize)> {
    let bytes = text.as_bytes();
    if bytes.len() < 8 || !bytes[..4].iter().all(u8::is_ascii_digit) {
        return None;
    }
    let year = text[..4].parse::<i32>().ok()?;
    let (month, day, consumed) = if bytes.get(4) == Some(&b'-') {
        let mut at = 5;
        let month_start = at;
        while at < bytes.len() && bytes[at].is_ascii_digit() && at - month_start < 2 {
            at += 1;
        }
        if at == month_start || bytes.get(at) != Some(&b'-') {
            return None;
        }
        let month = text[month_start..at].parse::<usize>().ok()?;
        at += 1;
        let day_start = at;
        while at < bytes.len() && bytes[at].is_ascii_digit() && at - day_start < 2 {
            at += 1;
        }
        if at == day_start {
            return None;
        }
        (month, text[day_start..at].parse::<u32>().ok()?, at)
    } else {
        if !bytes[..8].iter().all(u8::is_ascii_digit) {
            return None;
        }
        (
            text[4..6].parse::<usize>().ok()?,
            text[6..8].parse::<u32>().ok()?,
            8,
        )
    };
    if month == 0 || month > 12 || day == 0 || day > days_in_month(year, month) {
        return None;
    }
    Some((year, month, day, consumed))
}

/// Python `format_renews`: ISO date/timestamp -> `Jul 24, 2026`; unparseable
/// input is returned unchanged, empty input yields `None`. Only the date part
/// matters: Python's `datetime` keeps the calendar date written on the wire.
pub fn format_renews(value: Option<&str>) -> Option<String> {
    let text = value.unwrap_or("").trim();
    if text.is_empty() {
        return None;
    }
    let Some((year, month, day, consumed)) = leading_date(text) else {
        return Some(text.to_string());
    };
    if consumed == text.len() || padded_prefix(text) {
        Some(format!("{} {}, {}", MONTH_ABBR[month - 1], day, year))
    } else {
        Some(text.to_string())
    }
}

// ---------------------------------------------------------------------------
// Bars and the composed verdict (Python `UsageBar`, `UsageModel`)
// ---------------------------------------------------------------------------

/// Python `round(x)` with ties-to-even (Rust's `f64::round` is half-away-from-zero).
fn py_round(value: f64) -> i64 {
    let lower = value.floor();
    let fraction = value - lower;
    match fraction.partial_cmp(&0.5) {
        Some(Ordering::Less) => lower as i64,
        Some(Ordering::Greater) => (lower + 1.0) as i64,
        // Exact .5: Python's round() breaks ties to even.
        _ => {
            let whole = lower as i64;
            if whole % 2 == 0 { whole } else { whole + 1 }
        }
    }
}

/// Mirror of Python's frozen `UsageBar` dataclass plus its two properties.
#[derive(Debug, Clone, PartialEq)]
pub struct UsageBar {
    pub kind: String,
    pub remaining_usd: f64,
    pub total_usd: f64,
    pub spent_usd: f64,
}

impl UsageBar {
    /// `None` for a top-up bar or a non-positive allowance; otherwise
    /// `max(0, min(100, round(spent / total * 100)))`.
    pub fn pct_used(&self) -> Option<i64> {
        if self.kind != "plan" || self.total_usd <= 0.0 {
            return None;
        }
        Some(py_round(self.spent_usd / self.total_usd * 100.0).clamp(0, 100))
    }

    /// Fraction of the bar that reads as "remaining" (filled).
    pub fn fill_fraction(&self) -> f64 {
        if self.total_usd > 0.0 {
            (self.remaining_usd / self.total_usd).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }
}

/// Mirror of Python's `UsageModel` (the wire-facing fields).
#[derive(Debug, Clone, PartialEq)]
pub struct BillingUsageVerdict {
    pub available: bool,
    pub status: String,
    pub plan_name: Option<String>,
    pub renews_at: Option<String>,
    pub renews_display: Option<String>,
    pub subscription_remaining_usd: Option<f64>,
    pub topup_remaining_usd: Option<f64>,
    pub total_spendable_usd: Option<f64>,
    pub plan_bar: Option<UsageBar>,
    pub topup_bar: Option<UsageBar>,
}

impl Default for BillingUsageVerdict {
    fn default() -> Self {
        Self::unavailable()
    }
}

impl BillingUsageVerdict {
    /// Python's fail-open `UsageModel(available=False)` (status stays `"free"`).
    pub fn unavailable() -> Self {
        Self {
            available: false,
            status: "free".to_string(),
            plan_name: None,
            renews_at: None,
            renews_display: None,
            subscription_remaining_usd: None,
            topup_remaining_usd: None,
            total_spendable_usd: None,
            plan_bar: None,
            topup_bar: None,
        }
    }

    /// Python `UsageModel.has_topup`: a positive top-up balance only.
    pub fn has_topup(&self) -> bool {
        self.topup_remaining_usd.is_some_and(|value| value > 0.0)
    }
}

/// Injected facts for the pure dollar-usage fold. The two impure inputs of the
/// Python fold — the portal fetch and `credits_tracker._window_seed_fields` —
/// arrive as `logged_in` / `window_plan`; the credit fields stay as raw JSON so
/// `_finite` filtering happens on this side too.
#[derive(Debug, Clone, Default)]
pub struct BillingUsageFacts {
    pub logged_in: bool,
    /// True when `_window_seed_fields(usage_window) is not None` (usage-window
    /// plans have no credit bars and render `available=False`).
    pub window_plan: bool,
    pub subscription_credits_remaining: Value,
    pub purchased_credits_remaining: Value,
    pub total_usable_credits: Value,
    pub plan_name: Option<String>,
    pub renews_at: Option<String>,
    pub monthly_credits: Value,
    /// Injected `paid_service_access`; only `Some(false)` means "depleted".
    pub paid_service_access: Option<bool>,
}

/// Pure fold of injected dollar facts, mirroring Python
/// `usage_model_from_account` (which is fail-open; this side is total).
pub fn billing_usage_verdict(facts: &BillingUsageFacts) -> BillingUsageVerdict {
    if !facts.logged_in || facts.window_plan {
        return BillingUsageVerdict::unavailable();
    }
    let sub = finite(&facts.subscription_credits_remaining);
    let topup = finite(&facts.purchased_credits_remaining);
    let total_usable = finite(&facts.total_usable_credits);
    let monthly = finite(&facts.monthly_credits);

    let has_plan = facts
        .plan_name
        .as_deref()
        .is_some_and(|name| !name.is_empty())
        || monthly.is_some_and(|allowance| allowance > 0.0);
    let has_topup = topup.is_some_and(|balance| balance > 0.0);
    let parts: Vec<f64> = [sub, topup].into_iter().flatten().collect();
    let total_spendable =
        total_usable.or_else(|| (!parts.is_empty()).then(|| parts.iter().sum::<f64>()));

    let status = if facts.paid_service_access == Some(false) {
        "depleted"
    } else if !has_plan && !has_topup {
        "free"
    } else if total_spendable.is_some_and(|value| value < LOW_BALANCE_THRESHOLD_USD) {
        "low"
    } else {
        "healthy"
    };

    let plan_bar = monthly
        .filter(|allowance| *allowance > 0.0)
        .and_then(|allowance| {
            sub.map(|remaining| UsageBar {
                kind: "plan".to_string(),
                remaining_usd: remaining.min(allowance).max(0.0),
                total_usd: allowance,
                spent_usd: (allowance - remaining).max(0.0),
            })
        });
    let topup_bar = topup
        .filter(|balance| *balance > 0.0)
        .map(|balance| UsageBar {
            kind: "topup".to_string(),
            remaining_usd: balance,
            total_usd: balance,
            spent_usd: 0.0,
        });

    BillingUsageVerdict {
        available: true,
        status: status.to_string(),
        plan_name: facts.plan_name.clone(),
        renews_at: facts.renews_at.clone(),
        renews_display: facts
            .renews_at
            .as_deref()
            .and_then(|text| format_renews(Some(text))),
        subscription_remaining_usd: sub,
        topup_remaining_usd: topup,
        total_spendable_usd: total_spendable,
        plan_bar,
        topup_bar,
    }
}

// ---------------------------------------------------------------------------
// Wire round-trip (Python `usage_model_wire` / `usage_model_from_wire`)
// ---------------------------------------------------------------------------

fn bar_to_json(bar: &UsageBar) -> Value {
    json!({
        "kind": bar.kind,
        "remaining_usd": bar.remaining_usd,
        "total_usd": bar.total_usd,
        "spent_usd": bar.spent_usd,
    })
}

fn bar_from_json(value: &Value) -> Option<UsageBar> {
    let object = value.as_object()?;
    Some(UsageBar {
        kind: object.get("kind")?.as_str()?.to_string(),
        remaining_usd: object.get("remaining_usd")?.as_f64()?,
        total_usd: object.get("total_usd")?.as_f64()?,
        spent_usd: object.get("spent_usd")?.as_f64()?,
    })
}

fn optional_string(object: &Map<String, Value>, key: &str) -> Option<String> {
    object.get(key).and_then(Value::as_str).map(str::to_string)
}

/// Python `usage_model_wire`: `asdict(model)` when available, else `None`.
pub fn usage_model_wire(model: &BillingUsageVerdict) -> Option<Value> {
    if !model.available {
        return None;
    }
    let text = |value: &Option<String>| -> Value {
        value
            .as_ref()
            .map(|s| Value::String(s.clone()))
            .unwrap_or(Value::Null)
    };
    let number = |value: Option<f64>| -> Value { value.map(Value::from).unwrap_or(Value::Null) };
    let bar = |value: &Option<UsageBar>| -> Value {
        value.as_ref().map(bar_to_json).unwrap_or(Value::Null)
    };
    Some(json!({
        "available": true,
        "status": model.status,
        "plan_name": text(&model.plan_name),
        "renews_at": text(&model.renews_at),
        "renews_display": text(&model.renews_display),
        "subscription_remaining_usd": number(model.subscription_remaining_usd),
        "topup_remaining_usd": number(model.topup_remaining_usd),
        "total_spendable_usd": number(model.total_spendable_usd),
        "plan_bar": bar(&model.plan_bar),
        "topup_bar": bar(&model.topup_bar),
    }))
}

/// Python `usage_model_from_wire`: rebuild a model from known fields, dropping
/// keys from newer owners. `None` for a non-object or a missing required field
/// (where Python would raise).
pub fn usage_model_from_wire(value: &Value) -> Option<BillingUsageVerdict> {
    let object = value.as_object()?;
    Some(BillingUsageVerdict {
        available: object.get("available")?.as_bool()?,
        status: object.get("status")?.as_str()?.to_string(),
        plan_name: optional_string(object, "plan_name"),
        renews_at: optional_string(object, "renews_at"),
        renews_display: optional_string(object, "renews_display"),
        subscription_remaining_usd: object
            .get("subscription_remaining_usd")
            .and_then(Value::as_f64),
        topup_remaining_usd: object.get("topup_remaining_usd").and_then(Value::as_f64),
        total_spendable_usd: object.get("total_spendable_usd").and_then(Value::as_f64),
        plan_bar: object.get("plan_bar").and_then(bar_from_json),
        topup_bar: object.get("topup_bar").and_then(bar_from_json),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalar_helpers_match_python() {
        assert_eq!(finite(&json!(true)), None);
        assert_eq!(finite(&json!("12.5")), None);
        assert_eq!(finite(&json!(14.5)), Some(14.5));
        assert_eq!(fmt_usd(None), "$0.00");
        assert_eq!(fmt_usd(Some(1234.5)), "$1,234.50");
        assert_eq!(fmt_usd(Some(-2.5)), "$-2.50");
    }

    #[test]
    fn renew_and_bar_edge_cases() {
        assert_eq!(
            format_renews(Some("2026-7-4")).as_deref(),
            Some("Jul 4, 2026")
        );
        assert_eq!(
            format_renews(Some("20260724")).as_deref(),
            Some("Jul 24, 2026")
        );
        assert_eq!(
            format_renews(Some("2026-13-45")).as_deref(),
            Some("2026-13-45")
        );
        let bar = UsageBar {
            kind: "plan".to_string(),
            remaining_usd: 2.5,
            total_usd: 20.0,
            spent_usd: 17.5,
        };
        assert_eq!(bar.pct_used(), Some(88)); // Python round(87.5) -> 88
    }
}
