//! Pure Anthropic prior-turn thinking retention policy (F3).
//!
//! Source of truth: `agent/anthropic_thinking_policy.py` — all six real defs are
//! ported here: `claude_family_version`, `model_preserves_prior_thinking`,
//! `_is_off_anthropic`, `anthropic_thinking_route`, `route_replays_prior_thinking`
//! and `native_anthropic_preserves_prior_thinking`. These are the decisions the
//! Anthropic codec and turn accounting share: which model ids keep signed
//! thinking from earlier turns, and which endpoint family replays it.
//!
//! Everything is a decision over injected facts in [`ThinkingPolicyFacts`]. The
//! endpoint predicates consulted by the Python route table live in
//! `agent.anthropic_endpoints` (already ported in [`crate::endpoint_resolve`]);
//! their results are injected as booleans so this module does no URL parsing,
//! env/config read, clock, filesystem, network or LLM call. Byte-parity fixtures
//! live in `migration/fixtures/anthropic_thinking_policy.json`.
//!
//! # PARTIAL — intentionally not ported
//!
//! * The endpoint predicates themselves. The caller computes them (with the
//!   profile-scoped Nous override already resolved) and injects the booleans;
//!   Python's `_is_nous_portal_endpoint` env read is never performed here.
//! * Python's regex `\d` also matches non-ASCII Unicode decimal digits and
//!   `re.IGNORECASE` uses Unicode case-folding. This port uses ASCII digits and
//!   ASCII lowercasing — identical for the model ids in the fixtures.
//! * Only the pure decisions are ported. The signature-rejection suppression
//!   state (`anthropic_thinking_replay`) that consumes the replay verdict is a
//!   turn-loop concern and stays Python-owned.

use serde::Serialize;
use serde_json::Value;

/// Routes whose thinking blocks carry signatures the upstream verifies
/// (`SIGNED_REPLAY_ROUTES`). Kept as a constant for callers that need the
/// vocabulary; the replay helpers derive their answers from the route string.
pub const SIGNED_REPLAY_ROUTES: [&str; 2] = ["native", "minimax"];

/// A parsed Claude generation: `(family, (major, minor))` from
/// `claude_family_version`. Fable/Mythos and future families keep the default
/// `(5, 0)` retention floor in `model_preserves_prior_thinking`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClaudeVersion {
    pub family: String,
    pub major: i64,
    pub minor: i64,
}

/// Every fact the six helpers need, supplied by the embedding host.
///
/// `route` is the explicit route argument of `route_replays_prior_thinking`;
/// the endpoint booleans are the results of the real endpoint predicates for
/// the request's (already resolved) base URL and model.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThinkingPolicyFacts {
    pub model: Option<String>,
    pub route: String,
    pub is_kimi_family_endpoint: bool,
    pub is_deepseek_anthropic_endpoint: bool,
    pub is_third_party_anthropic_endpoint: bool,
    pub is_nous_portal_endpoint: bool,
    pub is_claude_platform_endpoint: bool,
    pub is_minimax_anthropic_endpoint: bool,
    pub model_is_deepseek_thinking: bool,
}

impl ThinkingPolicyFacts {
    /// Parse injected facts from a compact JSON fixture object. Missing/null
    /// `model` stays `None` (Python: `claude_family_version(None) is None` and
    /// `model_preserves_prior_thinking(None) is False`); missing/null `route`
    /// defaults to `""` (no route literal equals it); a missing boolean is
    /// `false`. There is no `unwrap`/`expect` on a production path.
    pub fn from_value(value: &Value) -> Self {
        let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
        let flag = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
        Self {
            model: text("model"),
            route: text("route").unwrap_or_default(),
            is_kimi_family_endpoint: flag("is_kimi_family_endpoint"),
            is_deepseek_anthropic_endpoint: flag("is_deepseek_anthropic_endpoint"),
            is_third_party_anthropic_endpoint: flag("is_third_party_anthropic_endpoint"),
            is_nous_portal_endpoint: flag("is_nous_portal_endpoint"),
            is_claude_platform_endpoint: flag("is_claude_platform_endpoint"),
            is_minimax_anthropic_endpoint: flag("is_minimax_anthropic_endpoint"),
            model_is_deepseek_thinking: flag("model_is_deepseek_thinking"),
        }
    }
}

