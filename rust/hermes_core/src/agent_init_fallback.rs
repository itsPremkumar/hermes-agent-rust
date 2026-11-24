//! Pure init-time fallback resolution decisions (`agent/agent_init_fallback.py`).
//!
//! Every fact is injected — no filesystem, environment, clock, network, config, credential
//! refresh, print, agent or LLM read. Source citations are in each doc comment.
//!
//! # What is ported (with source citations)
//!
//! * [`fallback_entries`] — the one genuinely pure helper, `_fallback_entries`
//!   (`agent/agent_init_fallback.py:11-19`): legacy single-dict → list normalization, then the
//!   truthy `provider`/`model` filter. It returns the original dicts, not projections, so extra
//!   keys survive exactly as in Python.
//! * [`chain_notice`] — the pure slice of `_init_fallback_chain` (`:35-40`): the label list and
//!   the single-vs-multi banner. The `print` itself, `sync_credential_pool_entry_id` (`:25-26`)
//!   and the attribute writes (`:29-33`) are side effects and are not reproduced; the banner is
//!   the exact string those lines would emit, returned rather than printed.
//! * [`recompute_api_mode`] — the pure slice of `recompute_init_fallback_api_mode` (`:55-62`):
//!   on a successful per-fallback mode detection, adopt the resolved `api_mode` and clear the
//!   transport cache when present; on a detection failure keep the primary's mode and do nothing.
//!   The real `_fallback_api_mode_resolved` call, its `logger.debug` and the cache mutation are
//!   injected.
//! * [`init_fallback_verdict`] — the aggregate pure decision over all of the above.
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! There is no Python helper named `chain_notice`, `recompute_api_mode` or
//! `init_fallback_verdict`: they are pure slices of the real `_init_fallback_chain` and
//! `recompute_init_fallback_api_mode` bodies, inlined with the same branch order rather than
//! inventing a new rule. `fallback_activated` is the preserved `getattr(agent, ...)` value from
//! `:31`. Label formatting uses Python-style `str()` for JSON scalars; a dict/list used directly as
//! a `provider`/`model` label would render as compact JSON (`agent_init_fallback.json` fixtures
//! only use string labels, where the two are identical).

use serde_json::Value;

/// The mode-resolution outcome of `recompute_init_fallback_api_mode` (`:55-62`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiModeDecision {
    /// The rebound `agent.api_mode`: the resolved mode on success, the primary's mode on failure.
    pub api_mode: String,
    /// Whether the injected `agent._transport_cache.clear()` branch (`:61-62`) ran.
    pub transport_cache_cleared: bool,
}

/// All reads the pure decision layer makes, injected as literal facts.
#[derive(Debug, Clone, PartialEq)]
pub struct InitFallbackFacts {
    /// The raw `fallback_model` argument (a JSON object, array or any other value).
    pub fallback_model: Value,
    /// `agent.quiet_mode` (`:35`) — suppresses the banner when true.
    pub quiet_mode: bool,
    /// `getattr(agent, "_fallback_activated", False)` (`:31`), preserved by init.
    pub prior_fallback_activated: bool,
    /// Whether `_fallback_api_mode_resolved(...)` (`:56-57`) returned instead of raising.
    pub detection_succeeded: bool,
    /// Its return value when `detection_succeeded`; unused otherwise.
    pub resolved_api_mode: String,
    /// The primary's `agent.api_mode`, kept on detection failure (`:58-60`).
    pub primary_api_mode: String,
    /// Whether `hasattr(agent, "_transport_cache")` (`:61`) is true.
    pub has_transport_cache: bool,
}

impl InitFallbackFacts {
    /// Parse a fixture row's `facts` object. Missing/wrong-typed keys take literal defaults; no
    /// panicking parse is used on a production path.
    pub fn from_value(value: &Value) -> Option<Self> {
        let bool_field = |key: &str| matches!(value.get(key), Some(Value::Bool(b)) if *b);
        let str_field = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        Some(Self {
            fallback_model: value.get("fallback_model").cloned().unwrap_or(Value::Null),
            quiet_mode: bool_field("quiet_mode"),
            prior_fallback_activated: bool_field("prior_fallback_activated"),
            detection_succeeded: bool_field("detection_succeeded"),
            resolved_api_mode: str_field("resolved_api_mode"),
            primary_api_mode: str_field("primary_api_mode"),
            has_transport_cache: bool_field("has_transport_cache"),
        })
    }
}

