//! Pure reasoning-effort helpers for provider request assembly, ported from
//! `agent/reasoning_effort.py`.
//!
//! This is the no-I/O half of that module: the canonical level ladder, nearest-weaker
//! clamping with declared vendor overrides, the per-model supported-effort vocabularies,
//! and the request-field decisions (whether to emit `reasoning_effort`, `thinking`, or a
//! nested `reasoning` object). Everything is a function of its arguments; no config file,
//! env var, clock, catalog or network is read.
//!
//! The ONE non-pure dependency in Python's `route_supported_efforts` is its late import of
//! `hermes_cli.local_runtime.capabilities.managed_reasoning_efforts(provider, base_url, model)`.
//! Here that answer is injected as [`ReasoningFacts::managed_local_efforts`] (the value the
//! caller already obtained), which is what makes [`effort_for_model`] pure. Deterministic
//! parity fixtures live in `migration/fixtures/reasoning_effort.json`
//! (generator: `migration/gen_reasoning_effort_fixtures.py`).
//!
//! NOTE: `hermes_core::cron_store::normalize_reasoning_effort` validates CRON job specs and
//! is deliberately untouched. This module is for provider request assembly only.

use serde_json::{Map, Value};

/// Python `EFFORT_LADDER` (low→high).
pub const EFFORT_LADDER: &[&str] = &[
    "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
];
/// Python `OPENAI_COMPAT_WIRE_EFFORTS`.
pub const OPENAI_COMPAT_WIRE_EFFORTS: &[&str] =
    &["none", "minimal", "low", "medium", "high", "xhigh", "max"];
pub const CODEX_GPT56_EFFORTS: &[&str] = &["none", "low", "medium", "high", "xhigh", "max"];
pub const CODEX_LEGACY_EFFORTS: &[&str] = &["none", "low", "medium", "high", "xhigh"];
pub const CODEX_ASTRA_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];
pub const ASTRA_MODEL_IDS: &[&str] = &["gpt-6-astra", "gpt-6-astra-900k"];
pub const GPT62_MODEL_IDS: &[&str] = &["gpt-6.2-astra", "gpt-6.2-sol"];
pub const GPT6_TIER_PREFIXES: &[&str] = &["gpt-6-sol", "gpt-6-luna"];
pub const NO_DISABLE_TIER_PREFIXES: &[&str] = &["gpt-6.1-sol"];
pub const DAYBREAK_MODEL_IDS: &[&str] =
    &["gpt-daybreak-blue-latest", "gpt-daybreak-blue-latest-900k"];
pub const XAI_GROK46_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh"];
pub const XAI_LEGACY_EFFORTS: &[&str] = &["low", "medium", "high"];
pub const ACTUAL_RELAY_EFFORTS: &[&str] = &["none", "low", "medium", "high", "max"];
pub const KIMI_K3_EFFORTS: &[&str] = &["low", "high", "max"];
pub const KIMI_K2_EFFORTS: &[&str] = &["low", "medium", "high"];
pub const KIMI_K3_OVERRIDES: &[(&str, &str)] = &[("medium", "high"), ("xhigh", "max")];
pub const OX_ALPHA_EFFORTS: &[&str] = &["low", "high", "max"];
pub const OX_ALPHA_OVERRIDES: &[(&str, &str)] = &[("xhigh", "max")];
pub const TOKENHUB_EFFORTS: &[&str] = &["low", "medium", "high"];
pub const NEBIUS_EFFORTS: &[&str] = &["low", "medium", "high"];
pub const SOLAR_EFFORTS: &[&str] = &["low", "medium", "high"];
pub const GLM52_EFFORTS: &[&str] = &["high", "max"];
pub const GLM52_OVERRIDES: &[(&str, &str)] = &[("xhigh", "max")];
pub const GLM53_EFFORTS: &[&str] = &["low", "medium", "high", "max"];
pub const GLM53_OVERRIDES: &[(&str, &str)] = &[("xhigh", "max")];
pub const DEEPSEEK_V4_EFFORTS: &[&str] = &["low", "medium", "high", "max"];
pub const DEEPSEEK_V4_OVERRIDES: &[(&str, &str)] = &[("xhigh", "max")];
pub const OLLAMA_CLOUD_EFFORTS: &[&str] = &["none", "low", "medium", "high", "max"];
pub const OLLAMA_CLOUD_OVERRIDES: &[(&str, &str)] = &[("xhigh", "max")];
pub const META_AI_EFFORTS: &[&str] = &["minimal", "low", "medium", "high", "xhigh"];
pub const GEMINI4_THINKING_LEVELS: &[&str] = &["low", "medium", "high"];
pub const DASHSCOPE_PRESERVE_MODELS: &[&str] =
    &["qwen3.6", "qwen3.7", "qwen3.8", "kimi-k2.6", "kimi-k2.7"];

