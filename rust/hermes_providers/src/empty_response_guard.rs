//! F3 empty-response-guard PURE decisions.
//!
//! Ports the deterministic, injected-facts-only half of
//! `agent/empty_response_guard.py`: settings resolution, the enabled/threshold
//! attribute fallbacks, zero-output evidence, streak recording, the
//! deterministic-empty test, the cost-aware retry budget and the retry/abort
//! gate that `agent/turn_empty_response.py::_retry_empty` applies to those
//! results. No clock, env, fs, network, config file or LLM read happens here —
//! every input arrives in `GuardFacts` (or as a JSON `Value` for the config
//! section).
//!
//! Functions ported verbatim (same names, same fail-open ordering):
//! `resolve_guard_settings`, `guard_enabled`, `_cost_threshold_usd` (exposed as
//! `cost_threshold`), `_zero_output` (exposed as `zero_output`),
//! `record_empty_attempt`'s pure state fold (exposed as `record_attempt`),
//! `deterministic_empty`, `empty_retry_budget`, `streak_cost_usd`.
//! `retry_verdict` is the composite gate transcribed from
//! `agent/turn_empty_response.py::_retry_empty` lines 119–125 (the real guard
//! functions do not expose a combined verdict); its variants are exactly the
//! outcomes that gate can produce.
//!
//! Deliberately out of scope: `_normalized_usage`, `normalize_usage` and
//! `estimate_usage_cost` (the pricing/usage layer, owned by `usage_ledger`),
//! which produce the injected `CanonicalUsage` and `Usd` facts; side-effecting
//! agent attribute writes, logs and status buffers; non-ASCII case folding in
//! YAML string bools; and Python Decimals beyond `i128` mantissa / `u32` scale.
//!
//! Byte-parity is enforced by `tests/empty_response_guard_parity.rs` against
//! fixtures recorded from the pinned Python
//! (`migration/gen_empty_response_guard_fixtures.py`).

#![forbid(unsafe_code)]

use std::cmp::Ordering;

use serde_json::Value;

/// Python `DEFAULT_EMPTY_RETRY_BUDGET`.
pub const DEFAULT_EMPTY_RETRY_BUDGET: u32 = 3;
/// Python `REDUCED_EMPTY_RETRY_BUDGET`.
pub const REDUCED_EMPTY_RETRY_BUDGET: u32 = 1;
/// Python `DEFAULT_COST_THRESHOLD_USD = Decimal("0.25")`, as its decimal text.
pub const DEFAULT_COST_THRESHOLD_TEXT: &str = "0.25";
/// Python `DEFAULT_GUARD_ENABLED`.
pub const DEFAULT_GUARD_ENABLED: bool = true;

fn digits_to_i128(digits: &str) -> Option<i128> {
    if digits.is_empty() {
        return None;
    }
    digits.parse::<i128>().ok()
}

/// Render `coefficient * 10^-places` with exactly `places` fraction digits
/// (Python `str(Decimal(...))` keeps trailing zeros).
fn render_scaled(coefficient: i128, places: u32) -> String {
    let sign = if coefficient < 0 { "-" } else { "" };
    let mut digits = coefficient.unsigned_abs().to_string();
    if places == 0 {
        return format!("{sign}{digits}");
    }
    let width = places as usize;
    if digits.len() <= width {
        digits = format!("{}{}", "0".repeat(width - digits.len() + 1), digits);
    }
    let split = digits.len() - width;
    format!("{sign}{}.{}", &digits[..split], &digits[split..])
}

/// Exact non-binary USD amount, `mantissa * 10^-scale`, parsed like Python
/// `Decimal(str(value))`. Used for the threshold comparison (`>=`) and the
/// strictly-positive checks in `_cost_threshold_usd`, `record_empty_attempt`
/// and `streak_cost_usd`.
#[derive(Debug, Clone, Copy)]
pub struct Usd {
    mantissa: i128,
    scale: u32,
}

impl Usd {
    /// Python `Decimal("0.25")`.
    pub fn default_threshold() -> Self {
        Self {
            mantissa: 25,
            scale: 2,
        }
    }

    /// Python `Decimal(0)` — the streak accumulator's initial value.
    pub fn zero() -> Self {
        Self {
            mantissa: 0,
            scale: 0,
        }
    }

