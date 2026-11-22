//! Pure prompt-cache clock / TTL helpers, ported from `agent/prompt_cache_clock.py`.
//!
//! This is the no-clock, no-agent, no-store, no-config slice: TTL tier lookup,
//! the GPT-5.6+ version test, route classification, the response verdict rules,
//! coverage folding and its two window ends, identity/expiry checks, and the
//! warm/cold clock decisions. Every time value is an injected `f64` seconds
//! stamp (`at` = a request's send time, `now` = the consumer's clock reading);
//! nothing here reads the wall clock, the environment, config, a store or the
//! filesystem, and nothing injects time into prompt content.
//!
//! The only impure dependency of Python's `classify_route`, `route_ttl_ceiling`
//! (a config/profile read), is injected here as `route_ceiling`. The host
//! predicates are the crate's existing pure `endpoint_resolve` helpers.
//!
//! Deterministic parity fixtures live in `migration/fixtures/prompt_cache_ttl.json`
//! (generator: `migration/gen_prompt_cache_ttl_fixtures.py`, which imports the
//! real Python helpers). `PARTIAL` by design: Python's `normalize_route_base_url`
//! and `base_url_host_matches` are the canonical route identity; the fixtures
//! feed already-normalized literal routes, so the Rust side compares them as-is.

use serde_json::Value;

use crate::endpoint_resolve::{base_url_host_matches, base_url_hostname};

// `agent/prompt_caching.py:184`, `agent/prompt_cache_clock.py:62-68`.
pub const STORAGE_UNAVAILABLE: i64 = -1;
pub const OPENAI_READ_FLOOR: &str = "30m";
pub const OPENAI_MAX_RETENTION_SECONDS: i64 = 86_400;
pub const IN_MEMORY_MAX_SECONDS: i64 = 3_600;

/// Python `TTL_SECONDS` lookup. `None` for a tier the clock catalog does not know.
pub fn ttl_seconds(tier: &str) -> Option<i64> {
    match tier {
        "5m" => Some(300),
        "30m" => Some(1_800),
        "1h" => Some(3_600),
        "12h" => Some(43_200),
        _ => None,
    }
}

fn or_default(value: &Option<String>, default: &str) -> String {
    match value {
        Some(text) if !text.is_empty() => text.clone(),
        _ => default.to_string(),
    }
}

fn opt_str(value: Option<&Value>) -> Option<String> {
    match value {
        Some(Value::String(text)) => Some(text.clone()),
        _ => None,
    }
}

fn str_field(value: &Value, key: &str) -> Option<String> {
    opt_str(value.get(key))
}

fn f64_field(value: &Value, key: &str) -> Option<f64> {
    value.get(key).and_then(Value::as_f64)
}

fn opt_f64_field(value: &Value, key: &str) -> Option<f64> {
    value.get(key).and_then(Value::as_f64)
}

fn i64_field(value: &Value, key: &str) -> Option<i64> {
    value.get(key).and_then(Value::as_i64)
}

fn opt_i64_field(value: &Value, key: &str) -> Option<i64> {
    value.get(key).and_then(Value::as_i64)
}

/// Parse the fixture's `[[key, value], ...]` shape into ordered pairs.
fn pairs_f64(value: Option<&Value>) -> Option<Vec<(String, f64)>> {
    let array = value?.as_array()?;
    array
        .iter()
        .map(|item| {
            let key = item.get(0)?.as_str()?.to_string();
            let val = item.get(1)?.as_f64()?;
            Some((key, val))
        })
        .collect()
}

fn pairs_i64(value: Option<&Value>) -> Option<Vec<(String, i64)>> {
    let array = value?.as_array()?;
    array
        .iter()
        .map(|item| {
            let key = item.get(0)?.as_str()?.to_string();
            let val = item.get(1)?.as_i64()?;
            Some((key, val))
        })
        .collect()
}

fn route_from_array(value: Option<&Value>) -> Option<RouteKey> {
    let array = value?.as_array()?;
    Some(RouteKey {
        provider: array.first()?.as_str()?.to_string(),
        base_url: array.get(1)?.as_str()?.to_string(),
        model: array.get(2)?.as_str()?.to_string(),
    })
}