/// Declarative facts injected by the caller, standing in for everything Python reads
/// at request time from the route/catalog. No value here is discovered by this crate.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReasoningFacts {
    /// Trimmed, lowercased route provider (Python `(provider or "").strip().lower()`).
    pub provider: Option<String>,
    /// Wire mode; only `"codex_app_server"` changes the supported set.
    pub api_mode: Option<String>,
    /// The result of Python's `managed_reasoning_efforts(provider, base_url, model)`;
    /// `None` when the route is not a managed local server or the catalog lists no levels.
    pub managed_local_efforts: Option<Vec<String>>,
}

fn ladder_pos(level: &str) -> Option<usize> {
    EFFORT_LADDER.iter().position(|l| *l == level)
}

/// Python's `(model or "").strip().lower().rsplit("/", 1)[-1]`.
fn bare(model: Option<&str>) -> String {
    model
        .unwrap_or("")
        .trim()
        .to_lowercase()
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_string()
}

/// Python `_KIMI_K3_SLUG_RE = r"(?:^|[^a-z0-9])k3(?:[^a-z0-9]|$)"` searched against the
/// lowercased final path segment. Non-ASCII bytes are delimiters, as with Python's ASCII
/// character class.
fn kimi_k3_slug_match(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() < 2 {
        return false;
    }
    for i in 0..=bytes.len() - 2 {
        if bytes[i] == b'k' && bytes[i + 1] == b'3' {
            let before_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
            let after_ok = i + 2 == bytes.len() || !bytes[i + 2].is_ascii_alphanumeric();
            if before_ok && after_ok {
                return true;
            }
        }
    }
    false
}

/// Python `str(value or "").strip().lower() or None`: the normalization step shared by
/// `requested_effort` and `clamp_effort`. Unset and whitespace-only stay `None`.
pub fn normalize_effort(value: Option<&str>) -> Option<String> {
    let trimmed = value.unwrap_or("").trim();
    (!trimmed.is_empty()).then(|| trimmed.to_lowercase())
}

/// Python `str(x or "")` for a JSON wire value, used where the source calls `str()` on a
/// config field. Falsy JSON values collapse to the empty string exactly as Python's `or ""`.
fn py_str(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::Bool(false)) => String::new(),
        Some(Value::Bool(true)) => "True".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) if a.is_empty() => String::new(),
        Some(Value::Object(o)) if o.is_empty() => String::new(),
        Some(Value::Number(n)) if n.as_f64() == Some(0.0) => String::new(),
        Some(v) => v.to_string(),
    }
}

/// Python `requested_effort`: the explicit effort, or `None` for absent/malformed config,
/// no effort, or reasoning disabled.
pub fn requested_effort(config: Option<&Value>) -> Option<String> {
    let obj = config?.as_object()?;
    if obj.get("enabled") == Some(&Value::Bool(false)) {
        return None;
    }
    normalize_effort(Some(&py_str(obj.get("effort"))))
}

/// Python `is_astra_model`.
pub fn is_astra_model(model: Option<&str>) -> bool {
    let bare = bare(model);
    ASTRA_MODEL_IDS.contains(&bare.as_str())
}

