//! F3 billing-view pure helpers.
//!
//! Ports the deterministic, side-effect-free half of `agent/billing_view.py`:
//! money parsing/formatting, card display, org-role/capability status
//! classification, charge-amount validation and the raw-payload parsers that
//! build a `BillingState`. Every decision is made over injected facts — there
//! is no network, clock, env, file or credential lookup here. The impure fetch
//! builders (`fetch_portal_state`, `build_billing_state`, the dev-fixture
//! builder and `new_idempotency_key`) stay Python-owned.
//!
//! [`BillingFacts`] is the injected raw `/api/billing/state` payload;
//! [`billing_verdict`] folds it into a [`BillingVerdict`] of display strings and
//! status booleans. Byte parity is replayed by `tests/billing_view_parity.rs`
//! against `migration/fixtures/billing_view.json`.
//!
//! PARTIAL (honest gaps, none reachable from the recorded wire shapes):
//! - Non-finite Decimal strings (`NaN`, `Infinity`) are rejected by
//!   [`parse_money`] as unparseable; Python accepts them and would print
//!   `$NaN` / `$Infinity`. Server money is a finite decimal string.
//! - `str(Decimal)` is reproduced for plain and scientific exponent forms,
//!   but Python's 28-digit quantize context ceiling and alternate exponent
//!   spellings (`1e3` vs `1E+3` normalise identically here) are not modelled.
//! - `-0.0` renders as `$0` here versus Python's `$-0`.
//! - float-valued JSON numbers use Rust's shortest float spelling; Python's
//!   `repr` differs for extreme magnitudes. Server money is a decimal string.

#![forbid(unsafe_code)]

use std::cmp::Ordering;

use serde_json::{Map, Value};

/// U+00B7 MIDDLE DOT, four of them, between a card brand and its last4.
const CARD_DOTS: &str = "\u{00b7}\u{00b7}\u{00b7}\u{00b7}";
/// U+2014 EM DASH, used for `format_money(None)` and card provenance display.
const EM_DASH: &str = "\u{2014}";

// ---------------------------------------------------------------------------
// Money: exact decimal display and validation (no binary floating point)
// ---------------------------------------------------------------------------

/// Python `str(Decimal(...))` projection from a decimal body, its exponent and
/// sign. Plain notation below `1e-6`, scientific otherwise (Python's rule).
fn decimal_str(raw_digits: &str, exponent: i32, negative: bool) -> String {
    let stripped = raw_digits.trim_start_matches('0');
    let digits = if stripped.is_empty() { "0" } else { stripped };
    let adjusted = digits.len() as i64 + i64::from(exponent) - 1;
    let mut out = if exponent <= 0 && adjusted >= -6 {
        if exponent == 0 {
            digits.to_string()
        } else {
            let split = digits.len() as i64 + i64::from(exponent);
            if split <= 0 {
                format!("0.{}{}", "0".repeat((-split) as usize), digits)
            } else {
                let at = split as usize;
                format!("{}.{}", &digits[..at], &digits[at..])
            }
        }
    } else {
        let coefficient = if digits.len() == 1 {
            digits.to_string()
        } else {
            format!("{}.{}", &digits[..1], &digits[1..])
        };
        let sign = if adjusted >= 0 { '+' } else { '-' };
        format!("{}E{}{}", coefficient, sign, adjusted.abs())
    };
    if negative {
        out.insert(0, '-');
    }
    out
}

/// A finite decimal money value. `mantissa * 10^-scale` is the numeric value;
/// `wire` is the exact `str(Decimal)` spelling kept for serialization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Money {
    mantissa: i128,
    scale: u32,
    wire: String,
}