fn parse_digits_saturating(text: &str) -> i64 {
    let mut n = 0i64;
    for byte in text.bytes() {
        n = n.saturating_mul(10).saturating_add((byte - b'0') as i64);
    }
    n
}

// ── Vocabulary enums ─────────────────────────────────────────────────────────

/// Confidence ladder from `prompt_cache_clock.py:61-63` (`_CONFIDENCE_RANK`).
/// Discriminant order equals the rank, so `min` picks the weaker of two proofs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Confidence {
    Unknown,
    Assumed,
    Declared,
    Proven,
}

impl Confidence {
    pub fn from_wire(value: &str) -> Option<Self> {
        match value {
            "unknown" => Some(Self::Unknown),
            "assumed" => Some(Self::Assumed),
            "declared" => Some(Self::Declared),
            "proven" => Some(Self::Proven),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Assumed => "assumed",
            Self::Declared => "declared",
            Self::Proven => "proven",
        }
    }
}

/// Route classes from `classify_route` (plus `unobserved`, set by
/// `record_unobserved_cache_response`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteClass {
    RouteCeiling,
    AnthropicNative,
    OpenrouterClaude,
    AnthropicGateway,
    OpenaiTtl,
    OpenaiRetention,
    Implicit,
    Unobserved,
}

impl RouteClass {
    pub fn from_wire(value: &str) -> Option<Self> {
        match value {
            "route_ceiling" => Some(Self::RouteCeiling),
            "anthropic_native" => Some(Self::AnthropicNative),
            "openrouter_claude" => Some(Self::OpenrouterClaude),
            "anthropic_gateway" => Some(Self::AnthropicGateway),
            "openai_ttl" => Some(Self::OpenaiTtl),
            "openai_retention" => Some(Self::OpenaiRetention),
            "implicit" => Some(Self::Implicit),
            "unobserved" => Some(Self::Unobserved),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::RouteCeiling => "route_ceiling",
            Self::AnthropicNative => "anthropic_native",
            Self::OpenrouterClaude => "openrouter_claude",
            Self::AnthropicGateway => "anthropic_gateway",
            Self::OpenaiTtl => "openai_ttl",
            Self::OpenaiRetention => "openai_retention",
            Self::Implicit => "implicit",
            Self::Unobserved => "unobserved",
        }
    }
}

/// The real TTL outcome vocabulary: the `_Verdict.reason` codes of
/// `prompt_cache_clock.py:204-246`. `route_ceiling_{tier}` is the one
/// parameterized reason; the exact string is carried on `Verdict::reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheClockVerdict {
    AnthropicUsageSplit,
    AnthropicRequested,
    OpenrouterHonoursTtl,
    RouteCeiling,
    GatewayRequested5m,
    Gateway1hUntrusted,
    OpenaiWriteTier,
    OpenaiReadMin30m,
    OpenaiMinLifetime,
    OpenaiInMemory,
    Openai24hRetention,
    ImplicitCache,
}

impl CacheClockVerdict {
    pub fn from_reason(reason: &str) -> Option<Self> {
        match reason {
            "anthropic_usage_split" => Some(Self::AnthropicUsageSplit),
            "anthropic_requested" => Some(Self::AnthropicRequested),
            "openrouter_honours_ttl" => Some(Self::OpenrouterHonoursTtl),
            "gateway_requested_5m" => Some(Self::GatewayRequested5m),
            "gateway_1h_untrusted" => Some(Self::Gateway1hUntrusted),
            "openai_write_tier" => Some(Self::OpenaiWriteTier),
            "openai_read_min_30m" => Some(Self::OpenaiReadMin30m),
            "openai_min_lifetime" => Some(Self::OpenaiMinLifetime),
            "openai_in_memory" => Some(Self::OpenaiInMemory),
            "openai_24h_retention" => Some(Self::Openai24hRetention),
            "implicit_cache" => Some(Self::ImplicitCache),
            _ if reason.starts_with("route_ceiling_") => Some(Self::RouteCeiling),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::AnthropicUsageSplit => "anthropic_usage_split",
            Self::AnthropicRequested => "anthropic_requested",
            Self::OpenrouterHonoursTtl => "openrouter_honours_ttl",
            Self::RouteCeiling => "route_ceiling",
            Self::GatewayRequested5m => "gateway_requested_5m",
            Self::Gateway1hUntrusted => "gateway_1h_untrusted",
            Self::OpenaiWriteTier => "openai_write_tier",
            Self::OpenaiReadMin30m => "openai_read_min_30m",
            Self::OpenaiMinLifetime => "openai_min_lifetime",
            Self::OpenaiInMemory => "openai_in_memory",
            Self::Openai24hRetention => "openai_24h_retention",
            Self::ImplicitCache => "implicit_cache",
        }
    }
}