    /// Parse the decimal text of a Python `Decimal`. Rejects non-finite and
    /// malformed values (the caller then falls back to schema defaults).
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        let (body, exponent) = match text.find(['e', 'E']) {
            Some(at) => (&text[..at], text[at + 1..].parse::<i64>().ok()?),
            None => (text, 0),
        };
        let (negative, unsigned) = if let Some(rest) = body.strip_prefix('-') {
            (true, rest)
        } else if let Some(rest) = body.strip_prefix('+') {
            (false, rest)
        } else {
            (false, body)
        };
        let mut digits = String::new();
        let mut decimals = 0i64;
        let mut seen_dot = false;
        for c in unsigned.chars() {
            if c == '.' {
                if seen_dot {
                    return None;
                }
                seen_dot = true;
            } else if c.is_ascii_digit() {
                digits.push(c);
                if seen_dot {
                    decimals += 1;
                }
            } else {
                return None;
            }
        }
        let mut mantissa = digits_to_i128(&digits)?;
        if negative {
            mantissa = -mantissa;
        }
        let scale = decimals.checked_sub(exponent)?;
        if scale < 0 {
            let factor = 10_i128.checked_pow(u32::try_from(-scale).ok()?)?;
            Some(Self {
                mantissa: mantissa.checked_mul(factor)?,
                scale: 0,
            })
        } else {
            Some(Self {
                mantissa,
                scale: u32::try_from(scale).ok()?,
            })
        }
    }

    /// Python `value > 0` for the positivity guards.
    pub fn is_positive(&self) -> bool {
        self.mantissa > 0
    }

    /// Python `Decimal.__add__` scale alignment; `None` on i128 overflow (the
    /// caller fails open by dropping the accumulated streak cost).
    pub fn checked_add(self, other: Self) -> Option<Self> {
        let scale = self.scale.max(other.scale);
        let factor = |delta: u32| 10_i128.checked_pow(delta);
        Some(Self {
            mantissa: self
                .mantissa
                .checked_mul(factor(scale - self.scale)?)?
                .checked_add(other.mantissa.checked_mul(factor(scale - other.scale)?)?)?,
            scale,
        })
    }

    /// Python `str(Decimal(...))`.
    pub fn to_decimal_string(&self) -> String {
        render_scaled(self.mantissa, self.scale)
    }

    /// Exact ordering after aligning scales. Saturating arithmetic keeps the
    /// comparison total even for out-of-range exponents (both operands are
    /// non-negative monetary amounts on the parity wire slice).
    fn cmp_scaled(&self, other: &Self) -> Ordering {
        let scale = self.scale.max(other.scale);
        let left = self
            .mantissa
            .saturating_mul(10_i128.saturating_pow(scale - self.scale));
        let right = other
            .mantissa
            .saturating_mul(10_i128.saturating_pow(scale - other.scale));
        left.cmp(&right)
    }
}

impl PartialEq for Usd {
    fn eq(&self, other: &Self) -> bool {
        self.cmp_scaled(other) == Ordering::Equal
    }
}

impl Eq for Usd {}

impl PartialOrd for Usd {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Usd {
    fn cmp(&self, other: &Self) -> Ordering {
        self.cmp_scaled(other)
    }
}

/// Python `section.get(...)` values translated to JSON for the wire slice.
/// A `Decimal` agent attribute is tagged `{"decimal": "..."}` because JSON has
/// no Decimal type; other non-bool attribute types are tagged `{"other": ...}`
/// and fall back to the schema default just like Python's `isinstance` guards.
/// JSON `null` means absent-or-None (Python's `getattr` default and an explicit
/// `None` collapse to the same outcome).
fn decimal_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Faithful port of `agent.empty_response_guard.py::resolve_guard_settings`:
/// malformed YAML shapes and values fall back to the schema defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GuardSettings {
    pub enabled: bool,
    pub threshold: Usd,
}

impl GuardSettings {
    pub fn defaults() -> Self {
        Self {
            enabled: DEFAULT_GUARD_ENABLED,
            threshold: Usd::default_threshold(),
        }
    }
}

/// `resolve_guard_settings(section)` — `None`/non-dict → schema defaults;
/// string bools follow Python's `("0", "false", "no", "off")` false set.
pub fn resolve_guard_settings(section: Option<&Value>) -> GuardSettings {
    let Some(Value::Object(map)) = section else {
        return GuardSettings::defaults();
    };

    let enabled = match map.get("enabled") {
        Some(Value::String(s)) => !matches!(
            s.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        ),
        Some(Value::Bool(b)) => *b,
        _ => DEFAULT_GUARD_ENABLED,
    };

    let threshold = match map.get("cost_threshold_usd") {
        Some(Value::Bool(_)) | None | Some(Value::Null) => Usd::default_threshold(),
        Some(raw) => decimal_text(raw)
            .and_then(|text| Usd::parse(&text))
            .filter(|candidate| candidate.is_positive())
            .unwrap_or_else(Usd::default_threshold),
    };

    GuardSettings { enabled, threshold }
}