impl Money {
    fn parse(text: &str) -> Option<Money> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        let lowered = text.to_ascii_lowercase();
        if lowered.contains("nan") || lowered.contains("inf") {
            return None;
        }
        let (body, exponent) = match text.find(['e', 'E']) {
            Some(at) => (&text[..at], text[at + 1..].parse::<i32>().ok()?),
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
        let mut decimals = 0i32;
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
        if digits.is_empty() {
            return None;
        }
        let dec_exp = exponent.checked_sub(decimals)?;
        let wire = decimal_str(&digits, dec_exp, negative);
        let mut mantissa = digits.parse::<i128>().ok()?;
        if negative {
            mantissa = -mantissa;
        }
        let scale = -i64::from(dec_exp);
        if scale < 0 {
            let factor = 10_i128.checked_pow(u32::try_from(-scale).ok()?)?;
            Some(Money {
                mantissa: mantissa.checked_mul(factor)?,
                scale: 0,
                wire,
            })
        } else {
            Some(Money {
                mantissa,
                scale: u32::try_from(scale).ok()?,
                wire,
            })
        }
    }

    /// Python `str(Decimal)` spelling for the wire.
    pub fn to_wire_string(&self) -> &str {
        &self.wire
    }

    fn is_integral(&self) -> bool {
        if self.scale == 0 {
            return true;
        }
        10_i128
            .checked_pow(self.scale)
            .is_some_and(|factor| self.mantissa % factor == 0)
    }

    fn integral_value(&self) -> i128 {
        if self.scale == 0 {
            return self.mantissa;
        }
        10_i128
            .checked_pow(self.scale)
            .map(|factor| self.mantissa / factor)
            .unwrap_or(self.mantissa)
    }

    /// Whether `value != value.quantize(Decimal("0.01"))` (a non-zero digit
    /// past the second decimal place).
    fn has_subcent(&self) -> bool {
        if self.scale <= 2 {
            return false;
        }
        match 10_i128.checked_pow(self.scale - 2) {
            Some(factor) => self.mantissa % factor != 0,
            None => true,
        }
    }

    /// Value rounded to whole cents with Python's default ROUND_HALF_EVEN.
    fn cents(&self) -> i128 {
        if self.scale <= 2 {
            return self
                .mantissa
                .saturating_mul(10_i128.saturating_pow(2 - self.scale));
        }
        let Some(divisor) = 10_i128.checked_pow(self.scale - 2) else {
            return self.mantissa;
        };
        let magnitude = self.mantissa.unsigned_abs();
        let d = divisor as u128;
        let mut quotient = magnitude / d;
        let remainder = magnitude % d;
        let twice = remainder.saturating_mul(2);
        if twice > d || (twice == d && quotient % 2 == 1) {
            quotient += 1;
        }
        let rounded = i128::try_from(quotient).unwrap_or(i128::MAX);
        if self.mantissa < 0 { -rounded } else { rounded }
    }

    fn as_f64(&self) -> f64 {
        self.mantissa as f64 / 10_f64.powi(self.scale as i32)
    }
}

fn compare_money(left: &Money, right: &Money) -> Ordering {
    let scale = left.scale.max(right.scale);
    let left_factor = 10_i128.checked_pow(scale - left.scale);
    let right_factor = 10_i128.checked_pow(scale - right.scale);
    match (left_factor, right_factor) {
        (Some(lf), Some(rf)) => match (
            left.mantissa.checked_mul(lf),
            right.mantissa.checked_mul(rf),
        ) {
            (Some(l), Some(r)) => l.cmp(&r),
            _ => left.as_f64().total_cmp(&right.as_f64()),
        },
        _ => left.as_f64().total_cmp(&right.as_f64()),
    }
}

