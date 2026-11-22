//! F3 usage / cost / anchor pure helpers.
//!
//! Ports the deterministic, side-effect-free half of three Python modules:
//! - `agent/usage_pricing.py`: `normalize_usage` (including `_usage_field`,
//!   `_first_nonzero`, the three usage-shape tables, `cache_write_tiers`),
//!   `format_cost_label`, and the arithmetic core of `estimate_usage_cost`
//!   (whole-request context tier + per-bucket Decimal price build-up).
//! - `agent/turn_usage.py`: the pure fold of one response's usage into canonical
//!   buckets and `CanonicalUsage.__add__` (the tool-round total). The stateful
//!   half (agent counters, compressor latch, state.db queue, logging) stays
//!   Python-owned.
//! - `agent/usage_anchor.py`: `message_fingerprint`, `_priced_prefix_fingerprint`,
//!   `capture_usage_anchor`, `_anchor_matches`, `_serialize`.
//!
//! No network, no clock, no config/file reads: pricing comes from an injected
//! [`PriceTable`]. Anchors are decided against an injected message list. Byte
//! parity is replayed by `tests/usage_ledger_parity.rs` against
//! `migration/fixtures/usage_ledger.json`.
//!
//! PARTIAL (deliberately out of scope — recorded in the generator):
//! - price *lookup* (`resolve_billing_route` / `get_pricing_entry` / provider
//!   profiles / served service-tier and fast-mode tables) is Python-owned;
//!   this module consumes the resolved rates via [`PriceTable`].
//! - `anchored_context_tokens`' rough delta estimate needs
//!   `estimate_messages_tokens_rough` (image cost + stale-thinking stripping);
//!   [`AnchorDecision::Live`] returns the base total and delta slice so callers
//!   can compose `model_meta::estimate_tokens_rough` themselves.
//! - Fingerprint JSON uses wire scalars; Python's `repr`/float quirks for
//!   non-wire objects are not reachable over `Value`.

#![forbid(unsafe_code)]

use serde_json::{Map, Value, json};

use crate::auth::sha256_digest;
use crate::relay::canonical_json;

// ---------------------------------------------------------------------------
// Python-flavoured scalar readers (total: never panic on malformed wire data)
// ---------------------------------------------------------------------------

/// Python truthiness of a JSON value (`not obj` on the Python side).
fn py_truthy(v: &Value) -> bool {
    match v {
        Value::Null | Value::Bool(false) => false,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Number(n) => !n.as_f64().is_some_and(|f| f == 0.0),
        Value::Bool(true) => true,
    }
}

fn digits_to_i128(digits: &str) -> Option<i128> {
    if digits.is_empty() {
        return None;
    }
    digits.parse::<i128>().ok()
}

/// `int(value)` semantics for a JSON scalar, or `None` where Python raises
/// `TypeError`/`ValueError`. Floats truncate toward zero; bools are 0/1.
fn py_int_strict(v: &Value) -> Option<i64> {
    match v {
        Value::Null => Some(0),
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
        Value::String(s) => s.trim().parse::<i64>().ok(),
        Value::Array(_) | Value::Object(_) => None,
    }
}

/// `int(value or 0)`: falsy values degrade to 0 before the conversion.
fn py_int_or_zero(v: &Value) -> Option<i64> {
    if !py_truthy(v) {
        Some(0)
    } else {
        py_int_strict(v)
    }
}

/// Total version of Python `int(value or 0)` for usage counters (unparseable
/// values count as 0, matching `_usage_field`'s `except Exception: return 0`).
fn py_int(v: &Value) -> i64 {
    py_int_or_zero(v).unwrap_or(0)
}

/// `_usage_field(obj, *path)`: the first `if not obj: return 0` is why a missing
/// hop (modelled as null) short-circuits, and negative counters are clamped.
fn usage_field(obj: &Value, path: &[&str]) -> i64 {
    let mut current = obj;
    for hop in path {
        if !py_truthy(current) {
            return 0;
        }
        current = current.get(*hop).unwrap_or(&Value::Null);
    }
    py_int(current).max(0)
}