/// `guard_enabled(agent)`: only a real bool attribute counts; a string such as
/// `"false"` on the agent object falls back to the enabled default (the YAML
/// string conversion happens only in `resolve_guard_settings`).
pub fn guard_enabled(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(b)) => *b,
        _ => DEFAULT_GUARD_ENABLED,
    }
}

/// `_cost_threshold_usd(agent)`: only a `Decimal` attribute (tagged
/// `{"decimal": "..."}` on the wire) with a positive value counts.
pub fn cost_threshold(value: Option<&Value>) -> Usd {
    match value {
        Some(Value::Object(map)) => match map.get("decimal").and_then(Value::as_str) {
            Some(text) => Usd::parse(text)
                .filter(|candidate| candidate.is_positive())
                .unwrap_or_else(Usd::default_threshold),
            None => Usd::default_threshold(),
        },
        _ => Usd::default_threshold(),
    }
}

/// Canonical usage injected in place of `normalize_usage`'s output (the
/// pricing/usage layer is out of scope). `None` on a field means Python's
/// `getattr` default: `output_tokens` → `None`, `prompt_tokens` → `0`,
/// `reasoning_tokens` → `0`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CanonicalUsage {
    pub output_tokens: Option<i64>,
    pub prompt_tokens: Option<i64>,
    pub reasoning_tokens: Option<i64>,
}

/// Outcome of `_zero_output`: `(usage_present, zero_output)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsageEvidence {
    pub usage_present: bool,
    pub zero_output: bool,
}

/// `_zero_output(agent, response)` over injected canonical usage. Missing
/// usage, missing `output_tokens` and a non-positive `prompt_tokens` all fail
/// open; reasoning tokens are real generation.
pub fn zero_output(usage: Option<&CanonicalUsage>) -> UsageEvidence {
    let Some(usage) = usage else {
        return UsageEvidence {
            usage_present: false,
            zero_output: false,
        };
    };
    let Some(output) = usage.output_tokens else {
        return UsageEvidence {
            usage_present: false,
            zero_output: false,
        };
    };
    if usage.prompt_tokens.unwrap_or(0) <= 0 {
        return UsageEvidence {
            usage_present: false,
            zero_output: false,
        };
    }
    let reasoning = usage.reasoning_tokens.unwrap_or(0);
    UsageEvidence {
        usage_present: true,
        zero_output: output.saturating_add(reasoning) == 0,
    }
}

/// One `EmptyAttempt` in the current streak; `signature` is
/// `(model, provider, finish_reason)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmptyAttempt {
    pub model: String,
    pub provider: String,
    pub finish_reason: String,
    pub usage_present: bool,
    pub zero_output: bool,
    pub observed_generation: bool,
}

impl EmptyAttempt {
    pub fn signature(&self) -> (&str, &str, &str) {
        (
            self.model.as_str(),
            self.provider.as_str(),
            self.finish_reason.as_str(),
        )
    }
}

/// All injected facts the guard decisions need. `attempt_cost` is the
/// best-effort `_estimate_attempt_cost` result for the current response;
/// `streak_cost` is the accumulated `_empty_streak_cost_usd`; `retries` is
/// `agent._empty_content_retries`; `empty_candidate` is the loop's
/// `_retry_empty` precondition.
#[derive(Debug, Clone, PartialEq)]
pub struct GuardFacts {
    pub enabled: bool,
    pub threshold: Usd,
    pub attempts: Vec<EmptyAttempt>,
    pub streak_cost: Option<Usd>,
    pub retries: u32,
    pub attempt_cost: Option<Usd>,
    pub empty_candidate: bool,
}

/// Pure state fold of `record_empty_attempt`: a zero retry counter clears the
/// previous streak (honouring every counter-reset site), then the attempt is
/// appended and a strictly positive cost estimate is accumulated.
pub fn record_attempt(facts: &mut GuardFacts, attempt: EmptyAttempt, cost: Option<Usd>) {
    if facts.retries == 0 {
        facts.attempts.clear();
        facts.streak_cost = Some(Usd::zero());
    }
    facts.attempts.push(attempt);
    if let Some(cost) = cost.filter(|cost| cost.is_positive()) {
        let prior = facts.streak_cost.unwrap_or_else(Usd::zero);
        facts.streak_cost = prior.checked_add(cost);
    }
}

