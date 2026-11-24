//! Pure OAuth plugin-client resolution decisions (F3).
//!
//! Ports the decision layer of `agent/auxiliary_plugin_oauth.py`. That module has
//! exactly two helpers (verified by grep):
//!   * `_configured_endpoint(provider)` — the endpoint the main runtime would
//!     use. Its two impure seams (`_config_base_url_for_provider` over the
//!     live config and the lazy `PROVIDER_REGISTRY` profile lookup) are injected
//!     as `configured_base_url` + `profile_*` facts.
//!   * `resolve_plugin_oauth_client(req)` — the `(client, model)` eligibility
//!     decision. Every impure seam is injected: `_normalize_api_key` is pure;
//!     `_select_pool_entry`, the profile's `create_client`, the default-model
//!     lookup, `_normalize_resolved_model`, `_route_client` and the debug log
//!     are facts/flags below.
//!
//! The pure decisions ported here are the inline expressions of those two
//! functions: endpoint precedence, api-key source, base-URL precedence +
//! normalization, the `req.model or default` choice, and the final
//! "resolved / no credential / no transport / route blocked" verdict.
//!
//! No clock, env, filesystem, network, credential store, config or provider
//! plugin discovery is touched. Secrets are never returned: the verdict reports
//! only which *source* supplied the key. Fixture parity is recorded by
//! `migration/gen_aux_plugin_oauth_fixtures.py` and replayed in
//! `tests/aux_plugin_oauth_parity.rs`.

#![forbid(unsafe_code)]

use serde_json::Value;

/// `configured_base_url or (pconfig.inference_base_url if pconfig else "")` —
/// the return expression of `_configured_endpoint`. Python's `or` treats an
/// absent/empty configured URL as falsy, so the profile URL wins in that case;
/// a present profile with a null URL is modelled as `""` (the Rust string
/// return cannot carry Python's `None`).
pub fn configured_endpoint(
    configured_base_url: Option<&str>,
    profile_present: bool,
    profile_inference_base_url: Option<&str>,
) -> String {
    if let Some(url) = configured_base_url.filter(|s| !s.is_empty()) {
        return url.to_string();
    }
    if !profile_present {
        return String::new();
    }
    profile_inference_base_url
        .filter(|s| !s.is_empty())
        .unwrap_or("")
        .to_string()
}

/// Pure `_normalize_api_key`: a JSON string is stripped; anything else is `""`.
/// Python's callable-passthrough branch is unreachable for JSON-injected keys
/// (this matches the existing `aux_key_rotation::normalize_api_key` port).
pub fn normalize_api_key(raw: &Value) -> String {
    match raw {
        Value::String(s) => s.trim().to_string(),
        _ => String::new(),
    }
}

/// Which credential source wins in `resolve_plugin_oauth_client`:
/// `api_key = _normalize_api_key(req.explicit_api_key); if not api_key: <pool>`.
/// Deliberately carries no secret value, only the source identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiKeySource {
    /// A non-empty explicit key from the main runtime.
    Explicit,
    /// The selected pool entry's non-empty `runtime_api_key`.
    Pool,
    /// No usable key — resolution fails.
    None,
}

impl ApiKeySource {
    /// Wire name used by the recorded fixtures.
    pub fn as_str(self) -> &'static str {
        match self {
            ApiKeySource::Explicit => "explicit",
            ApiKeySource::Pool => "pool",
            ApiKeySource::None => "none",
        }
    }
}

/// The explicit-key-then-pool decision, with the pool entry's `runtime_api_key`
/// injected as a fact (`None` when no entry was selected). The pool branch uses
/// Python truthiness directly (`str(entry.runtime_api_key or "")`) — it does
/// not strip, so a whitespace-only pool key still counts as present.
pub fn effective_api_key_source(
    explicit_api_key: &Value,
    pool_runtime_api_key: Option<&str>,
) -> ApiKeySource {
    if !normalize_api_key(explicit_api_key).is_empty() {
        return ApiKeySource::Explicit;
    }
    if matches!(pool_runtime_api_key, Some(s) if !s.is_empty()) {
        return ApiKeySource::Pool;
    }
    ApiKeySource::None
}