fn first_nonzero(obj: &Value, paths: &[&[&str]]) -> i64 {
    for path in paths {
        let value = usage_field(obj, path);
        if value != 0 {
            return value;
        }
    }
    0
}

// ---------------------------------------------------------------------------
// normalize_usage
// ---------------------------------------------------------------------------

/// Canonical token buckets for one response, mirroring Python `CanonicalUsage`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsageFacts {
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub reasoning_tokens: i64,
    pub request_count: i64,
    /// Granted cache-write TTLs (`cache_write_by_ttl` in Python). Per-response
    /// detail: dropped by [`UsageFacts::add_assign`] like `CanonicalUsage.__add__`.
    pub cache_write_by_ttl: Vec<(String, i64)>,
}

impl UsageFacts {
    /// `input + cache_read + cache_write`.
    pub fn prompt_tokens(&self) -> i64 {
        self.input_tokens + self.cache_read_tokens + self.cache_write_tokens
    }

    /// `prompt_tokens + output_tokens`.
    pub fn total_tokens(&self) -> i64 {
        self.prompt_tokens() + self.output_tokens
    }

    /// `CanonicalUsage.__add__`: sum bucket counters, keep `raw_usage` and
    /// `cache_write_by_ttl` out of a multi-call figure.
    pub fn add_assign(&mut self, other: &UsageFacts) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.cache_read_tokens += other.cache_read_tokens;
        self.cache_write_tokens += other.cache_write_tokens;
        self.reasoning_tokens += other.reasoning_tokens;
        self.request_count += other.request_count;
    }
}

type PathGroups = &'static [&'static [&'static str]];

struct Shape {
    input: PathGroups,
    output: PathGroups,
    cache_read: PathGroups,
    cache_write: PathGroups,
    /// Anthropic reports uncached input directly; Codex/Chat totals include
    /// the cache buckets and must subtract them back out.
    uncached_input: bool,
}

const SHAPE_ANTHROPIC: Shape = Shape {
    input: &[&["input_tokens"]],
    output: &[&["output_tokens"]],
    cache_read: &[&["cache_read_input_tokens"]],
    cache_write: &[&["cache_creation_input_tokens"]],
    uncached_input: true,
};

const SHAPE_CODEX: Shape = Shape {
    input: &[&["input_tokens"]],
    output: &[&["output_tokens"]],
    cache_read: &[&["input_tokens_details", "cached_tokens"]],
    cache_write: &[
        &["input_tokens_details", "cache_write_tokens"],
        &["input_tokens_details", "cache_creation_tokens"],
    ],
    uncached_input: false,
};

const SHAPE_CHAT: Shape = Shape {
    input: &[&["prompt_tokens"], &["input_tokens"]],
    output: &[&["completion_tokens"], &["output_tokens"]],
    cache_read: &[
        &["prompt_tokens_details", "cached_tokens"],
        &["cache_read_input_tokens"],
        &["prompt_cache_hit_tokens"],
        &["cached_tokens"],
    ],
    cache_write: &[
        &["prompt_tokens_details", "cache_write_tokens"],
        &["prompt_tokens_details", "cache_creation_input_tokens"],
        &["cache_creation_input_tokens"],
        &["cache_write_tokens"],
    ],
    uncached_input: false,
};

const REASONING_PATHS: &[&[&str]] = &[
    &["output_tokens_details", "reasoning_tokens"],
    &["completion_tokens_details", "reasoning_tokens"],
    &["output_tokens_details", "thinking_tokens"],
];

const CACHE_TIER_PATHS: &[(&str, &[&str])] = &[
    ("5m", &["cache_creation", "ephemeral_5m_input_tokens"]),
    ("1h", &["cache_creation", "ephemeral_1h_input_tokens"]),
    (
        "30m",
        &[
            "input_tokens_details",
            "cache_write_tokens_details",
            "ttl_30m_tokens",
        ],
    ),
    (
        "12h",
        &[
            "input_tokens_details",
            "cache_write_tokens_details",
            "ttl_12h_tokens",
        ],
    ),
];

/// Full Python `normalize_usage(response_usage, provider=..., api_mode=...)`.
pub fn normalize_usage_for(
    response: &Value,
    provider: Option<&str>,
    api_mode: Option<&str>,
) -> UsageFacts {
    if !py_truthy(response) {
        // Python returns `CanonicalUsage()` here — request_count defaults to 1.
        return UsageFacts {
            request_count: 1,
            ..UsageFacts::default()
        };
    }
    let provider_name = provider.unwrap_or("").trim().to_lowercase();
    let mode = api_mode.unwrap_or("").trim().to_lowercase();
    let shape = if mode == "anthropic_messages" || provider_name == "anthropic" {
        &SHAPE_ANTHROPIC
    } else if mode == "codex_responses" {
        &SHAPE_CODEX
    } else {
        &SHAPE_CHAT
    };

    let prompt_total = first_nonzero(response, shape.input);
    let output_tokens = first_nonzero(response, shape.output);
    let cache_read_tokens = first_nonzero(response, shape.cache_read);
    let cache_write_tokens = first_nonzero(response, shape.cache_write);
    let input_tokens = if shape.uncached_input {
        prompt_total
    } else {
        prompt_total
            .saturating_sub(cache_read_tokens)
            .saturating_sub(cache_write_tokens)
            .max(0)
    };
    let reasoning_tokens = first_nonzero(response, REASONING_PATHS);
    let cache_write_by_ttl = CACHE_TIER_PATHS
        .iter()
        .filter_map(|(tier, path)| {
            let tokens = usage_field(response, path);
            (tokens != 0).then(|| ((*tier).to_string(), tokens))
        })
        .collect();

    UsageFacts {
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens,
        reasoning_tokens,
        request_count: 1,
        cache_write_by_ttl,
    }
}

/// Convenience form: `provider`/`api_mode` are read from the usage payload
/// when present. Pass [`normalize_usage_for`] when the caller already knows the
/// route (as `record_response_usage` does).
pub fn normalize_usage(response: &Value) -> UsageFacts {
    let provider = response.get("provider").and_then(Value::as_str);
    let api_mode = response.get("api_mode").and_then(Value::as_str);
    normalize_usage_for(response, provider, api_mode)
}

// ---------------------------------------------------------------------------
// Injected prices and exact Decimal arithmetic (no floating point)
// ---------------------------------------------------------------------------

/// A finite decimal rate, `mantissa * 10^-scale`, parsed like Python
/// `Decimal(str(value))` (trailing zeros of the input are significant).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rate {
    mantissa: i128,
    scale: u32,
}