/// `deterministic_empty(agent)`: at least two attempts with one identical
/// signature and *uniform* evidence — either every attempt proves zero output
/// with usage, or every attempt lacks usage and observed generation. Mixed
/// evidence fails open.
pub fn deterministic_empty(facts: &GuardFacts) -> bool {
    if !facts.enabled {
        return false;
    }
    if facts.attempts.len() < 2 {
        return false;
    }
    let first = &facts.attempts[0];
    let same_signature = facts
        .attempts
        .iter()
        .all(|attempt| attempt.signature() == first.signature());
    let usage_proves_empty = facts
        .attempts
        .iter()
        .all(|attempt| attempt.usage_present && attempt.zero_output);
    let response_proves_empty = facts
        .attempts
        .iter()
        .all(|attempt| !attempt.usage_present && !attempt.observed_generation);
    same_signature && (usage_proves_empty || response_proves_empty)
}

/// `empty_retry_budget(agent, response)`: 3, or 1 when a single attempt's
/// estimated cost is at least the configured threshold. Disabled guards and
/// unknown-cost attempts keep the default.
pub fn empty_retry_budget(facts: &GuardFacts) -> u32 {
    if !facts.enabled {
        return DEFAULT_EMPTY_RETRY_BUDGET;
    }
    if facts
        .attempt_cost
        .is_some_and(|cost| cost >= facts.threshold)
    {
        return REDUCED_EMPTY_RETRY_BUDGET;
    }
    DEFAULT_EMPTY_RETRY_BUDGET
}

/// `streak_cost_usd(agent)`: the accumulated estimate only when known and
/// strictly positive.
pub fn streak_cost_usd(facts: &GuardFacts) -> Option<Usd> {
    facts.streak_cost.filter(|cost| cost.is_positive())
}

/// The retry/abort outcome vocabulary of
/// `agent/turn_empty_response.py::_retry_empty`: the guard either engages a
/// budgeted retry (full or reduced) or skips straight past the retry ladder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardVerdict {
    /// `_empty_candidate` was false: no guard budget applies.
    NotCandidate { budget: u32 },
    /// Deterministic empty — skip remaining retries, go to the fallback chain.
    DeterministicAbort { budget: u32 },
    /// `_empty_content_retries >= budget` — retries exhausted.
    BudgetExhaustedAbort { budget: u32 },
    /// Retry under the legacy/default budget (3).
    RetryFull { budget: u32 },
    /// Retry under the cost-reduced budget (1).
    RetryReduced { budget: u32 },
}

impl GuardVerdict {
    /// Stable snake_case kind, used for fixture replay.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NotCandidate { .. } => "not_candidate",
            Self::DeterministicAbort { .. } => "abort_deterministic",
            Self::BudgetExhaustedAbort { .. } => "abort_budget_exhausted",
            Self::RetryFull { .. } => "retry_full",
            Self::RetryReduced { .. } => "retry_reduced",
        }
    }

    /// The budget Python computed for this attempt (the default when the
    /// candidate check short-circuits).
    pub fn budget(&self) -> u32 {
        match self {
            Self::NotCandidate { budget }
            | Self::DeterministicAbort { budget }
            | Self::BudgetExhaustedAbort { budget }
            | Self::RetryFull { budget }
            | Self::RetryReduced { budget } => *budget,
        }
    }

    /// Python's `if not (empty_candidate and retries < budget and not
    /// deterministic)` gate: true exactly when the loop retries.
    pub fn retries(&self) -> bool {
        matches!(self, Self::RetryFull { .. } | Self::RetryReduced { .. })
    }
}