/// Why a saved event no longer describes the cache the next request reaches
/// (`_invalid_reason`, `prompt_cache_clock.py:378-389`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidReason {
    SessionRotated,
    StorageUnavailable,
    Compacted,
    RouteChanged,
}

impl InvalidReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SessionRotated => "session_rotated",
            Self::StorageUnavailable => "storage_unavailable",
            Self::Compacted => "compacted",
            Self::RouteChanged => "route_changed",
        }
    }
}

// ── Fact bundles ─────────────────────────────────────────────────────────────

/// `(provider, normalized base_url, model)` route identity.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RouteKey {
    pub provider: String,
    pub base_url: String,
    pub model: String,
}

impl RouteKey {
    pub fn from_value(value: &Value) -> Option<Self> {
        route_from_array(Some(value))
    }
}

/// Python `_Ctx` (`prompt_cache_clock.py:103-110`). `write_tiers` is the
/// response's per-tier write counts; `ceiling` is an injected
/// `route_ttl_ceiling` result.
#[derive(Debug, Clone, PartialEq)]
pub struct Ctx {
    pub route_class: RouteClass,
    pub requested_ttl: Option<String>,
    pub retention: Option<String>,
    pub write_tiers: Vec<(String, i64)>,
    pub write_tokens: i64,
    pub ceiling: Option<String>,
}

impl Ctx {
    pub fn from_value(value: &Value) -> Option<Self> {
        Some(Self {
            route_class: RouteClass::from_wire(&str_field(value, "route_class")?)?,
            requested_ttl: opt_str(value.get("requested_ttl")),
            retention: opt_str(value.get("retention")),
            write_tiers: pairs_i64(value.get("write_tiers"))?.into_iter().collect(),
            write_tokens: i64_field(value, "write_tokens")?,
            ceiling: opt_str(value.get("ceiling")),
        })
    }
}

/// Python `_Verdict` (`prompt_cache_clock.py:113-119`). `outcome` is the
/// vocabulary-typed view of `reason`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub tiers: Vec<String>,
    pub confidence: Confidence,
    pub reason: String,
    pub outcome: CacheClockVerdict,
    pub tier: Option<String>,
    pub estimate_seconds: Option<i64>,
}

impl Verdict {
    pub fn new(
        tiers: Vec<String>,
        confidence: Confidence,
        reason: &str,
        tier: Option<String>,
        estimate_seconds: Option<i64>,
    ) -> Self {
        let outcome =
            CacheClockVerdict::from_reason(reason).unwrap_or(CacheClockVerdict::ImplicitCache);
        Self {
            tiers,
            confidence,
            reason: reason.to_string(),
            outcome,
            tier,
            estimate_seconds,
        }
    }

    pub fn from_value(value: &Value) -> Option<Self> {
        let reason = str_field(value, "reason")?;
        let tiers: Vec<String> = value
            .get("tiers")?
            .as_array()?
            .iter()
            .map(|item| item.as_str().map(str::to_string))
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            tiers,
            confidence: Confidence::from_wire(&str_field(value, "confidence")?)?,
            outcome: CacheClockVerdict::from_reason(&reason)?,
            reason,
            tier: opt_str(value.get("tier")),
            estimate_seconds: opt_i64_field(value, "estimate_seconds"),
        })
    }
}