impl Rate {
    pub fn parse(text: &str) -> Option<Rate> {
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
            Some(Rate {
                mantissa: mantissa.checked_mul(factor)?,
                scale: 0,
            })
        } else {
            Some(Rate {
                mantissa,
                scale: u32::try_from(scale).ok()?,
            })
        }
    }
}

/// Exact non-binary monetary amount, `mantissa * 10^-scale`. Addition aligns
/// scales like `Decimal.__add__` (no trailing-zero stripping).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Amount {
    mantissa: i128,
    scale: u32,
}

impl Amount {
    /// `Decimal(tokens) * rate / Decimal(1_000_000)`. Decimal's division keeps
    /// the dividend exponent but removes only as many trailing zeros as the
    /// division by `10^6` actually consumes (a zero dividend keeps `rate.scale`).
    fn from_bucket(tokens: i64, rate: Rate) -> Option<Amount> {
        let mut mantissa = i128::from(tokens).checked_mul(rate.mantissa)?;
        let mut removed = 0u32;
        while removed < 6 && mantissa % 10 == 0 {
            mantissa /= 10;
            removed += 1;
        }
        Some(Amount {
            mantissa,
            scale: rate.scale.checked_add(6 - removed)?,
        })
    }

    /// `Decimal(request_count) * request_cost`: multiplication keeps the scale.
    fn from_request(count: i64, rate: Rate) -> Option<Amount> {
        Some(Amount {
            mantissa: i128::from(count).checked_mul(rate.mantissa)?,
            scale: rate.scale,
        })
    }

