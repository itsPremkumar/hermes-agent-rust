//! Pure credential-pool normalization/selection semantics ported from
//! `agent/credential_pool.py`. Seeding from auth.json/env and file persistence
//! are owned by later waves; this module owns the deterministic decisions that
//! rotation/endpoint safety depend on.

use serde_json::Value;

pub const AUTH_TYPE_OAUTH: &str = "oauth";
pub const AUTH_TYPE_API_KEY: &str = "api_key";
pub const SOURCE_MANUAL: &str = "manual";
pub const STRATEGY_FILL_FIRST: &str = "fill_first";

const TTL_401: i64 = 300;
const TTL_429: i64 = 3600;
const TTL_DEFAULT: i64 = 3600;
const TTL_SOLE: i64 = 60;
const BILLING: &str = "billing";
const BILLING_UNVERIFIED: &str = "billing_unverified";

/// `_normalize_pool_auth_type`: Anthropic OAuth tokens get an unambiguous type.
pub fn normalize_pool_auth_type(
    provider: &str,
    token: Option<&str>,
    auth_type: Option<&str>,
) -> String {
    if provider == "anthropic" && token.unwrap_or("").starts_with("sk-ant-oat") {
        AUTH_TYPE_OAUTH.to_string()
    } else {
        auth_type
            .filter(|s| !s.is_empty())
            .unwrap_or(AUTH_TYPE_API_KEY)
            .to_string()
    }
}

/// `_is_manual_source`.
pub fn is_manual_source(source: Option<&str>) -> bool {
    let normalized = source.unwrap_or("").trim().to_lowercase();
    normalized == SOURCE_MANUAL || normalized.starts_with("manual:")
}

/// `_next_priority`.
pub fn next_priority(priorities: &[i64]) -> i64 {
    priorities.iter().copied().max().unwrap_or(-1) + 1
}

/// `_normalize_custom_pool_name`.
pub fn normalize_custom_pool_name(name: &str) -> String {
    name.trim().to_lowercase().replace(' ', "-")
}

/// `_norm_url`.
pub fn norm_url(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.trim().trim_end_matches('/').to_string(),
        other => other.to_string(),
    }
}

/// `_exhausted_ttl`: cooldown by HTTP status, sole-credential cap, billing verdict.
pub fn exhausted_ttl(error_code: Option<i64>, sole: bool, reason: Option<&str>) -> i64 {
    if error_code == Some(401) {
        return TTL_401;
    }
    let base = if error_code == Some(429) {
        TTL_429
    } else {
        TTL_DEFAULT
    };
    if reason == Some(BILLING_UNVERIFIED) && error_code != Some(402) {
        return base.min(TTL_SOLE);
    }
    let is_billing = error_code == Some(402) || reason == Some(BILLING);
    if sole && !is_billing {
        base.min(TTL_SOLE)
    } else {
        base
    }
}

/// `get_pool_strategy` with the config injected by the caller (keeps this pure).
pub fn pool_strategy(config: Option<&Value>, provider: &str) -> String {
    let strategies = config
        .and_then(|c| c.get("credential_pool_strategies"))
        .filter(|v| v.is_object());
    let raw = strategies
        .and_then(|s| s.get(provider))
        .map(|v| match v {
            Value::String(s) => s.clone(),
            Value::Null => String::new(),
            other => other.to_string(),
        })
        .unwrap_or_default();
    let strategy = raw.trim().to_lowercase();
    if matches!(
        strategy.as_str(),
        STRATEGY_FILL_FIRST | "round_robin" | "random" | "least_used"
    ) {
        strategy
    } else {
        STRATEGY_FILL_FIRST.to_string()
    }
}

fn normalize_route_url(url: &str) -> String {
    url.trim().trim_end_matches('/').to_lowercase()
}

/// `credential_pool_entry_serves_endpoint`: an entry bound to another endpoint
/// must never rebind a session to a different host.
pub fn endpoint_serves(
    entry_url: Option<&str>,
    runtime_url: Option<&str>,
    session_url: Option<&str>,
) -> bool {
    let session = match session_url {
        Some(s) if !s.is_empty() => s,
        _ => return true,
    };
    let entry = runtime_url
        .filter(|s| !s.is_empty())
        .or_else(|| entry_url.filter(|s| !s.is_empty()));
    match entry {
        Some(e) => normalize_route_url(e) == normalize_route_url(session),
        None => true,
    }
}

/// `_retain_sources_not_in`: retained sources plus whether anything was removed.
pub fn retain_sources(sources: &[String], drop: &[String]) -> (Vec<String>, bool) {
    let retained: Vec<String> = sources
        .iter()
        .filter(|s| !drop.iter().any(|d| d == *s))
        .cloned()
        .collect();
    let changed = retained.len() != sources.len();
    (retained, changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn anthropic_oat_is_oauth() {
        assert_eq!(
            normalize_pool_auth_type("anthropic", Some("sk-ant-oat-x"), None),
            AUTH_TYPE_OAUTH
        );
        assert_eq!(
            normalize_pool_auth_type("anthropic", Some("sk-ant-api03"), None),
            AUTH_TYPE_API_KEY
        );
    }

    #[test]
    fn sole_credential_caps_transient_only() {
        assert_eq!(exhausted_ttl(Some(429), true, None), 60);
        assert_eq!(exhausted_ttl(Some(429), true, Some(BILLING)), 3600);
        assert_eq!(exhausted_ttl(Some(401), true, None), 300);
    }

    #[test]
    fn strategy_falls_back_for_unknown() {
        let cfg = json!({"credential_pool_strategies": {"openai": "BOGUS"}});
        assert_eq!(pool_strategy(Some(&cfg), "openai"), STRATEGY_FILL_FIRST);
    }
}