/// Python `CacheEvent` (`prompt_cache_clock.py:71-89`), limited to the fields
/// the pure helpers read.
#[derive(Debug, Clone, PartialEq)]
pub struct CacheEvent {
    pub route: RouteKey,
    pub destination: RouteKey,
    pub route_class: RouteClass,
    pub requested_ttl: Option<String>,
    pub sent_at: f64,
    pub read_tokens: i64,
    pub write_tokens: i64,
    pub tier: Option<String>,
    pub confidence: Confidence,
    pub reason: String,
    pub coverage: Vec<(String, f64)>,
    pub guaranteed_until: Option<f64>,
    pub estimated_until: Option<f64>,
    pub session_id: String,
    pub generation: Option<i64>,
}

impl CacheEvent {
    pub fn from_value(value: &Value) -> Option<Self> {
        Some(Self {
            route: RouteKey::from_value(value.get("route")?)?,
            destination: RouteKey::from_value(value.get("destination")?)?,
            route_class: RouteClass::from_wire(&str_field(value, "route_class")?)?,
            requested_ttl: opt_str(value.get("requested_ttl")),
            sent_at: f64_field(value, "sent_at")?,
            read_tokens: i64_field(value, "read_tokens")?,
            write_tokens: i64_field(value, "write_tokens")?,
            tier: opt_str(value.get("tier")),
            confidence: Confidence::from_wire(&str_field(value, "confidence")?)?,
            reason: str_field(value, "reason")?,
            coverage: pairs_f64(value.get("coverage"))?.into_iter().collect(),
            guaranteed_until: opt_f64_field(value, "guaranteed_until"),
            estimated_until: opt_f64_field(value, "estimated_until"),
            session_id: str_field(value, "session_id").unwrap_or_default(),
            generation: opt_i64_field(value, "generation"),
        })
    }
}

/// Python `CacheWindow` (`prompt_cache_clock.py:92-100`).
#[derive(Debug, Clone, PartialEq)]
pub struct CacheWindow {
    pub guaranteed_until: Option<f64>,
    pub estimated_until: Option<f64>,
    pub tier: Option<String>,
    pub confidence: Confidence,
    pub reason: String,
    pub refreshed_at: Option<f64>,
    pub coverage: Vec<(String, f64)>,
}

impl CacheWindow {
    pub fn from_value(value: &Value) -> Option<Self> {
        Some(Self {
            guaranteed_until: opt_f64_field(value, "guaranteed_until"),
            estimated_until: opt_f64_field(value, "estimated_until"),
            tier: opt_str(value.get("tier")),
            confidence: Confidence::from_wire(&str_field(value, "confidence")?)?,
            reason: str_field(value, "reason")?,
            refreshed_at: opt_f64_field(value, "refreshed_at"),
            coverage: pairs_f64(value.get("coverage"))?.into_iter().collect(),
        })
    }
}

/// Injected clock/identity facts for the expiry and warm/cold helpers.
/// No field is read from the process clock, environment or a store.
#[derive(Debug, Clone, PartialEq)]
pub struct ClockFacts {
    pub now: f64,
    pub session_id: String,
    pub generation: Option<i64>,
    pub route: Option<RouteKey>,
    pub saved_route: RouteKey,
}

impl ClockFacts {
    pub fn new(
        now: f64,
        session_id: String,
        generation: Option<i64>,
        route: Option<RouteKey>,
        saved_route: RouteKey,
    ) -> Self {
        Self {
            now,
            session_id,
            generation,
            route,
            saved_route,
        }
    }

    pub fn invalid_reason(&self, event: &CacheEvent) -> Option<InvalidReason> {
        invalid_reason(
            event,
            &self.session_id,
            self.generation,
            self.route.as_ref(),
        )
    }

    pub fn saved_route_changed(&self, event: &CacheEvent) -> bool {
        saved_route_changed(event, &self.saved_route)
    }

    pub fn certainly_warm(&self, window: Option<&CacheWindow>) -> bool {
        cache_certainly_warm(window, self.now)
    }

    pub fn certainly_cold(&self, window: Option<&CacheWindow>) -> bool {
        cache_certainly_cold(window, self.now)
    }
}

// ── Request side / route rules ───────────────────────────────────────────────