/// Python `codex_supported_efforts`.
pub fn codex_supported_efforts(model: Option<&str>) -> Vec<String> {
    let bare = bare(model);
    let levels: &[&str] = if is_astra_model(model)
        || GPT62_MODEL_IDS.contains(&bare.as_str())
        || NO_DISABLE_TIER_PREFIXES
            .iter()
            .any(|p| bare.starts_with(*p))
    {
        CODEX_ASTRA_EFFORTS
    } else if bare.contains("gpt-5.6")
        || GPT6_TIER_PREFIXES.iter().any(|p| bare.starts_with(*p))
        || DAYBREAK_MODEL_IDS.contains(&bare.as_str())
    {
        CODEX_GPT56_EFFORTS
    } else {
        CODEX_LEGACY_EFFORTS
    };
    levels.iter().map(|l| (*l).to_string()).collect()
}

/// Python `kimi_supported_efforts` (K3's `low/high/max` vs K2's `low/medium/high`).
pub fn kimi_supported_efforts(model: Option<&str>) -> Vec<String> {
    let levels = if kimi_k3_slug_match(&bare(model)) {
        KIMI_K3_EFFORTS
    } else {
        KIMI_K2_EFFORTS
    };
    levels.iter().map(|l| (*l).to_string()).collect()
}

/// Python `clamp_effort`: pass through when unsupported/unknown/empty, else the nearest
/// WEAKER declared level, else the provider floor. `"none"` is never a degradation target
/// for an enabled ask. `overrides` is the declared vendor mapping consulted first.
///
/// `supported` is `Option` to mirror Python's `Optional[Sequence[str]]`; `None` and an
/// empty set both mean "unknown → pass through".
pub fn clamp_effort(
    effort: Option<&str>,
    supported: Option<&[&str]>,
    overrides: Option<&[(&str, &str)]>,
) -> Option<String> {
    let requested = effort.unwrap_or("").trim().to_lowercase();
    let Some(supported) = supported else {
        return effort.map(str::to_string);
    };
    if requested.is_empty() || supported.is_empty() {
        return effort.map(str::to_string);
    }
    let supported_norm: Vec<String> = supported
        .iter()
        .map(|s| s.trim().to_lowercase())
        .filter(|l| ladder_pos(l.as_str()).is_some())
        .collect();
    if supported_norm.is_empty() || supported_norm.iter().any(|l| l.as_str() == requested) {
        return effort.map(str::to_string);
    }
    if let Some(overrides) = overrides {
        if let Some((_, target)) = overrides.iter().find(|(k, _)| *k == requested.as_str()) {
            if supported_norm.iter().any(|l| l.as_str() == *target) {
                return Some((*target).to_string());
            }
        }
    }
    if ladder_pos(&requested).is_none() {
        return effort.map(str::to_string);
    }
    let candidates: Vec<&String> = supported_norm
        .iter()
        .filter(|l| l.as_str() != "none")
        .collect();
    if candidates.is_empty() {
        return effort.map(str::to_string);
    }
    let requested_idx = ladder_pos(&requested).unwrap_or(usize::MAX);
    let below: Vec<&String> = candidates
        .iter()
        .copied()
        .filter(|l| ladder_pos(l.as_str()).unwrap_or(usize::MAX) < requested_idx)
        .collect();
    if !below.is_empty() {
        // Python `max(below, key=EFFORT_LADDER.index)` — ties keep the first entry.
        return below
            .into_iter()
            .reduce(|a, b| {
                if ladder_pos(b.as_str()).unwrap_or(usize::MAX)
                    > ladder_pos(a.as_str()).unwrap_or(usize::MAX)
                {
                    b
                } else {
                    a
                }
            })
            .cloned();
    }
    // Python `min(candidates, key=EFFORT_LADDER.index)` — the provider floor.
    candidates
        .into_iter()
        .reduce(|a, b| {
            if ladder_pos(b.as_str()).unwrap_or(usize::MAX)
                < ladder_pos(a.as_str()).unwrap_or(usize::MAX)
            {
                b
            } else {
                a
            }
        })
        .cloned()
}