// ---------------------------------------------------------------------------
// Version parsing (hand-rolled equivalent of the two compiled regexes).
// ---------------------------------------------------------------------------

/// Read 1..=`max` ASCII decimal digits, saturating on overflow (Python's
/// `int()` is unbounded; no fixture approaches `i64::MAX`).
fn digits(bytes: &[u8], start: usize, max: usize) -> Option<(i64, usize)> {
    let mut i = start;
    let mut value: i64 = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() && i - start < max {
        value = value
            .saturating_mul(10)
            .saturating_add(i64::from(bytes[i] - b'0'));
        i += 1;
    }
    if i == start { None } else { Some((value, i)) }
}

/// Python `(?=$|[-_.])` after the optional minor: end of input, just before a
/// final newline (`$` in non-MULTILINE mode), or a version separator.
fn minor_terminates(bytes: &[u8], at: usize) -> bool {
    at == bytes.len()
        || (at + 1 == bytes.len() && bytes[at] == b'\n')
        || matches!(bytes.get(at), Some(b'-' | b'_' | b'.'))
}

/// Match `claude[-_.](opus|sonnet|haiku|fable|mythos)[-_.](\d+)` at `pos`, with
/// the optional two-digit minor and its lookahead. `None` if this occurrence
/// does not match; the caller then tries the next `claude` occurrence.
fn version_at(bytes: &[u8], pos: usize) -> Option<ClaudeVersion> {
    let mut i = pos + "claude".len();
    if !matches!(bytes.get(i), Some(b'-' | b'_' | b'.')) {
        return None;
    }
    i += 1;
    let family = ["opus", "sonnet", "haiku", "fable", "mythos"]
        .iter()
        .find(|name| bytes[i..].starts_with(name.as_bytes()))?;
    i += family.len();
    if !matches!(bytes.get(i), Some(b'-' | b'_' | b'.')) {
        return None;
    }
    i += 1;
    let (major, after_major) = digits(bytes, i, usize::MAX)?;
    let mut minor = 0;
    if matches!(bytes.get(after_major), Some(b'-' | b'_' | b'.')) {
        if let Some((parsed, after_minor)) = digits(bytes, after_major + 1, 2) {
            if minor_terminates(bytes, after_minor) {
                minor = parsed;
            }
        }
    }
    Some(ClaudeVersion {
        family: (*family).to_string(),
        major,
        minor,
    })
}

/// Literal port of `claude_family_version`: search the stripped, case-folded id
/// for the first Claude family/version match. Snapshot dates such as
/// `claude-opus-4-20250514` stay `4.0` because the two-digit minor's lookahead
/// rejects the longer digit run.
pub fn claude_family_version(model: Option<&str>) -> Option<ClaudeVersion> {
    let lower = model?.trim().to_ascii_lowercase();
    let bytes = lower.as_bytes();
    lower
        .match_indices("claude")
        .find_map(|(pos, _)| version_at(bytes, pos))
}

/// Literal port of `_LAST_TURN_ONLY_RE.search`: `claude[-_.]?3(?!\d)`.
fn is_last_turn_only(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    lower.match_indices("claude").any(|(pos, _)| {
        let mut i = pos + "claude".len();
        if matches!(bytes.get(i), Some(b'-' | b'_' | b'.')) {
            i += 1;
        }
        bytes.get(i) == Some(&b'3') && !bytes.get(i + 1).is_some_and(u8::is_ascii_digit)
    })
}