/// Python `_is_gpt_56_plus` (`prompt_cache_clock.py:178-180`): the first
/// `gpt-<major>[.<minor>]` match decides, compared to `(5, 6)`.
pub fn is_gpt_56_plus(model: &str) -> bool {
    let lower = model.to_lowercase();
    let bytes = lower.as_bytes();
    let mut search = 0usize;
    while let Some(relative) = lower[search..].find("gpt-") {
        let digits_start = search + relative + 4;
        let mut digits_end = digits_start;
        while digits_end < bytes.len() && bytes[digits_end].is_ascii_digit() {
            digits_end += 1;
        }
        if digits_end == digits_start {
            // No digits here: the regex would keep searching later in the string.
            search = digits_start;
            continue;
        }
        let major = parse_digits_saturating(&lower[digits_start..digits_end]);
        let minor = if digits_end < bytes.len() && bytes[digits_end] == b'.' {
            let mut minor_end = digits_end + 1;
            while minor_end < bytes.len() && bytes[minor_end].is_ascii_digit() {
                minor_end += 1;
            }
            if minor_end > digits_end + 1 {
                parse_digits_saturating(&lower[digits_end + 1..minor_end])
            } else {
                0
            }
        } else {
            0
        };
        return (major, minor) >= (5, 6);
    }
    false
}

/// Python `classify_route` (`prompt_cache_clock.py:183-197`), first match wins.
/// `route_ceiling` is the injected `route_ttl_ceiling(provider, base_url)` result.
pub fn classify_route(
    provider: &str,
    base_url: &str,
    api_mode: &str,
    model: &str,
    has_markers: bool,
    retention: Option<&str>,
    route_ceiling: Option<&str>,
) -> RouteClass {
    let host = base_url_hostname(base_url);
    let openai_host = ["api.openai.com", "chatgpt.com"]
        .iter()
        .any(|domain| base_url_host_matches(base_url, domain));

    if has_markers && route_ceiling.is_some() {
        return RouteClass::RouteCeiling;
    }
    if has_markers
        && api_mode == "anthropic_messages"
        && (provider == "anthropic" || host == "api.anthropic.com")
    {
        return RouteClass::AnthropicNative;
    }
    if has_markers
        && base_url_host_matches(base_url, "openrouter.ai")
        && model.to_lowercase().contains("claude")
    {
        return RouteClass::OpenrouterClaude;
    }
    if has_markers {
        return RouteClass::AnthropicGateway;
    }
    if openai_host && is_gpt_56_plus(model) {
        return RouteClass::OpenaiTtl;
    }
    if openai_host || retention.is_some() {
        return RouteClass::OpenaiRetention;
    }
    RouteClass::Implicit
}

/// Python `_written_tiers` (`prompt_cache_clock.py:200-201`): positive counts,
/// known tiers only, sorted by TTL (stable on ties).
pub fn written_tiers(write_tiers: &[(String, i64)]) -> Vec<String> {
    let mut tiers: Vec<String> = write_tiers
        .iter()
        .filter(|(tier, count)| *count > 0 && ttl_seconds(tier).is_some())
        .map(|(tier, _)| tier.clone())
        .collect();
    tiers.sort_by_key(|tier| ttl_seconds(tier).unwrap_or(0));
    tiers
}

pub fn rule_anthropic_native(ctx: &Ctx) -> Verdict {
    let proven = written_tiers(&ctx.write_tiers);
    if !proven.is_empty() {
        return Verdict::new(
            proven,
            Confidence::Proven,
            "anthropic_usage_split",
            None,
            None,
        );
    }
    Verdict::new(
        vec![or_default(&ctx.requested_ttl, "5m")],
        Confidence::Declared,
        "anthropic_requested",
        None,
        None,
    )
}

pub fn rule_openrouter_claude(ctx: &Ctx) -> Verdict {
    Verdict::new(
        vec![or_default(&ctx.requested_ttl, "5m")],
        Confidence::Declared,
        "openrouter_honours_ttl",
        None,
        None,
    )
}

pub fn rule_route_ceiling(ctx: &Ctx) -> Verdict {
    let requested = or_default(&ctx.requested_ttl, "5m");
    let ceiling = or_default(&ctx.ceiling, "5m");
    let requested_seconds = ttl_seconds(&requested).unwrap_or(0);
    let ceiling_seconds = ttl_seconds(&ceiling).unwrap_or(0);
    // Python min((requested, ceiling), key=...) keeps `requested` on a tie.
    let tier = if ceiling_seconds < requested_seconds {
        ceiling.clone()
    } else {
        requested
    };
    let reason = format!("route_ceiling_{ceiling}");
    Verdict::new(vec![tier], Confidence::Declared, &reason, None, None)
}