/// The full pure verdict of init-time fallback setup.
#[derive(Debug, Clone, PartialEq)]
pub struct InitFallbackVerdict {
    /// The normalized chain — `_fallback_entries` output, original dicts preserved (`:17-19`).
    pub entries: Vec<Value>,
    /// Legacy `agent._fallback_model`: the first chain entry, or `None` for an empty chain (`:33`).
    pub legacy_fallback_model: Option<Value>,
    /// `agent._fallback_activated` after init (`:31`).
    pub fallback_activated: bool,
    /// The exact banner line `:38`/`:40` would print, or `None` when quiet or chain is empty.
    pub notice: String,
    /// `agent.api_mode` after the recompute decision.
    pub api_mode: String,
    /// Whether the transport cache was cleared after a successful detection (`:61-62`).
    pub transport_cache_cleared: bool,
}

/// Python truthiness for the JSON-representable values `f.get("provider")` / `f.get("model")` can
/// take (`:18`): `None`, `False`, `0`, `""`, `[]` and `{}` are falsy; everything else is truthy.
fn py_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => match n.as_f64() {
            Some(number) => number != 0.0,
            None => true,
        },
        Value::String(s) => !s.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
    }
}

/// Python `str()` for the JSON scalars used in f-string labels (`:36`). A dict/list falls back to
/// compact JSON; fixtures use strings, where the two renderings are byte-identical.
fn py_str(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

/// `_fallback_entries` (`agent/agent_init_fallback.py:11-19`), faithful to its branch order:
/// a single dict is wrapped into a list, a non-list yields an empty chain, and each surviving item
/// must itself be a dict with truthy `provider` and `model`. Extra keys are retained.
pub fn fallback_entries(value: &Value) -> Vec<Value> {
    let list: Vec<Value> = match value {
        Value::Object(_) => vec![value.clone()],
        Value::Array(items) => items.clone(),
        _ => return Vec::new(),
    };
    list.into_iter()
        .filter(|entry| {
            entry.as_object().is_some()
                && matches!(entry.get("provider"), Some(v) if py_truthy(v))
                && matches!(entry.get("model"), Some(v) if py_truthy(v))
        })
        .collect()
}

/// The banner decision of `_init_fallback_chain` (`:35-40`): labels are `"{model} ({provider})"`,
/// one entry prints the singular line, several print the arrow-joined chain line, and `quiet_mode`
/// or an empty chain prints nothing. The returned string includes `print`'s trailing newline.
pub fn chain_notice(entries: &[Value], quiet_mode: bool) -> Option<String> {
    if entries.is_empty() || quiet_mode {
        return None;
    }
    let labels: Vec<String> = entries
        .iter()
        .map(|entry| {
            format!(
                "{} ({})",
                py_str(entry.get("model").unwrap_or(&Value::Null)),
                py_str(entry.get("provider").unwrap_or(&Value::Null))
            )
        })
        .collect();
    if entries.len() == 1 {
        labels
            .first()
            .map(|label| format!("🔄 Fallback model: {label}\n"))
    } else {
        Some(format!(
            "🔄 Fallback chain ({} providers): {}\n",
            entries.len(),
            labels.join(" → ")
        ))
    }
}

/// The pure slice of `recompute_init_fallback_api_mode` (`:55-62`). The detection call and the
/// debug log are injected as [`InitFallbackFacts::detection_succeeded`]; the cache mutation is
/// reported instead of performed.
pub fn recompute_api_mode(facts: &InitFallbackFacts) -> ApiModeDecision {
    if !facts.detection_succeeded {
        return ApiModeDecision {
            api_mode: facts.primary_api_mode.clone(),
            transport_cache_cleared: false,
        };
    }
    ApiModeDecision {
        api_mode: facts.resolved_api_mode.clone(),
        transport_cache_cleared: facts.has_transport_cache,
    }
}

/// Aggregate init-time fallback verdict: chain setup (`:29-40`) followed by the api-mode
/// recompute (`:55-62`), over injected facts only.
pub fn init_fallback_verdict(facts: &InitFallbackFacts) -> InitFallbackVerdict {
    let entries = fallback_entries(&facts.fallback_model);
    let legacy_fallback_model = entries.first().cloned();
    let notice = chain_notice(&entries, facts.quiet_mode);
    let decision = recompute_api_mode(facts);
    InitFallbackVerdict {
        entries,
        legacy_fallback_model,
        fallback_activated: facts.prior_fallback_activated,
        notice: notice.unwrap_or_default(),
        api_mode: decision.api_mode,
        transport_cache_cleared: decision.transport_cache_cleared,
    }
}
