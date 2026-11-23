//! Pure auxiliary health-check decisions (F3).
//!
//! Ports the decision layer of `agent/auxiliary_health.py` only. That module has
//! exactly three helpers and one TTL table (verified by grep):
//!   * `_custom_health_base_url` — classify which concrete custom endpoint an
//!     aux health/failed-route check is scoped to.
//!   * `_unhealthy_cache_key` — build the quarantine key under which an
//!     unavailable provider endpoint (optionally one model on it) is hidden.
//!   * `fallback_candidate_quarantine_ttl` — the per-unavailable-reason hold
//!     table: transient blips clear in seconds, payment/quota keeps the long
//!     default.
//!
//! Every impure fact is injected by the caller: the active profile key
//! (`hermes_home_key`), the runtime custom endpoint (`_current_custom_base_url`),
//! the provider-alias resolution (`_resolves_to_custom` /
//! `_get_named_custom_provider`) and the cross-module model normalization
//! (`_normalize_resolved_model`). The chain-label alias table and route-URL
//! canonicalization are pure and are reused from `codex_adapter`. There is no
//! clock, env, filesystem, network, config or credential read here.
//!
//! Fixtures are recorded by `migration/gen_auxiliary_health_fixtures.py` and
//! replayed in `tests/auxiliary_health_parity.rs`.

#![forbid(unsafe_code)]

use crate::codex_adapter::normalize_route_base_url;

/// `agent.auxiliary_health._TRANSIENT_CANDIDATE_QUARANTINE_SECONDS`.
pub const TRANSIENT_CANDIDATE_QUARANTINE_SECONDS: f64 = 60.0;

/// `agent.auxiliary_client._AUX_UNHEALTHY_LABEL_ALIASES` — the small, pure
/// resolved-provider → chain-label table used by both health helpers.
pub fn normalize_chain_label(provider: &str) -> String {
    let label = provider.trim().to_lowercase();
    let alias = match label.as_str() {
        "custom" | "local/custom" => Some("local/custom"),
        "openai-codex" | "codex" => Some("openai-codex"),
        _ => None,
    };
    alias.map_or(label, |value| value.to_string())
}

/// All injected inputs to the endpoint-identity decision.
#[derive(Debug, Clone, PartialEq)]
pub struct HealthFacts<'a> {
    /// Raw provider name; [`normalize_chain_label`] produces the chain label.
    pub provider: &'a str,
    /// Explicit `base_url` argument (Python strips it internally).
    pub base_url: Option<&'a str>,
    /// `hermes_constants.hermes_home_key()` — profile-scoped, never process env.
    pub home_key: &'a str,
    /// `agent.auxiliary_client._current_custom_base_url()`.
    pub current_custom_base_url: &'a str,
    /// `hermes_cli.runtime_provider._resolves_to_custom(label)`.
    pub resolves_to_custom: bool,
    /// `hermes_cli.runtime_provider._get_named_custom_provider(provider)["base_url"]`.
    /// `None` means no named-provider entry was found; `Some("")` is an entry
    /// with no base_url, which is still truthy in Python.
    pub named_custom_base_url: Option<&'a str>,
    /// `agent.auxiliary_client._normalize_resolved_model(model, provider)`.
    pub normalized_model: Option<&'a str>,
}

/// Port of `_custom_health_base_url`: the concrete custom endpoint used to
/// scope health and failed-route checks. The `contextlib.suppress(ImportError)`
/// branch is represented by injected resolution facts, so an absent provider
/// lookup simply leaves those facts false/None (the Python fall-through).
pub fn custom_health_base_url(facts: &HealthFacts<'_>) -> String {
    let explicit = facts.base_url.unwrap_or("").trim();
    let label = normalize_chain_label(facts.provider);

    if label == "local/custom" {
        return resolve_custom_url(explicit, facts.current_custom_base_url);
    }
    if label.starts_with("custom:") && !explicit.is_empty() {
        return explicit.to_string();
    }
    if facts.resolves_to_custom {
        return resolve_custom_url(explicit, facts.current_custom_base_url);
    }
    if let Some(named) = facts.named_custom_base_url {
        return resolve_custom_url(explicit, named.trim());
    }
    String::new()
}