pub fn rule_anthropic_gateway(ctx: &Ctx) -> Verdict {
    if or_default(&ctx.requested_ttl, "5m") == "5m" {
        return Verdict::new(
            vec!["5m".to_string()],
            Confidence::Declared,
            "gateway_requested_5m",
            None,
            None,
        );
    }
    let estimate = ctx
        .requested_ttl
        .as_deref()
        .and_then(ttl_seconds)
        .unwrap_or(300);
    Verdict::new(
        vec![],
        Confidence::Assumed,
        "gateway_1h_untrusted",
        ctx.requested_ttl.clone(),
        Some(estimate),
    )
}

pub fn rule_openai_ttl(ctx: &Ctx) -> Verdict {
    let proven = written_tiers(&ctx.write_tiers);
    if !proven.is_empty() {
        return Verdict::new(
            proven,
            Confidence::Proven,
            "openai_write_tier",
            None,
            Some(OPENAI_MAX_RETENTION_SECONDS),
        );
    }
    if ctx.write_tokens <= 0 {
        return Verdict::new(
            vec![OPENAI_READ_FLOOR.to_string()],
            Confidence::Declared,
            "openai_read_min_30m",
            None,
            Some(OPENAI_MAX_RETENTION_SECONDS),
        );
    }
    Verdict::new(
        vec![or_default(&ctx.requested_ttl, OPENAI_READ_FLOOR)],
        Confidence::Declared,
        "openai_min_lifetime",
        None,
        Some(OPENAI_MAX_RETENTION_SECONDS),
    )
}

pub fn rule_openai_retention(ctx: &Ctx) -> Verdict {
    if ctx.retention.as_deref() == Some("in_memory") {
        return Verdict::new(
            vec![],
            Confidence::Assumed,
            "openai_in_memory",
            Some("in_memory".to_string()),
            Some(IN_MEMORY_MAX_SECONDS),
        );
    }
    Verdict::new(
        vec![],
        Confidence::Assumed,
        "openai_24h_retention",
        Some("24h".to_string()),
        Some(OPENAI_MAX_RETENTION_SECONDS),
    )
}

pub fn rule_implicit(_ctx: &Ctx) -> Verdict {
    Verdict::new(vec![], Confidence::Unknown, "implicit_cache", None, None)
}

/// Python `_RULES[route_class](ctx)` dispatch. `Unobserved` has no Python rule
/// (it is recorded directly), so it falls back to the implicit verdict rather
/// than panicking.
pub fn verdict_for(ctx: &Ctx) -> Verdict {
    match ctx.route_class {
        RouteClass::RouteCeiling => rule_route_ceiling(ctx),
        RouteClass::AnthropicNative => rule_anthropic_native(ctx),
        RouteClass::OpenrouterClaude => rule_openrouter_claude(ctx),
        RouteClass::AnthropicGateway => rule_anthropic_gateway(ctx),
        RouteClass::OpenaiTtl => rule_openai_ttl(ctx),
        RouteClass::OpenaiRetention => rule_openai_retention(ctx),
        RouteClass::Implicit | RouteClass::Unobserved => rule_implicit(ctx),
    }
}

// ── Coverage folding ─────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RefreshRule {
    Restart,
    OpenaiFloor,
}

fn refresh_for(route_class: RouteClass) -> Option<RefreshRule> {
    match route_class {
        RouteClass::RouteCeiling
        | RouteClass::AnthropicNative
        | RouteClass::OpenrouterClaude
        | RouteClass::AnthropicGateway => Some(RefreshRule::Restart),
        RouteClass::OpenaiTtl => Some(RefreshRule::OpenaiFloor),
        RouteClass::OpenaiRetention | RouteClass::Implicit | RouteClass::Unobserved => None,
    }
}

/// Python `_refresh_restart` (`prompt_cache_clock.py:260-261`). The deadline
/// argument is intentionally unused, as in Python.
pub fn refresh_restart(_deadline: f64, tier: &str, at: f64) -> f64 {
    at + ttl_seconds(tier).unwrap_or(0) as f64
}