/// Composite of the real guard helpers and the `_retry_empty` gate. The
/// evaluation order mirrors Python: candidate first (budget defaults), then
/// deterministic-empty, then the budget comparison.
pub fn retry_verdict(facts: &GuardFacts) -> GuardVerdict {
    if !facts.empty_candidate {
        return GuardVerdict::NotCandidate {
            budget: DEFAULT_EMPTY_RETRY_BUDGET,
        };
    }
    let budget = empty_retry_budget(facts);
    if deterministic_empty(facts) {
        return GuardVerdict::DeterministicAbort { budget };
    }
    if facts.retries >= budget {
        return GuardVerdict::BudgetExhaustedAbort { budget };
    }
    if budget < DEFAULT_EMPTY_RETRY_BUDGET {
        GuardVerdict::RetryReduced { budget }
    } else {
        GuardVerdict::RetryFull { budget }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn settings_string_bool_and_threshold_fallbacks() {
        let section = json!({"enabled": "FALSE", "cost_threshold_usd": "1.50"});
        let settings = resolve_guard_settings(Some(&section));
        assert!(!settings.enabled);
        assert_eq!(settings.threshold, Usd::parse("1.50").expect("threshold"));
        assert_eq!(resolve_guard_settings(None), GuardSettings::defaults());
        let negative = json!({"cost_threshold_usd": -1});
        assert_eq!(
            resolve_guard_settings(Some(&negative)).threshold,
            Usd::default_threshold()
        );
    }

    #[test]
    fn attribute_guards_distinguish_strings_from_decimals() {
        assert!(guard_enabled(Some(&json!("false"))));
        assert!(!guard_enabled(Some(&json!(false))));
        let decimal = json!({"decimal": "5.00"});
        assert_eq!(
            cost_threshold(Some(&decimal)),
            Usd::parse("5.00").expect("threshold")
        );
        let other = json!({"other": "banana"});
        assert_eq!(cost_threshold(Some(&other)), Usd::default_threshold());
    }

    #[test]
    fn zero_output_requires_prompt_tokens_and_excludes_reasoning() {
        let none = UsageEvidence {
            usage_present: false,
            zero_output: false,
        };
        assert_eq!(zero_output(None), none);
        assert_eq!(zero_output(Some(&CanonicalUsage::default())), none);
        let empty = CanonicalUsage {
            output_tokens: Some(0),
            prompt_tokens: Some(100),
            reasoning_tokens: Some(0),
        };
        assert_eq!(
            zero_output(Some(&empty)),
            UsageEvidence {
                usage_present: true,
                zero_output: true,
            }
        );
        let reasoning = CanonicalUsage {
            output_tokens: Some(0),
            prompt_tokens: Some(100),
            reasoning_tokens: Some(128),
        };
        assert_eq!(
            zero_output(Some(&reasoning)),
            UsageEvidence {
                usage_present: true,
                zero_output: false,
            }
        );
    }

    #[test]
    fn deterministic_empty_needs_uniform_evidence() {
        let mut facts = GuardFacts {
            enabled: true,
            threshold: Usd::default_threshold(),
            attempts: Vec::new(),
            streak_cost: None,
            retries: 2,
            attempt_cost: None,
            empty_candidate: true,
        };
        let attempt = |usage_present, zero_output, observed_generation| EmptyAttempt {
            model: "m".to_string(),
            provider: "p".to_string(),
            finish_reason: "stop".to_string(),
            usage_present,
            zero_output,
            observed_generation,
        };
        record_attempt(&mut facts, attempt(true, true, false), None);
        record_attempt(&mut facts, attempt(true, true, false), None);
        assert!(deterministic_empty(&facts));
        assert_eq!(retry_verdict(&facts).as_str(), "abort_deterministic");

        facts.attempts[1].zero_output = false;
        assert!(!deterministic_empty(&facts));
        assert_eq!(retry_verdict(&facts).as_str(), "retry_full");
    }

    #[test]
    fn reduced_budget_exhaustion_and_streak_cost() {
        let mut facts = GuardFacts {
            enabled: true,
            threshold: Usd::default_threshold(),
            attempts: Vec::new(),
            streak_cost: None,
            retries: 1,
            attempt_cost: Usd::parse("0.80"),
            empty_candidate: true,
        };
        let attempt = EmptyAttempt {
            model: "m".to_string(),
            provider: "p".to_string(),
            finish_reason: "stop".to_string(),
            usage_present: true,
            zero_output: false,
            observed_generation: false,
        };
        record_attempt(&mut facts, attempt.clone(), Usd::parse("1.10"));
        record_attempt(&mut facts, attempt, Usd::parse("1.23"));
        assert_eq!(streak_cost_usd(&facts), Usd::parse("2.33"));
        assert_eq!(empty_retry_budget(&facts), REDUCED_EMPTY_RETRY_BUDGET);
        assert_eq!(retry_verdict(&facts).as_str(), "abort_budget_exhausted");

        facts.retries = 0;
        let fresh = EmptyAttempt {
            model: "m".to_string(),
            provider: "p".to_string(),
            finish_reason: "stop".to_string(),
            usage_present: true,
            zero_output: false,
            observed_generation: false,
        };
        record_attempt(&mut facts, fresh, Usd::parse("1.00"));
        assert_eq!(streak_cost_usd(&facts), Usd::parse("1.00"));
    }
}