/// Python `parse_money`: a decimal string (defensively int/float) -> Money, or
/// `None` for anything unparseable. Never raises.
pub fn parse_money(value: &Value) -> Option<Money> {
    match value {
        Value::Null => None,
        Value::String(text) => Money::parse(text),
        Value::Number(number) => {
            if let Some(integer) = number.as_i64() {
                Some(Money {
                    wire: integer.to_string(),
                    mantissa: i128::from(integer),
                    scale: 0,
                })
            } else if let Some(integer) = number.as_u64() {
                Some(Money {
                    wire: integer.to_string(),
                    mantissa: i128::from(integer),
                    scale: 0,
                })
            } else {
                let float = number.as_f64()?;
                if !float.is_finite() {
                    return None;
                }
                let text = float.to_string();
                let text = if float.fract() == 0.0
                    && !text.contains('.')
                    && !text.contains('e')
                    && !text.contains('E')
                {
                    format!("{text}.0")
                } else {
                    text
                };
                Money::parse(&text)
            }
        }
        Value::Bool(_) | Value::Array(_) | Value::Object(_) => None,
    }
}

/// Insert `,` every three digits from the right (Python's `",f"` spec).
fn group_digits(digits: &str) -> String {
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, c) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Python `format_money`: `$X` for whole dollars, `$X.YY` (exactly 2dp)
/// otherwise; `None` -> em dash. `grouped=True` adds thousands separators.
pub fn format_money(value: Option<&Money>, grouped: bool) -> String {
    let Some(money) = value else {
        return EM_DASH.to_string();
    };
    if money.is_integral() {
        let whole = money.integral_value();
        let digits = whole.unsigned_abs().to_string();
        let digits = if grouped {
            group_digits(&digits)
        } else {
            digits
        };
        let sign = if whole < 0 { "-" } else { "" };
        return format!("${sign}{digits}");
    }
    let cents = money.cents();
    let mut digits = cents.unsigned_abs().to_string();
    if digits.len() <= 2 {
        digits = format!("{}{}", "0".repeat(3 - digits.len()), digits);
    }
    let split = digits.len() - 2;
    let integer = if grouped {
        group_digits(&digits[..split])
    } else {
        digits[..split].to_string()
    };
    let sign = if cents < 0 { "-" } else { "" };
    format!("${sign}{integer}.{}", &digits[split..])
}

// ---------------------------------------------------------------------------
// Card display (Python CardInfo properties)
// ---------------------------------------------------------------------------

/// Resolved card-on-file rung to "why THIS card?" label. Unknown rungs render
/// no label so older servers degrade cleanly (Python `_CARD_PROVENANCE_LABELS`).
fn card_provenance(rung: &str) -> Option<&'static str> {
    match rung {
        "subPin" => Some("the card on your subscription"),
        "customerDefault" => Some("your default card saved on the portal"),
        "autoRefill" => Some("your auto-reload card"),
        _ => None,
    }
}

/// Mirror of Python's frozen `CardInfo` dataclass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardInfo {
    pub brand: String,
    pub last4: String,
    pub resolved_via: Option<String>,
}

impl CardInfo {
    /// A Link method has no last4: brand alone, not an empty mask.
    pub fn masked(&self) -> String {
        if self.last4.is_empty() {
            self.brand.clone()
        } else {
            format!("{} {}{}", self.brand, CARD_DOTS, self.last4)
        }
    }

    pub fn provenance(&self) -> Option<&'static str> {
        self.resolved_via.as_deref().and_then(card_provenance)
    }

    /// `Visa ····4242 — the card on your subscription`; masked only when the
    /// provenance is unknown.
    pub fn display(&self) -> String {
        match self.provenance() {
            Some(label) => format!("{} {} {}", self.masked(), EM_DASH, label),
            None => self.masked(),
        }
    }
}

// ---------------------------------------------------------------------------
// Sub-structure dataclasses and parsers
// ---------------------------------------------------------------------------