    fn add(self, other: Amount) -> Option<Amount> {
        let scale = self.scale.max(other.scale);
        let left = self
            .mantissa
            .checked_mul(10_i128.checked_pow(scale - self.scale)?)?;
        let right = other
            .mantissa
            .checked_mul(10_i128.checked_pow(scale - other.scale)?)?;
        Some(Amount {
            mantissa: left.checked_add(right)?,
            scale,
        })
    }

    pub fn is_zero(&self) -> bool {
        self.mantissa == 0
    }

    /// Python `str(Decimal(...))` for the accumulated amount.
    pub fn to_decimal_string(&self) -> String {
        render_scaled(self.mantissa, self.scale)
    }

    /// `f"{amount:.Nf}"` with Python's default `ROUND_HALF_EVEN`.
    fn format_fixed(&self, places: u32) -> String {
        if self.scale <= places {
            let factor = 10_i128.saturating_pow(places - self.scale);
            return render_scaled(self.mantissa.saturating_mul(factor), places);
        }
        let divisor = 10_i128.saturating_pow(self.scale - places);
        let mut coefficient = self.mantissa / divisor;
        let remainder = self.mantissa % divisor;
        let twice = remainder.saturating_mul(2);
        if twice > divisor || (twice == divisor && coefficient % 2 != 0) {
            coefficient += 1;
        }
        render_scaled(coefficient, places)
    }

    fn below_subcent(&self) -> bool {
        self.mantissa
            .checked_mul(100)
            .is_some_and(|scaled| scaled < 10_i128.saturating_pow(self.scale))
    }
}

/// Render `value = coefficient * 10^-scale` with exactly `places` fraction digits.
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

/// Exact Python `format_cost_label`: zero, sub-cent 4dp (never a zero-looking
/// label), or 2dp.
pub fn format_cost_label(amount: &Amount) -> String {
    if amount.is_zero() {
        return "$0.00".to_string();
    }
    if amount.below_subcent() {
        let label = format!("~${}", amount.format_fixed(4));
        return if label == "~$0.0000" {
            "~$<0.0001".to_string()
        } else {
            label
        };
    }
    format!("~${}", amount.format_fixed(2))
}

/// The already-resolved price inputs `estimate_usage_cost` needs. Construct it
/// from an injected JSON blob with [`PriceTable::from_json`]; the crate never
/// fetches prices itself.
#[derive(Debug, Clone, Default)]
pub struct PriceTable {
    pub input: Option<Rate>,
    pub output: Option<Rate>,
    pub cache_read: Option<Rate>,
    pub cache_write: Option<Rate>,
    pub request: Option<Rate>,
    pub tier_threshold_tokens: Option<i64>,
    pub input_above: Option<Rate>,
    pub output_above: Option<Rate>,
    pub cache_read_above: Option<Rate>,
    pub cache_write_above: Option<Rate>,
    /// Python's `billing_mode == "subscription_included"` short-circuit.
    pub included_route: bool,
}

fn opt_rate(value: Option<&Value>) -> Option<Rate> {
    match value {
        Some(Value::String(s)) => Rate::parse(s),
        Some(Value::Number(n)) => Rate::parse(&n.to_string()),
        _ => None,
    }
}