/// Python `_refresh_openai` (`prompt_cache_clock.py:264-265`). The tier argument
/// is intentionally unused; the 30-minute floor is fixed.
pub fn refresh_openai(deadline: f64, _tier: &str, at: f64) -> f64 {
    deadline.max(at + ttl_seconds(OPENAI_READ_FLOOR).unwrap_or(1_800) as f64)
}

/// Result of `fold_coverage`: the coverage map plus whether any earlier
/// coverage carried over.
#[derive(Debug, Clone, PartialEq)]
pub struct CoverageFold {
    pub coverage: Vec<(String, f64)>,
    pub carried: bool,
}

fn insert_coverage(coverage: &mut Vec<(String, f64)>, tier: &str, deadline: f64) {
    if let Some(entry) = coverage.iter_mut().find(|(key, _)| key == tier) {
        entry.1 = deadline;
    } else {
        coverage.push((tier.to_string(), deadline));
    }
}

/// Python `_fold_coverage` (`prompt_cache_clock.py:275-292`). A read refreshes
/// every still-live tier by the route rule; a write (or a read that carried
/// nothing) adds the verdict's tiers. A tier present twice keeps the EARLIER
/// deadline.
pub fn fold_coverage(
    previous: Option<&CacheEvent>,
    verdict: &Verdict,
    route_class: RouteClass,
    at: f64,
    read: i64,
    write: i64,
) -> CoverageFold {
    let Some(rule) = refresh_for(route_class) else {
        return CoverageFold {
            coverage: vec![],
            carried: false,
        };
    };

    let mut coverage: Vec<(String, f64)> = vec![];
    if read > 0 {
        if let Some(previous) = previous {
            for (tier, deadline) in &previous.coverage {
                if ttl_seconds(tier).is_none() || *deadline <= at {
                    continue;
                }
                let refreshed = match rule {
                    RefreshRule::Restart => refresh_restart(*deadline, tier, at),
                    RefreshRule::OpenaiFloor => refresh_openai(*deadline, tier, at),
                };
                insert_coverage(&mut coverage, tier, refreshed);
            }
        }
    }
    let carried = !coverage.is_empty();

    if write > 0 || !carried {
        for tier in &verdict.tiers {
            let deadline = at + ttl_seconds(tier).unwrap_or(0) as f64;
            let existing = coverage
                .iter()
                .find(|(key, _)| key == tier)
                .map(|(_, value)| *value)
                .unwrap_or(deadline);
            insert_coverage(&mut coverage, tier, existing.min(deadline));
        }
    }

    CoverageFold { coverage, carried }
}

// ── Window ends ──────────────────────────────────────────────────────────────

/// Python `_ends` (`prompt_cache_clock.py:295-300`): the earliest tier deadline
/// is the guarantee, the latest is the exact end unless the verdict adds a
/// retention estimate.
pub fn ends(coverage: &[(String, f64)], verdict: &Verdict, at: f64) -> (Option<f64>, Option<f64>) {
    let guaranteed = coverage
        .iter()
        .map(|(_, deadline)| *deadline)
        .fold(f64::INFINITY, f64::min);
    let guaranteed = (!coverage.is_empty()).then_some(guaranteed);
    let latest = coverage
        .iter()
        .map(|(_, deadline)| *deadline)
        .fold(f64::NEG_INFINITY, f64::max);
    let latest = (!coverage.is_empty()).then_some(latest);

    match verdict.estimate_seconds {
        None => (guaranteed, latest),
        Some(seconds) => (
            guaranteed,
            Some(latest.unwrap_or(0.0).max(at + seconds as f64)),
        ),
    }
}

/// Python `_confidence` (`prompt_cache_clock.py:303-310`). A pure read keeps
/// the carried proof; a write on carried coverage is only as sure as the
/// weaker of the two.
pub fn confidence(
    verdict: &Verdict,
    previous: Option<&CacheEvent>,
    carried: bool,
    write: i64,
) -> (Confidence, String) {
    let (Some(previous), true) = (previous, carried) else {
        return (verdict.confidence, verdict.reason.clone());
    };
    if write == 0 {
        return (previous.confidence, previous.reason.clone());
    }
    (
        std::cmp::min(verdict.confidence, previous.confidence),
        verdict.reason.clone(),
    )
}