/// Python `route_supported_efforts` with `managed_reasoning_efforts` injected via `facts`.
/// Also the engine behind `effort_for_model` (the model → supported-vocabulary mapping).
pub fn effort_for_model(model: Option<&str>, facts: &ReasoningFacts) -> Vec<String> {
    let provider = facts
        .provider
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_lowercase();
    if provider == "openai-codex" {
        let supported = codex_supported_efforts(model);
        let mut out = supported;
        if facts.api_mode.as_deref() == Some("codex_app_server")
            && out.iter().any(|l| l.as_str() == "max")
        {
            out.push("ultra".to_string());
        }
        return out;
    }
    if let Some(local) = &facts.managed_local_efforts {
        if !local.is_empty() {
            let mut out = vec!["none".to_string()];
            out.extend(local.iter().cloned());
            return out;
        }
    }
    OPENAI_COMPAT_WIRE_EFFORTS
        .iter()
        .map(|l| (*l).to_string())
        .collect()
}

/// Python `chat_endpoint_efforts`: the endpoint decides, whatever provider name the route
/// carries — the route is forced to the `custom` provider with no api_mode.
pub fn chat_endpoint_efforts(model: Option<&str>, facts: &ReasoningFacts) -> Vec<String> {
    let mut injected = facts.clone();
    injected.provider = Some("custom".to_string());
    injected.api_mode = None;
    effort_for_model(model, &injected)
}

/// Capability gating: is *effort* a level the route accepts for *model*? This is the
/// membership test that decides whether a request field is emitted verbatim (Python
/// `if clamped in efforts` / `if clamped in OX_ALPHA_EFFORTS`).
pub fn supports_effort(model: Option<&str>, effort: Option<&str>, facts: &ReasoningFacts) -> bool {
    let Some(effort) = effort else {
        return false;
    };
    let normalized = effort.trim().to_lowercase();
    effort_for_model(model, facts)
        .iter()
        .any(|l| l == &normalized)
}

/// Python `tokenhub_effort`: `high` when no level was chosen, else clamp to low/medium/high.
pub fn tokenhub_effort(requested: Option<&str>) -> String {
    match requested {
        None => "high".to_string(),
        Some(value) => clamp_effort(Some(value), Some(TOKENHUB_EFFORTS), None)
            .unwrap_or_else(|| value.to_string()),
    }
}

/// Python `generic_nested_reasoning`: the `{}` / `{"reasoning": {"enabled": False}}` /
/// `{"reasoning": {"enabled": True, "effort": <effort or medium>}}` fallback.
pub fn generic_nested_reasoning(config: Option<&Value>) -> Value {
    let Some(obj) = config.and_then(|v| v.as_object()) else {
        return Value::Object(Map::new());
    };
    if obj.is_empty() {
        return Value::Object(Map::new());
    }
    let mut reasoning = Map::new();
    if obj.get("enabled") == Some(&Value::Bool(false)) {
        reasoning.insert("enabled".to_string(), Value::Bool(false));
    } else {
        reasoning.insert("enabled".to_string(), Value::Bool(true));
        let effort = match obj.get("effort") {
            Some(Value::String(s)) if !s.is_empty() => s.clone(),
            _ => "medium".to_string(),
        };
        reasoning.insert("effort".to_string(), Value::String(effort));
    }
    let mut outer = Map::new();
    outer.insert("reasoning".to_string(), Value::Object(reasoning));
    Value::Object(outer)
}

/// Python `clamp_reasoning_config`: a copy of the config with its effort clamped onto
/// `supported`; non-dicts and configs without an effort pass through untouched.
pub fn clamp_reasoning_config(config: Option<&Value>, supported: &[&str]) -> Value {
    let Some(value) = config else {
        return Value::Null;
    };
    let Some(obj) = value.as_object() else {
        return value.clone();
    };
    let effort = py_str(obj.get("effort")).trim().to_lowercase();
    let clamped = if effort.is_empty() {
        effort.clone()
    } else {
        clamp_effort(Some(&effort), Some(supported), None).unwrap_or_else(|| effort.clone())
    };
    if clamped != effort {
        let mut merged = obj.clone();
        merged.insert("effort".to_string(), Value::String(clamped));
        Value::Object(merged)
    } else {
        value.clone()
    }
}

fn thinking_obj(kind: &str) -> Value {
    let mut thinking = Map::new();
    thinking.insert("type".to_string(), Value::String(kind.to_string()));
    let mut outer = Map::new();
    outer.insert("thinking".to_string(), Value::Object(thinking));
    Value::Object(outer)
}