/// Port of `(req.explicit_base_url or entry.runtime_base_url or
/// _configured_endpoint(provider)).strip().rstrip("/")`. A `None`/empty earlier
/// candidate falls through to the next; the winner is whitespace-stripped and
/// has all trailing slashes removed.
pub fn resolve_base_url(
    explicit_base_url: Option<&str>,
    entry_runtime_base_url: Option<&str>,
    configured: &str,
) -> String {
    let raw = explicit_base_url
        .filter(|s| !s.is_empty())
        .or_else(|| entry_runtime_base_url.filter(|s| !s.is_empty()))
        .unwrap_or(configured);
    raw.trim().trim_end_matches('/').to_string()
}

/// Port of the `req.model or _get_aux_model_for_provider(provider)` choice that
/// feeds `_normalize_resolved_model`. Returns `None` when both are absent.
pub fn selected_model(req_model: Option<&str>, aux_default_model: Option<&str>) -> Option<String> {
    req_model
        .filter(|s| !s.is_empty())
        .or_else(|| aux_default_model.filter(|s| !s.is_empty()))
        .map(str::to_string)
}

/// `client = _api_key_profile_supplied_client(...) if api_key else None` — a
/// client exists only when a key is present *and* the profile supplied a
/// transport (its `create_client` did not fail).
pub fn client_resolved(source: ApiKeySource, client_creation_ok: bool) -> bool {
    source != ApiKeySource::None && client_creation_ok
}

/// All injected inputs for the combined `resolve_plugin_oauth_client` verdict.
#[derive(Debug, Clone, PartialEq)]
pub struct OAuthFacts<'a> {
    /// Provider identity; recorded for fixture fidelity. Every decision is
    /// injected through the fields below, so it is not read directly.
    pub provider: &'a str,
    /// Raw `req.explicit_api_key` (a JSON value so `_normalize_api_key`'s
    /// type-dependent behaviour is exercised).
    pub explicit_api_key: &'a Value,
    /// Selected pool entry's `runtime_api_key` (`None` when no entry).
    pub pool_runtime_api_key: Option<&'a str>,
    pub explicit_base_url: Option<&'a str>,
    pub entry_runtime_base_url: Option<&'a str>,
    /// Already-resolved `_configured_endpoint(provider)` value.
    pub configured_endpoint: &'a str,
    /// The profile's `create_client` produced a client (no lookup/raise failure).
    pub client_creation_ok: bool,
    pub req_model: Option<&'a str>,
    /// `_get_aux_model_for_provider(provider)` result.
    pub aux_default_model: Option<&'a str>,
    /// `_normalize_resolved_model(req.model or default, provider)` result — the
    /// normalizer is an impure seam, injected as its returned value.
    pub normalized_model: Option<&'a str>,
    /// `_route_client` returned a non-`None` client (the async-wrap edge).
    pub route_ok: bool,
}

/// The outcome of `resolve_plugin_oauth_client`: `(client, model)` on success,
/// `(None, None)` otherwise. Secrets are not exposed — only the source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthVerdict {
    pub api_key_source: ApiKeySource,
    pub base_url: String,
    pub client_resolved: bool,
    pub routed: bool,
    /// The resolved model; `None` whenever the function returns `(None, None)`.
    pub model: Option<String>,
}

impl OAuthVerdict {
    /// Combined label used by the recorded fixtures.
    pub fn as_str(&self) -> &'static str {
        if !self.client_resolved {
            match self.api_key_source {
                ApiKeySource::None => "no_credential",
                _ => "no_transport",
            }
        } else if !self.routed {
            "route_blocked"
        } else {
            "resolved"
        }
    }
}

/// Compose the full `resolve_plugin_oauth_client` decision over injected facts.
pub fn evaluate(facts: &OAuthFacts<'_>) -> OAuthVerdict {
    let api_key_source =
        effective_api_key_source(facts.explicit_api_key, facts.pool_runtime_api_key);
    let base_url = resolve_base_url(
        facts.explicit_base_url,
        facts.entry_runtime_base_url,
        facts.configured_endpoint,
    );
    let client_resolved = client_resolved(api_key_source, facts.client_creation_ok);
    let routed = client_resolved && facts.route_ok;
    let model = if routed {
        facts.normalized_model.map(str::to_string)
    } else {
        None
    };
    OAuthVerdict {
        api_key_source,
        base_url,
        client_resolved,
        routed,
        model,
    }
}