// ── Identity / clock decisions ───────────────────────────────────────────────

/// Python `_invalid_reason` (`prompt_cache_clock.py:378-389`).
pub fn invalid_reason(
    event: &CacheEvent,
    session_id: &str,
    generation: Option<i64>,
    route: Option<&RouteKey>,
) -> Option<InvalidReason> {
    if !event.session_id.is_empty() && event.session_id != session_id {
        return Some(InvalidReason::SessionRotated);
    }
    if generation == Some(STORAGE_UNAVAILABLE) || event.generation == Some(STORAGE_UNAVAILABLE) {
        return Some(InvalidReason::StorageUnavailable);
    }
    if generation.is_some() && event.generation != generation {
        return Some(InvalidReason::Compacted);
    }
    if route.is_some() && route != Some(&event.route) {
        return Some(InvalidReason::RouteChanged);
    }
    None
}

/// Python `_saved_route_changed` (`prompt_cache_clock.py:585-593`). Only a
/// persisted part that disagrees counts; a `custom` event provider is a
/// transport class and does not contradict the saved entry.
pub fn saved_route_changed(event: &CacheEvent, saved: &RouteKey) -> bool {
    let RouteKey {
        provider,
        base_url,
        model,
    } = saved;
    let event_route = &event.route;
    (!model.is_empty() && model != &event_route.model)
        || (!base_url.is_empty() && base_url != &event_route.base_url)
        || (!provider.is_empty()
            && event_route.provider != "custom"
            && provider != &event_route.provider)
}

/// Python `cache_certainly_warm` (`prompt_cache_clock.py:619-622`) with `now`
/// injected. True only strictly before the guaranteed end.
pub fn cache_certainly_warm(window: Option<&CacheWindow>, now: f64) -> bool {
    window
        .and_then(|window| window.guaranteed_until)
        .is_some_and(|guaranteed| now < guaranteed)
}

/// Python `cache_certainly_cold` (`prompt_cache_clock.py:625-631`) with `now`
/// injected. True only at/past the estimated end; an unknown window is never
/// certainly cold.
pub fn cache_certainly_cold(window: Option<&CacheWindow>, now: f64) -> bool {
    match window {
        None => false,
        Some(window) if window.confidence == Confidence::Unknown => false,
        Some(window) => window
            .estimated_until
            .is_some_and(|estimated| now >= estimated),
    }
}

/// Python `_duration` (`prompt_cache_clock.py:641-649`).
pub fn duration(seconds: f64) -> String {
    let seconds = (seconds as i64).max(0);
    if seconds < 60 {
        return format!("{seconds}s");
    }
    let mut minutes = seconds / 60;
    let remaining_seconds = seconds % 60;
    if minutes < 60 {
        return if remaining_seconds > 0 {
            format!("{minutes}m {remaining_seconds}s")
        } else {
            format!("{minutes}m")
        };
    }
    let hours = minutes / 60;
    minutes %= 60;
    if minutes > 0 {
        format!("{hours}h {minutes}m")
    } else {
        format!("{hours}h")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ttl_catalog_and_duration_shape() {
        assert_eq!(ttl_seconds("5m"), Some(300));
        assert_eq!(ttl_seconds("12h"), Some(43_200));
        assert_eq!(ttl_seconds("7d"), None);
        assert_eq!(duration(-5.0), "0s");
        assert_eq!(duration(90.0), "1m 30s");
        assert_eq!(duration(3_661.0), "1h 1m");
    }

    #[test]
    fn gpt_version_and_route_class_are_pure() {
        assert!(is_gpt_56_plus("gpt-5.6"));
        assert!(is_gpt_56_plus("GPT-6.2-astra"));
        assert!(!is_gpt_56_plus("gpt-5"));
        assert_eq!(
            classify_route(
                "anthropic",
                "https://api.anthropic.com/v1",
                "anthropic_messages",
                "claude-sonnet-4-6",
                true,
                None,
                None
            ),
            RouteClass::AnthropicNative
        );
    }
}