impl PriceTable {
    pub fn from_json(value: &Value) -> Option<PriceTable> {
        if !value.is_object() {
            return None;
        }
        Some(PriceTable {
            input: opt_rate(value.get("input")),
            output: opt_rate(value.get("output")),
            cache_read: opt_rate(value.get("cache_read")),
            cache_write: opt_rate(value.get("cache_write")),
            request: opt_rate(value.get("request")),
            tier_threshold_tokens: value.get("tier_threshold_tokens").and_then(Value::as_i64),
            input_above: opt_rate(value.get("input_above")),
            output_above: opt_rate(value.get("output_above")),
            cache_read_above: opt_rate(value.get("cache_read_above")),
            cache_write_above: opt_rate(value.get("cache_write_above")),
            included_route: value
                .get("included_route")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }
}

/// One priced response. `amount` is `None` for Python's `_unknown_cost`.
#[derive(Debug, Clone)]
pub struct PricedCall {
    pub usage: UsageFacts,
    pub amount: Option<Amount>,
    pub label: String,
    pub status: &'static str,
    pub note: Option<&'static str>,
}

fn unknown(usage: &UsageFacts, note: &'static str) -> PricedCall {
    PricedCall {
        usage: usage.clone(),
        amount: None,
        label: "n/a".to_string(),
        status: "unknown",
        note: Some(note),
    }
}

/// Pure arithmetic core of Python `estimate_usage_cost` after route/price
/// resolution and served-tier selection (both injected via [`PriceTable`]).
pub fn price_call(usage: &UsageFacts, table: &PriceTable) -> PricedCall {
    if table.included_route {
        return PricedCall {
            usage: usage.clone(),
            amount: Some(Amount {
                mantissa: 0,
                scale: 0,
            }),
            label: "included".to_string(),
            status: "included",
            note: None,
        };
    }

    let above = table
        .tier_threshold_tokens
        .is_some_and(|threshold| usage.prompt_tokens() > threshold);
    let pick = |base: Option<Rate>, high: Option<Rate>| {
        if above { high.or(base) } else { base }
    };
    let buckets: [(i64, Option<Rate>, &'static str); 4] = [
        (usage.input_tokens, pick(table.input, table.input_above), ""),
        (
            usage.output_tokens,
            pick(table.output, table.output_above),
            "",
        ),
        (
            usage.cache_read_tokens,
            pick(table.cache_read, table.cache_read_above),
            "cache-read pricing unavailable for route",
        ),
        (
            usage.cache_write_tokens,
            pick(table.cache_write, table.cache_write_above),
            "cache-write pricing unavailable for route",
        ),
    ];

    let mut amount: Option<Amount> = None;
    for (tokens, rate, note) in buckets {
        let Some(rate) = rate else {
            if tokens != 0 {
                return unknown(usage, note);
            }
            continue;
        };
        let Some(part) = Amount::from_bucket(tokens, rate) else {
            return unknown(usage, note);
        };
        amount = match amount {
            None => Some(part),
            Some(current) => match current.add(part) {
                Some(sum) => Some(sum),
                None => return unknown(usage, note),
            },
        };
    }

    if let Some(rate) = table.request {
        if usage.request_count != 0 {
            let Some(part) = Amount::from_request(usage.request_count, rate) else {
                return unknown(usage, "");
            };
            amount = match amount {
                None => Some(part),
                Some(current) => match current.add(part) {
                    Some(sum) => Some(sum),
                    None => return unknown(usage, ""),
                },
            };
        }
    }

    let amount = amount.unwrap_or(Amount {
        mantissa: 0,
        scale: 0,
    });
    PricedCall {
        usage: usage.clone(),
        label: format_cost_label(&amount),
        status: "estimated",
        note: None,
        amount: Some(amount),
    }
}

/// Turn-level totals: `CanonicalUsage.__add__` over every tool round plus the
/// exact sum of priced calls.
#[derive(Debug, Clone)]
pub struct TurnTotals {
    pub usage: UsageFacts,
    pub amount_usd: Option<Amount>,
    pub priced_calls: usize,
    pub total_calls: usize,
}

pub fn aggregate_turn(calls: &[PricedCall]) -> TurnTotals {
    let mut usage = UsageFacts {
        request_count: 0,
        ..UsageFacts::default()
    };
    let mut amount: Option<Amount> = None;
    let mut priced_calls = 0;
    for call in calls {
        usage.add_assign(&call.usage);
        if let Some(part) = call.amount {
            priced_calls += 1;
            amount = match amount {
                None => Some(part),
                Some(current) => current.add(part),
            };
        }
    }
    TurnTotals {
        usage,
        amount_usd: amount,
        priced_calls,
        total_calls: calls.len(),
    }
}

// ---------------------------------------------------------------------------
// Usage anchor / cache-state decision
// ---------------------------------------------------------------------------

const FINGERPRINT_KEYS: [&str; 5] = [
    "role",
    "content",
    "api_content",
    "tool_call_id",
    "tool_calls",
];

fn hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Python `message_fingerprint`: sha256 of the sorted-key, compact, ASCII JSON
/// projection of a message's provider-visible fields.
pub fn message_fingerprint(message: &Value) -> Option<String> {
    let object = message.as_object()?;
    let mut payload = Map::new();
    for key in FINGERPRINT_KEYS {
        if let Some(value) = object.get(key) {
            if !value.is_null() {
                payload.insert(key.to_string(), value.clone());
            }
        }
    }
    let raw = canonical_json(&Value::Object(payload));
    Some(hex(&sha256_digest(raw.as_bytes())))
}

/// Python `_priced_prefix_fingerprint`: digest of `[[role, fp], ...]` for the
/// priced prefix, so a compaction that rewrites earlier rows fails closed.
fn priced_prefix_fingerprint(messages: &[Value], base_count: usize) -> Option<String> {
    if base_count == 0 || messages.len() < base_count {
        return None;
    }
    let mut pairs: Vec<Value> = Vec::with_capacity(base_count);
    for message in &messages[..base_count] {
        let fingerprint = message_fingerprint(message)?;
        let role = message.get("role").cloned().unwrap_or(Value::Null);
        pairs.push(Value::Array(vec![role, Value::String(fingerprint)]));
    }
    let raw = canonical_json(&Value::Array(pairs));
    Some(hex(&sha256_digest(raw.as_bytes())))
}

/// Mirror of Python's `capture_usage_anchor` result / `_serialize` shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageAnchor {
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub base_count: usize,
    pub base_last_role: Option<String>,
    pub base_last_fp: Option<String>,
    pub base_prefix_fp: Option<String>,
}

impl UsageAnchor {
    /// Python `_serialize`: the persisted anchor must carry both fingerprints
    /// and positive prompt/count fields.
    pub fn from_json(value: &Value) -> Option<UsageAnchor> {
        let object = value.as_object()?;
        let integer = |key: &str| object.get(key).and_then(Value::as_i64);
        let prompt_tokens = integer("prompt_tokens")?;
        let completion_tokens = integer("completion_tokens").unwrap_or(0);
        let base_count = integer("base_count")?;
        let base_last_fp = object.get("base_last_fp").and_then(Value::as_str);
        let base_prefix_fp = object.get("base_prefix_fp").and_then(Value::as_str);
        if prompt_tokens <= 0 || base_count <= 0 {
            return None;
        }
        if base_last_fp.is_none_or(str::is_empty) || base_prefix_fp.is_none_or(str::is_empty) {
            return None;
        }
        Some(UsageAnchor {
            prompt_tokens,
            completion_tokens: completion_tokens.max(0),
            base_count: usize::try_from(base_count).ok()?,
            base_last_role: object
                .get("base_last_role")
                .and_then(Value::as_str)
                .map(str::to_string),
            base_last_fp: base_last_fp.map(str::to_string),
            base_prefix_fp: base_prefix_fp.map(str::to_string),
        })
    }

    pub fn to_json(&self) -> Value {
        let text = |value: &Option<String>| -> Value {
            value
                .as_ref()
                .map(|s| Value::String(s.clone()))
                .unwrap_or(Value::Null)
        };
        json!({
            "prompt_tokens": self.prompt_tokens,
            "completion_tokens": self.completion_tokens,
            "base_count": self.base_count,
            "base_last_role": text(&self.base_last_role),
            "base_last_fp": text(&self.base_last_fp),
            "base_prefix_fp": text(&self.base_prefix_fp),
        })
    }
}

/// Python `capture_usage_anchor`: `None` when usage is unusable or no messages
/// were priced; otherwise a verified snapshot of the priced transcript prefix.
pub fn capture_usage_anchor(
    prompt_tokens: &Value,
    completion_tokens: &Value,
    messages: &[Value],
) -> Option<UsageAnchor> {
    let prompt = py_int_or_zero(prompt_tokens)?;
    let completion = py_int_or_zero(completion_tokens)?;
    if prompt <= 0 || messages.is_empty() {
        return None;
    }
    let last = messages.last()?;
    Some(UsageAnchor {
        prompt_tokens: prompt,
        completion_tokens: completion.max(0),
        base_count: messages.len(),
        base_last_role: last.get("role").and_then(Value::as_str).map(str::to_string),
        base_last_fp: message_fingerprint(last),
        base_prefix_fp: priced_prefix_fingerprint(messages, messages.len()),
    })
}

/// Python `_anchor_matches`: role + last-row fingerprint + whole priced-prefix
/// fingerprint must all still hold.
pub fn anchor_matches(messages: &[Value], anchor: &UsageAnchor) -> bool {
    if anchor.base_count == 0 || messages.len() < anchor.base_count {
        return false;
    }
    let Some(base) = messages.get(anchor.base_count - 1) else {
        return false;
    };
    if base.get("role").and_then(Value::as_str) != anchor.base_last_role.as_deref() {
        return false;
    }
    let Some(last_fp) = anchor.base_last_fp.as_deref() else {
        return false;
    };
    if last_fp.is_empty() || message_fingerprint(base).as_deref() != Some(last_fp) {
        return false;
    }
    let Some(prefix_fp) = anchor.base_prefix_fp.as_deref() else {
        return false;
    };
    !prefix_fp.is_empty()
        && priced_prefix_fingerprint(messages, anchor.base_count).as_deref() == Some(prefix_fp)
}

/// Cache-state classification an anchored context read must make.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnchorDecision {
    /// No anchor installed: the context must be fully estimated.
    Unanchored,
    /// Anchor exists but the priced prefix changed (compaction/splice/rewind):
    /// fail closed to full estimation.
    Stale,
    /// Anchor is live: use its base total plus a rough estimate of the delta.
    Live {
        prompt_plus_completion: i64,
        /// Messages after the priced prefix, minus the anchored reply (already
        /// counted in `completion_tokens`), as in `anchored_context_tokens`.
        delta_messages: usize,
    },
}

pub fn anchor_decision(messages: &[Value], anchor: Option<&UsageAnchor>) -> AnchorDecision {
    let Some(anchor) = anchor else {
        return AnchorDecision::Unanchored;
    };
    if !anchor_matches(messages, anchor) {
        return AnchorDecision::Stale;
    }
    let mut delta = messages.len().saturating_sub(anchor.base_count);
    if delta > 0
        && messages
            .get(anchor.base_count)
            .and_then(|message| message.get("role"))
            .and_then(Value::as_str)
            == Some("assistant")
    {
        delta -= 1;
    }
    AnchorDecision::Live {
        prompt_plus_completion: anchor.prompt_tokens + anchor.completion_tokens,
        delta_messages: delta,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_shapes_and_precedence() {
        let chat = normalize_usage_for(
            &json!({"prompt_tokens": 100, "completion_tokens": 20,
                    "prompt_tokens_details": {"cached_tokens": 40, "cache_write_tokens": 10}}),
            Some("openai"),
            Some("chat_completions"),
        );
        assert_eq!(
            (
                chat.input_tokens,
                chat.cache_read_tokens,
                chat.cache_write_tokens
            ),
            (50, 40, 10)
        );
        let anthropic = normalize_usage_for(
            &json!({"input_tokens": 30, "output_tokens": 5,
                    "cache_read_input_tokens": 12, "cache_creation_input_tokens": 7}),
            None,
            Some("anthropic_messages"),
        );
        assert_eq!(anthropic.input_tokens, 30);
        assert_eq!(anthropic.prompt_tokens(), 49);
        assert_eq!(anchor_decision(&[], None), AnchorDecision::Unanchored);
    }

    #[test]
    fn price_and_label_exact_decimal() {
        let table = PriceTable::from_json(&json!({
            "input": "5.00", "output": "25.00", "cache_read": "0.50", "cache_write": "6.25"
        }))
        .expect("table");
        let usage = normalize_usage_for(
            &json!({"prompt_tokens": 1000, "completion_tokens": 40,
                    "prompt_tokens_details": {"cached_tokens": 200}}),
            None,
            None,
        );
        let priced = price_call(&usage, &table);
        let amount = priced.amount.expect("priced");
        assert_eq!(amount.to_decimal_string(), "0.0051");
        assert_eq!(format_cost_label(&amount), "~$0.0051");
        let totals = aggregate_turn(&[priced]);
        assert_eq!(totals.total_calls, 1);
        assert_eq!(totals.usage.prompt_tokens(), 1000);
    }
}