/// Python `PaymentMethodInfo`; `kind` is settled at parse time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaymentMethodInfo {
    pub kind: String,
    pub brand: Option<String>,
    pub last4: Option<String>,
    pub wallet: Option<String>,
    pub email: Option<String>,
    pub resolved_via: Option<String>,
    pub raw_kind: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonthlyCap {
    pub limit_usd: Option<Money>,
    pub spent_this_month_usd: Option<Money>,
    pub is_default_ceiling: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoReloadCard {
    pub kind: String,
    pub payment_method_id: Option<String>,
    pub brand: Option<String>,
    pub last4: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoReload {
    pub enabled: bool,
    pub threshold_usd: Option<Money>,
    pub reload_to_usd: Option<Money>,
    pub card: Option<AutoReloadCard>,
}

/// Python truthiness of a JSON scalar (`bool(value)`).
fn py_bool(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|float| float != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(object) => !object.is_empty(),
    }
}

fn optional_str(object: &Map<String, Value>, key: &str) -> Option<String> {
    object.get(key).and_then(Value::as_str).map(str::to_string)
}

fn as_object(value: Option<&Value>) -> Option<&Map<String, Value>> {
    value.and_then(Value::as_object)
}

/// Python `_dict_parser`-wrapped `_parse_card`.
pub fn parse_card(raw: &Value) -> Option<CardInfo> {
    let object = raw.as_object()?;
    let brand = object.get("brand")?.as_str()?;
    let last4 = object.get("last4")?.as_str()?;
    Some(CardInfo {
        brand: brand.to_string(),
        last4: last4.to_string(),
        resolved_via: optional_str(object, "resolvedVia"),
    })
}

/// Python `_parse_payment_method`: settle the kind so downstream consumers only
/// see fields that belong to it.
pub fn parse_payment_method(raw: &Value) -> Option<PaymentMethodInfo> {
    let object = raw.as_object()?;
    let kind = object.get("kind")?.as_str()?;
    let resolved_via = optional_str(object, "resolvedVia");
    let brand = optional_str(object, "brand");
    let last4 = optional_str(object, "last4");
    if kind == "card"
        && brand.as_deref().is_some_and(|s| !s.is_empty())
        && last4.as_deref().is_some_and(|s| !s.is_empty())
    {
        return Some(PaymentMethodInfo {
            kind: "card".to_string(),
            brand,
            last4,
            wallet: optional_str(object, "wallet"),
            email: None,
            resolved_via,
            raw_kind: None,
        });
    }
    if kind == "link" {
        return Some(PaymentMethodInfo {
            kind: "link".to_string(),
            brand: None,
            last4: None,
            wallet: None,
            email: optional_str(object, "email"),
            resolved_via,
            raw_kind: None,
        });
    }
    Some(PaymentMethodInfo {
        kind: "unknown".to_string(),
        brand: None,
        last4: None,
        wallet: None,
        email: None,
        resolved_via,
        raw_kind: Some(kind.to_string()),
    })
}

/// Python `_parse_monthly_cap`.
pub fn parse_monthly_cap(raw: &Value) -> Option<MonthlyCap> {
    let object = raw.as_object()?;
    Some(MonthlyCap {
        limit_usd: parse_money(object.get("limitUsd").unwrap_or(&Value::Null)),
        spent_this_month_usd: parse_money(object.get("spentThisMonthUsd").unwrap_or(&Value::Null)),
        is_default_ceiling: py_bool(object.get("isDefaultCeiling").unwrap_or(&Value::Null)),
    })
}

/// Python `_parse_auto_reload_card`.
pub fn parse_auto_reload_card(raw: &Value) -> Option<AutoReloadCard> {
    let object = raw.as_object()?;
    let kind = object.get("kind")?.as_str()?;
    if kind != "canonical" && kind != "distinct" && kind != "none" {
        return None;
    }
    if kind != "distinct" {
        return Some(AutoReloadCard {
            kind: kind.to_string(),
            payment_method_id: None,
            brand: None,
            last4: None,
        });
    }
    Some(AutoReloadCard {
        kind: kind.to_string(),
        payment_method_id: optional_str(object, "paymentMethodId"),
        brand: optional_str(object, "brand"),
        last4: optional_str(object, "last4"),
    })
}

/// Python `_parse_auto_reload`.
pub fn parse_auto_reload(raw: &Value) -> Option<AutoReload> {
    let object = raw.as_object()?;
    Some(AutoReload {
        enabled: py_bool(object.get("enabled").unwrap_or(&Value::Null)),
        threshold_usd: parse_money(object.get("thresholdUsd").unwrap_or(&Value::Null)),
        reload_to_usd: parse_money(object.get("reloadToUsd").unwrap_or(&Value::Null)),
        card: parse_auto_reload_card(object.get("card").unwrap_or(&Value::Null)),
    })
}

/// Python `_parse_keep_going_on_credits`.
pub fn parse_keep_going_on_credits(raw: &Value) -> Option<bool> {
    as_object(Some(raw))
        .and_then(|object| object.get("enabled"))
        .and_then(Value::as_bool)
}

/// Python `parse_org_fields`: `(org dict or {}, canChangePlan if bool else None)`.
pub fn parse_org_fields(payload: &Value) -> (Map<String, Value>, Option<bool>) {
    let empty = Map::new();
    let org = as_object(payload.get("org")).cloned().unwrap_or(empty);
    let can_change_plan = payload.get("canChangePlan").and_then(Value::as_bool);
    (org, can_change_plan)
}

// ---------------------------------------------------------------------------
// BillingState + its status properties
// ---------------------------------------------------------------------------

/// Parsed `GET /api/billing/state` (the fail-open `logged_in=False` case is
/// built by the caller, as in Python).
#[derive(Debug, Clone, Default)]
pub struct BillingState {
    pub logged_in: bool,
    pub org_id: Option<String>,
    pub org_slug: Option<String>,
    pub org_name: Option<String>,
    pub role: Option<String>,
    pub can_change_plan_raw: Option<bool>,
    pub balance_usd: Option<Money>,
    pub cli_billing_enabled: bool,
    pub charge_presets: Vec<Money>,
    pub min_usd: Option<Money>,
    pub max_usd: Option<Money>,
    pub card: Option<CardInfo>,
    pub payment_method: Option<PaymentMethodInfo>,
    pub monthly_cap: Option<MonthlyCap>,
    pub auto_reload: Option<AutoReload>,
    pub keep_going_on_credits: Option<bool>,
    pub portal_url: Option<String>,
    pub error: Option<String>,
}

impl BillingState {
    /// Display-only legacy OWNER/ADMIN check (Python `OrgRoleCapability.is_admin`).
    pub fn is_admin(&self) -> bool {
        let role = self.role.as_deref().unwrap_or("").to_ascii_uppercase();
        matches!(role.as_str(), "OWNER" | "ADMIN")
    }

    /// Server capability when supplied, otherwise the legacy role fallback.
    pub fn can_change_plan(&self) -> bool {
        self.can_change_plan_raw.unwrap_or_else(|| self.is_admin())
    }

    /// Offer charge/auto-reload actions: capability AND the per-org kill switch.
    pub fn can_charge(&self) -> bool {
        self.can_change_plan() && self.cli_billing_enabled
    }
}

/// Python `billing_state_from_payload`: map a raw `/api/billing/state` dict.
pub fn billing_state_from_payload(payload: &Value, portal_url: Option<String>) -> BillingState {
    let (org, can_change_plan_raw) = parse_org_fields(payload);
    let empty = Map::new();
    let bounds = as_object(payload.get("bounds")).cloned().unwrap_or(empty);
    let presets = payload
        .get("chargePresets")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(parse_money)
        .collect();
    BillingState {
        logged_in: true,
        org_id: optional_str(&org, "id"),
        org_slug: optional_str(&org, "slug"),
        org_name: optional_str(&org, "name"),
        role: optional_str(&org, "role"),
        can_change_plan_raw,
        balance_usd: parse_money(payload.get("balanceUsd").unwrap_or(&Value::Null)),
        cli_billing_enabled: py_bool(payload.get("cliBillingEnabled").unwrap_or(&Value::Null)),
        charge_presets: presets,
        min_usd: parse_money(bounds.get("minUsd").unwrap_or(&Value::Null)),
        max_usd: parse_money(bounds.get("maxUsd").unwrap_or(&Value::Null)),
        card: parse_card(payload.get("card").unwrap_or(&Value::Null)),
        payment_method: parse_payment_method(payload.get("paymentMethod").unwrap_or(&Value::Null)),
        monthly_cap: parse_monthly_cap(payload.get("monthlyCap").unwrap_or(&Value::Null)),
        auto_reload: parse_auto_reload(payload.get("autoReload").unwrap_or(&Value::Null)),
        keep_going_on_credits: parse_keep_going_on_credits(
            payload.get("keepGoingOnCredits").unwrap_or(&Value::Null),
        ),
        portal_url,
        error: None,
    }
}

// ---------------------------------------------------------------------------
// Injected facts / composed verdict
// ---------------------------------------------------------------------------

/// Injected facts for the pure billing-view fold: the raw portal payload and
/// its already-resolved portal URL. No fetch happens on this side.
#[derive(Debug, Clone, Default)]
pub struct BillingFacts {
    pub payload: Value,
    pub portal_url: Option<String>,
}

/// Pure display/status verdict derived from [`BillingFacts`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BillingVerdict {
    pub logged_in: bool,
    pub is_admin: bool,
    pub can_change_plan: bool,
    pub can_charge: bool,
    pub balance_wire: Option<String>,
    pub balance_display: String,
    pub card_masked: Option<String>,
    pub card_provenance: Option<String>,
    pub card_display: Option<String>,
    pub payment_method_kind: Option<String>,
    pub monthly_cap_limit_display: Option<String>,
    pub auto_reload_threshold_display: Option<String>,
    pub auto_reload_target_display: Option<String>,
    pub charge_presets_display: Vec<String>,
    pub min_wire: Option<String>,
    pub max_wire: Option<String>,
    pub keep_going_on_credits: Option<bool>,
}