fn resolve_custom_url(explicit: &str, fallback: &str) -> String {
    if explicit.is_empty() {
        fallback.to_string()
    } else {
        explicit.to_string()
    }
}

/// The scope of a quarantine key built by `_unhealthy_cache_key`: the real
/// distinction between a provider-wide entry, a custom-endpoint entry, and
/// either one narrowed to a single model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealthVerdict {
    /// `(home_key, label)` — one provider for the active profile.
    ProviderWide,
    /// `(home_key, label, model)`.
    ProviderWideModel,
    /// `(home_key, "custom-endpoint", endpoint)` — one concrete endpoint.
    EndpointScoped,
    /// `(home_key, "custom-endpoint", endpoint, model)`.
    EndpointModelScoped,
}

impl HealthVerdict {
    /// Wire name used by the recorded fixtures.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ProviderWide => "provider_wide",
            Self::ProviderWideModel => "provider_wide_model",
            Self::EndpointScoped => "endpoint_scoped",
            Self::EndpointModelScoped => "endpoint_model_scoped",
        }
    }
}

/// Structured form of the tuple returned by `_unhealthy_cache_key`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealthKey {
    /// `hermes_home_key()` — keeps two multiplexed profiles apart.
    pub home_key: String,
    /// Chain label, used only for a provider-wide key.
    pub label: String,
    /// Canonical custom endpoint, present only for an endpoint-scoped key.
    pub endpoint: Option<String>,
    /// Normalized, trimmed, lowercased model suffix when one was supplied.
    pub model: Option<String>,
}

impl HealthKey {
    /// The tuple as written into `_aux_unhealthy_until`, in fixture order.
    pub fn to_parts(&self) -> Vec<String> {
        let mut parts = vec![self.home_key.clone()];
        match &self.endpoint {
            Some(endpoint) => {
                parts.push("custom-endpoint".to_string());
                parts.push(endpoint.clone());
            }
            None => parts.push(self.label.clone()),
        }
        if let Some(model) = &self.model {
            parts.push(model.clone());
        }
        parts
    }

    /// Classify this key's scope.
    pub fn verdict(&self) -> HealthVerdict {
        match (self.endpoint.is_some(), self.model.is_some()) {
            (false, false) => HealthVerdict::ProviderWide,
            (false, true) => HealthVerdict::ProviderWideModel,
            (true, false) => HealthVerdict::EndpointScoped,
            (true, true) => HealthVerdict::EndpointModelScoped,
        }
    }
}

/// Port of `_unhealthy_cache_key`. A 402 on one profile's account must not hide
/// the provider from another profile, so the home key is always the first
/// tuple element; an explicit custom endpoint narrows the key to that URL.
pub fn unhealthy_cache_key(facts: &HealthFacts<'_>) -> HealthKey {
    let label = normalize_chain_label(facts.provider);
    let raw_endpoint = custom_health_base_url(facts);
    let endpoint = normalize_route_base_url(Some(&raw_endpoint));
    let model = facts
        .normalized_model
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .map(|model| model.to_lowercase());

    HealthKey {
        home_key: facts.home_key.to_string(),
        label,
        endpoint: if endpoint.is_empty() {
            None
        } else {
            Some(endpoint)
        },
        model,
    }
}

/// Port of `fallback_candidate_quarantine_ttl`: seconds to hide a fallback
/// candidate for a `fallback_label`. `None` selects the long default TTL; the
/// five transient labels clear after one minute.
pub fn fallback_candidate_quarantine_ttl(reason: Option<&str>) -> Option<f64> {
    match reason.unwrap_or("") {
        "rate limit"
        | "connection error"
        | "invalid provider response"
        | "provider overloaded"
        | "server error" => Some(TRANSIENT_CANDIDATE_QUARANTINE_SECONDS),
        _ => None,
    }
}