/// Python `thinking_toggle_extras`: returns `(extra_body, top_level)`.
/// Moonshot 400s on both fields, so the effort replaces the toggle by default; DeepSeek
/// sets `always_emit_toggle`. A requested `none` is not a level on these wires.
pub fn thinking_toggle_extras(
    config: Option<&Value>,
    efforts: &[&str],
    overrides: Option<&[(&str, &str)]>,
    always_emit_toggle: bool,
) -> (Value, Value) {
    let empty = Value::Object(Map::new());
    if let Some(obj) = config.and_then(|v| v.as_object()) {
        if obj.get("enabled") == Some(&Value::Bool(false)) {
            return (thinking_obj("disabled"), empty);
        }
    }
    let effort = requested_effort(config);
    let input = if effort.as_deref() == Some("none") {
        None
    } else {
        effort.as_deref()
    };
    let clamped = clamp_effort(input, Some(efforts), overrides);
    if let Some(level) = &clamped {
        if efforts.contains(&level.as_str()) {
            let extra_body = if always_emit_toggle {
                thinking_obj("enabled")
            } else {
                empty
            };
            let mut top = Map::new();
            top.insert("reasoning_effort".to_string(), Value::String(level.clone()));
            return (extra_body, Value::Object(top));
        }
    }
    (thinking_obj("enabled"), empty)
}

/// Python `dashscope_preserve_thinking_extras`.
pub fn dashscope_preserve_thinking_extras(model: Option<&str>) -> Value {
    let m = model.unwrap_or("").trim().to_lowercase();
    let mut out = Map::new();
    if DASHSCOPE_PRESERVE_MODELS
        .iter()
        .any(|token| m.contains(*token))
    {
        out.insert("preserve_thinking".to_string(), Value::Bool(true));
    } else if m.starts_with("glm-5") {
        out.insert("clear_thinking".to_string(), Value::Bool(false));
    }
    Value::Object(out)
}

/// Python `ox_alpha_reasoning_extras`: returns `(extra_body, top_level)`.
pub fn ox_alpha_reasoning_extras(config: Option<&Value>, model: Option<&str>) -> (Value, Value) {
    let empty = Value::Object(Map::new());
    let bare = model
        .unwrap_or("")
        .trim()
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_lowercase();
    if bare != "x-preview-f-free" {
        return (empty.clone(), empty);
    }
    let effort = requested_effort(config);
    let input = if effort.as_deref() == Some("none") {
        None
    } else {
        effort.as_deref()
    };
    let clamped = clamp_effort(input, Some(OX_ALPHA_EFFORTS), Some(OX_ALPHA_OVERRIDES));
    if let Some(level) = &clamped {
        if OX_ALPHA_EFFORTS.contains(&level.as_str()) {
            let mut top = Map::new();
            top.insert("reasoning_effort".to_string(), Value::String(level.clone()));
            return (empty, Value::Object(top));
        }
    }
    (empty.clone(), empty)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ladder_and_clamp_core() {
        assert_eq!(normalize_effort(Some("  HiGH ")), Some("high".to_string()));
        assert_eq!(normalize_effort(Some("   ")), None);
        let three = ["low", "medium", "high"];
        assert_eq!(
            clamp_effort(Some("xhigh"), Some(&three), None),
            Some("high".to_string())
        );
        assert_eq!(
            clamp_effort(Some("minimal"), Some(&["none", "low", "medium"]), None),
            Some("low".to_string())
        );
    }

    #[test]
    fn model_vocabs_and_routing() {
        assert!(is_astra_model(Some("vendor/gpt-6-astra")));
        assert_eq!(
            kimi_supported_efforts(Some("k3-256k")),
            vec!["low", "high", "max"]
        );
        let facts = ReasoningFacts {
            provider: Some("openai-codex".to_string()),
            api_mode: Some("codex_app_server".to_string()),
            ..ReasoningFacts::default()
        };
        assert!(effort_for_model(Some("gpt-6-sol"), &facts).contains(&"ultra".to_string()));
        assert!(!supports_effort(Some("gpt-6-astra"), Some("none"), &facts));
    }
}