/// Compose the display + classification helpers into one verdict.
pub fn billing_verdict(facts: &BillingFacts) -> BillingVerdict {
    let state = billing_state_from_payload(&facts.payload, facts.portal_url.clone());
    BillingVerdict {
        logged_in: state.logged_in,
        is_admin: state.is_admin(),
        can_change_plan: state.can_change_plan(),
        can_charge: state.can_charge(),
        balance_wire: state
            .balance_usd
            .as_ref()
            .map(Money::to_wire_string)
            .map(str::to_string),
        balance_display: format_money(state.balance_usd.as_ref(), false),
        card_masked: state.card.as_ref().map(CardInfo::masked),
        card_provenance: state
            .card
            .as_ref()
            .and_then(CardInfo::provenance)
            .map(str::to_string),
        card_display: state.card.as_ref().map(CardInfo::display),
        payment_method_kind: state.payment_method.as_ref().map(|pm| pm.kind.clone()),
        monthly_cap_limit_display: state
            .monthly_cap
            .as_ref()
            .map(|cap| format_money(cap.limit_usd.as_ref(), false)),
        auto_reload_threshold_display: state
            .auto_reload
            .as_ref()
            .map(|auto| format_money(auto.threshold_usd.as_ref(), false)),
        auto_reload_target_display: state
            .auto_reload
            .as_ref()
            .map(|auto| format_money(auto.reload_to_usd.as_ref(), false)),
        charge_presets_display: state
            .charge_presets
            .iter()
            .map(|preset| format_money(Some(preset), false))
            .collect(),
        min_wire: state
            .min_usd
            .as_ref()
            .map(Money::to_wire_string)
            .map(str::to_string),
        max_wire: state
            .max_usd
            .as_ref()
            .map(Money::to_wire_string)
            .map(str::to_string),
        keep_going_on_credits: state.keep_going_on_credits,
    }
}