/// Literal port of `model_preserves_prior_thinking`: only known last-turn-only
/// generations strip (Claude 3, Opus < 4.5, Sonnet < 4.6, Haiku < 5.5). An
/// unknown/future Claude id keeps — replaying a block the API strips is free,
/// while stripping one it keeps rewrites the cached prefix on every call.
pub fn model_preserves_prior_thinking(model: Option<&str>) -> bool {
    let Some(model) = model else {
        return false;
    };
    if !model.to_ascii_lowercase().contains("claude") || is_last_turn_only(model) {
        return false;
    }
    match claude_family_version(Some(model)) {
        None => true,
        Some(version) => {
            let (floor_major, floor_minor) = match version.family.as_str() {
                "opus" => (4, 5),
                "sonnet" => (4, 6),
                "haiku" => (5, 5),
                _ => (5, 0),
            };
            (version.major, version.minor) >= (floor_major, floor_minor)
        }
    }
}

/// Literal port of `_is_off_anthropic`: a third-party Anthropic-compatible
/// relay, except the Nous Portal (which is Anthropic-signed).
pub fn is_off_anthropic(facts: &ThinkingPolicyFacts) -> bool {
    facts.is_third_party_anthropic_endpoint && !facts.is_nous_portal_endpoint
}

/// Literal port of `anthropic_thinking_route`: first match wins over the real
/// `_ROUTE_RULES` order (kimi, deepseek, native, minimax), falling back to
/// `third_party`. DeepSeek models never sign, so they keep the unsigned-only
/// contract on any host but Anthropic's own, Claude platforms included.
pub fn anthropic_thinking_route(facts: &ThinkingPolicyFacts) -> String {
    let off = is_off_anthropic(facts);
    if facts.is_kimi_family_endpoint {
        "kimi"
    } else if facts.is_deepseek_anthropic_endpoint || (off && facts.model_is_deepseek_thinking) {
        "deepseek"
    } else if !off || facts.is_claude_platform_endpoint {
        "native"
    } else if facts.is_minimax_anthropic_endpoint {
        "minimax"
    } else {
        "third_party"
    }
    .to_string()
}

/// Literal port of `route_replays_prior_thinking`: minimax replays every turn
/// (its own signed blocks must be returned unchanged); native only on models
/// that keep signed thinking. Every other route strips prior thinking.
pub fn route_replays_prior_thinking(route: &str, model: Option<&str>) -> bool {
    route == "minimax" || (route == "native" && model_preserves_prior_thinking(model))
}

/// Literal port of `native_anthropic_preserves_prior_thinking`: the route is
/// derived from the injected endpoint facts, then checked for replay.
pub fn native_anthropic_preserves_prior_thinking(facts: &ThinkingPolicyFacts) -> bool {
    let route = anthropic_thinking_route(facts);
    route_replays_prior_thinking(&route, facts.model.as_deref())
}

/// All six outputs over one injected fact bundle, used for byte-parity replay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ThinkingPolicyVerdict {
    pub claude_family_version: Option<ClaudeVersion>,
    pub model_preserves_prior_thinking: bool,
    pub is_off_anthropic: bool,
    pub route: String,
    pub route_replays_prior_thinking: bool,
    pub native_preserves_prior_thinking: bool,
}

/// Evaluate the full policy over the injected facts.
pub fn evaluate(facts: &ThinkingPolicyFacts) -> ThinkingPolicyVerdict {
    let route = anthropic_thinking_route(facts);
    let replays = route_replays_prior_thinking(&route, facts.model.as_deref());
    ThinkingPolicyVerdict {
        claude_family_version: claude_family_version(facts.model.as_deref()),
        model_preserves_prior_thinking: model_preserves_prior_thinking(facts.model.as_deref()),
        is_off_anthropic: is_off_anthropic(facts),
        route,
        route_replays_prior_thinking: replays,
        native_preserves_prior_thinking: replays,
    }
}