// ---------------------------------------------------------------------------
// Charge-amount validation
// ---------------------------------------------------------------------------

/// Python `AmountValidation` (wire-facing fields only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmountValidation {
    pub ok: bool,
    pub amount_wire: Option<String>,
    pub error: Option<String>,
}

fn invalid(error: &str) -> AmountValidation {
    AmountValidation {
        ok: false,
        amount_wire: None,
        error: Some(error.to_string()),
    }
}

/// Mirror of Python `validate_charge_amount`: bounds + multipleOf 0.01 for
/// instant UI feedback; the server remains authoritative.
pub fn validate_charge_amount(
    raw: &str,
    min_usd: Option<&Money>,
    max_usd: Option<&Money>,
) -> AmountValidation {
    let cleaned = raw.trim().trim_start_matches('$').trim();
    let Some(amount) = Money::parse(cleaned) else {
        return invalid("Enter a dollar amount, e.g. 100");
    };
    let zero = Money {
        mantissa: 0,
        scale: 0,
        wire: "0".to_string(),
    };
    if compare_money(&amount, &zero) != Ordering::Greater {
        return invalid("Amount must be greater than $0");
    }
    if amount.has_subcent() {
        return invalid("Amount can't be smaller than a cent");
    }
    if let Some(message) = min_usd.and_then(|min| {
        (compare_money(&amount, min) == Ordering::Less)
            .then(|| format!("Minimum is {}", format_money(Some(min), false)))
    }) {
        return invalid(&message);
    }
    if let Some(message) = max_usd.and_then(|max| {
        (compare_money(&amount, max) == Ordering::Greater)
            .then(|| format!("Maximum is {}", format_money(Some(max), false)))
    }) {
        return invalid(&message);
    }
    AmountValidation {
        ok: true,
        amount_wire: Some(amount.to_wire_string().to_string()),
        error: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn money_formatting_matches_python() {
        let whole = parse_money(&json!("1000")).expect("whole");
        assert_eq!(format_money(Some(&whole), false), "$1000");
        assert_eq!(format_money(Some(&whole), true), "$1,000");
        let fractional = parse_money(&json!("1234567.891")).expect("fractional");
        assert_eq!(format_money(Some(&fractional), false), "$1234567.89");
        assert_eq!(format_money(Some(&fractional), true), "$1,234,567.89");
        assert_eq!(format_money(None, false), EM_DASH);
        assert!(parse_money(&json!("abc")).is_none());
    }

    #[test]
    fn card_and_status_properties() {
        let card = parse_card(&json!({"brand": "Visa", "last4": "4242", "resolvedVia": "subPin"}))
            .expect("card");
        assert_eq!(card.masked(), "Visa \u{00b7}\u{00b7}\u{00b7}\u{00b7}4242");
        assert_eq!(card.provenance(), Some("the card on your subscription"));
        assert_eq!(
            card.display(),
            format!(
                "{} {} {}",
                card.masked(),
                EM_DASH,
                card.provenance().unwrap_or("")
            )
        );
        let state = BillingState {
            role: Some("MEMBER".to_string()),
            can_change_plan_raw: Some(true),
            cli_billing_enabled: true,
            ..BillingState::default()
        };
        assert!(!state.is_admin());
        assert!(state.can_change_plan());
        assert!(state.can_charge());
    }

    #[test]
    fn charge_validation_bounds() {
        let min = parse_money(&json!("5")).expect("min");
        let max = parse_money(&json!("500")).expect("max");
        assert!(validate_charge_amount("100", Some(&min), Some(&max)).ok);
        assert_eq!(
            validate_charge_amount("12.345", Some(&min), Some(&max))
                .error
                .as_deref(),
            Some("Amount can't be smaller than a cent")
        );
    }
}
