//! Pure backend-identity and failure-scoped skip decisions (F4).
//!
//! Source of truth: `agent/backend_identity.py`. That module answers one question at
//! every fallback / dedup / skip / quarantine call site: "is this candidate the same
//! backend as the one that failed, along the axis that failure invalidated?" The
//! three axes are credential surface (401/402), endpoint (DNS/refused) and model
//! deployment (timeout/overload/429); "provider" alone conflates all three.
//!
//! Everything here is a decision over injected facts. There is no `os.environ`,
//! config/`PROVIDER_REGISTRY` read, clock, filesystem, network, thread or LLM call.
//!
//! # What is ported (with source citations)
//!
//! * [`norm`] — literal port of `_norm` (`backend_identity.py:35-36`):
//!   `(value or "").strip().lower()`. Applied by [`IdentityFacts::from_value`] to the
//!   provider and model strings so identities arrive normalized, exactly as
//!   `BackendIdentity.build` (`:50-58`) constructs them.
//! * [`both_first_class`] — decision core of `_both_first_class` (`:61-74`). The
//!   first three guards are literal; the `provider in PROVIDER_REGISTRY` test is an
//!   injected boolean per identity (the registry is home/plugin scoped). A failed or
//!   unavailable registry read in Python returns `False`, which is the host injecting
//!   `false` here.
//! * [`same_credential_surface`] — literal port of `:77-88`.
//! * [`same_endpoint`] — literal port of `:91-96`.
//! * [`same_deployment`] — literal port of `:99-118`, including the same-host shim
//!   exception (`#22548`) and its first-class-provider carve-out (`#70893`).
//! * [`should_skip_candidate`] — literal port of `:127-133`, dispatching through the
//!   real `_SCOPE_PREDICATES` table (`:121-124`) with `same_deployment` as the default
//!   for `FailureScope::Model` and any unrecognized scope.
//! * [`identity_verdict`] / [`IdentityVerdict`] — a Rust grouping of all six results
//!   over one fact bundle, used by the parity fixtures.
//!
//! # PARTIAL — what is intentionally NOT ported
//!
//! * `BackendIdentity.build` normalizes `base_url` through
//!   `hermes_cli.route_identity::normalize_route_base_url` (`:57`, a different module
//!   with its own `urlsplit` semantics). That URL normalization is performed by the
//!   pinned Python fixture generator and injected as an already-normalized [`BackendIdentity::base_url`];
//!   no URL parsing happens in this crate.
//! * `PROVIDER_REGISTRY` membership is a live, profile/plugin-scoped read. The host
//!   injects it as [`IdentityFacts::candidate_in_registry`] /
//!   [`IdentityFacts::failed_in_registry`]; no registry table is baked into Rust.
//! * Python `FailureScope` is an `Enum`, so an unknown scope cannot be constructed;
//!   an unknown wire string maps to the table's `same_deployment` fallback here.
//! * Python `str.lower()` and Rust `to_lowercase()` differ on a few Unicode code
//!   points; fixtures stay in the ASCII subset where both agree.
//!
//! Fixtures: `migration/gen_backend_identity_fixtures.py`;
//! replay: `rust/hermes_core/tests/backend_identity_parity.rs`.

use serde::Serialize;
use serde_json::Value;

/// `FailureScope` (`backend_identity.py:23-32`) — which identity axis a failure
/// invalidates. The wire strings are the real `Enum` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum FailureScope {
    /// Timeout, overload/429, connection blip: evidence against one model deployment.
    #[default]
    Model,
    /// Auth 401 / payment 402: evidence against the shared credential.
    Credential,
    /// DNS / connection-refused / unreachable host: evidence against the endpoint.
    Endpoint,
}

impl FailureScope {
    /// Stable wire name (`"model"` / `"credential"` / `"endpoint"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Model => "model",
            Self::Credential => "credential",
            Self::Endpoint => "endpoint",
        }
    }

    /// Parse a wire scope. Unknown strings take `_SCOPE_PREDICATES.get(scope,
    /// same_deployment)`'s fallback (`backend_identity.py:133`).
    pub fn parse(raw: &str) -> Self {
        match raw {
            "credential" => Self::Credential,
            "endpoint" => Self::Endpoint,
            _ => Self::Model,
        }
    }
}

/// Normalized identity of one `(provider, model, endpoint)` deployment
/// (`backend_identity.py:39-58`). Empty fields mean "unknown".
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BackendIdentity {
    /// `_norm(provider)` — empty when unknown.
    pub provider: String,
    /// `_norm(model)` — empty when unknown.
    pub model: String,
    /// Already normalized by Python's `normalize_route_base_url` (injected).
    pub base_url: String,
}

impl BackendIdentity {
    /// Apply `_norm` to provider/model with `base_url` already normalized — the
    /// in-crate slice of `BackendIdentity.build` (`:50-58`).
    pub fn from_raw(provider: Option<&str>, model: Option<&str>, base_url: &str) -> Self {
        Self {
            provider: norm(provider),
            model: norm(model),
            base_url: base_url.to_owned(),
        }
    }
}

/// Literal port of `_norm` (`backend_identity.py:35-36`):
/// `(value or "").strip().lower()`.
pub fn norm(value: Option<&str>) -> String {
    value.unwrap_or("").trim().to_lowercase()
}

/// Every observation the six helpers need, supplied by the embedding host.
#[derive(Debug, Clone, PartialEq)]
pub struct IdentityFacts {
    /// The candidate being considered for a fallback/dedup/skip.
    pub candidate: BackendIdentity,
    /// The backend that just failed.
    pub failed: BackendIdentity,
    /// `candidate.provider in PROVIDER_REGISTRY` (injected registry membership).
    pub candidate_in_registry: bool,
    /// `failed.provider in PROVIDER_REGISTRY` (injected registry membership).
    pub failed_in_registry: bool,
    /// The failure axis `should_skip_candidate` is asked about.
    pub scope: FailureScope,
}

impl IdentityFacts {
    /// Parse injected facts from a compact JSON fixture object. Missing provider,
    /// model or base URL default to `""`; missing booleans to `false`; a missing or
    /// unknown scope to `FailureScope::Model` (Python's defaults at `:46-48,128`).
    /// There is no `unwrap`/`expect` on a production path.
    pub fn from_value(value: &Value) -> Self {
        let identity = |key: &str| {
            let raw = value.get(key).filter(|entry| entry.is_object());
            let field = |name: &str| {
                raw.and_then(|entry| entry.get(name))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned()
            };
            BackendIdentity::from_raw(
                Some(&field("provider")),
                Some(&field("model")),
                &field("base_url"),
            )
        };
        let flag = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
        Self {
            candidate: identity("candidate"),
            failed: identity("failed"),
            candidate_in_registry: flag("candidate_in_registry"),
            failed_in_registry: flag("failed_in_registry"),
            scope: value
                .get("scope")
                .and_then(Value::as_str)
                .map(FailureScope::parse)
                .unwrap_or_default(),
        }
    }
}

/// Full composed verdict of one injected fact bundle (used by the parity fixtures).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct IdentityVerdict {
    /// The provider/model-normalized candidate identity.
    pub candidate: BackendIdentity,
    /// The provider/model-normalized failed identity.
    pub failed: BackendIdentity,
    /// `_both_first_class(candidate, failed)`.
    pub both_first_class: bool,
    /// `same_credential_surface(candidate, failed)`.
    pub same_credential_surface: bool,
    /// `same_endpoint(candidate, failed)`.
    pub same_endpoint: bool,
    /// `same_deployment(candidate, failed)`.
    pub same_deployment: bool,
    /// `should_skip_candidate(..., FailureScope::Model)` (the Python default).
    pub skip_model: bool,
    /// `should_skip_candidate(..., FailureScope::Credential)`.
    pub skip_credential: bool,
    /// `should_skip_candidate(..., FailureScope::Endpoint)`.
    pub skip_endpoint: bool,
}

/// Decision core of `_both_first_class` (`backend_identity.py:61-74`).
///
/// Two distinct registered first-class providers have different credential
/// surfaces even on one inference host (`xai-oauth` vs `xai`). Custom/shim aliases
/// are not in the registry, so two aliases at one URL remain the same backend.
pub fn both_first_class(
    a: &BackendIdentity,
    b: &BackendIdentity,
    a_in_registry: bool,
    b_in_registry: bool,
) -> bool {
    if a.provider.is_empty() || b.provider.is_empty() || a.provider == b.provider {
        return false;
    }
    a_in_registry && b_in_registry
}

/// Literal port of `same_credential_surface` (`backend_identity.py:77-88`).
///
/// Conservative: an unprovable axis answers "different" (one wasted RTT) rather
/// than "same" (stranded failover). A missing label falls back to a shared URL.
pub fn same_credential_surface(a: &BackendIdentity, b: &BackendIdentity) -> bool {
    if !a.provider.is_empty() && !b.provider.is_empty() {
        a.provider == b.provider
    } else {
        !a.base_url.is_empty() && a.base_url == b.base_url
    }
}

/// Literal port of `same_endpoint` (`backend_identity.py:91-96`).
///
/// An unknown base URL inherits the provider default, so a shared label implies
/// the same endpoint when either side has no explicit URL.
pub fn same_endpoint(a: &BackendIdentity, b: &BackendIdentity) -> bool {
    if !a.base_url.is_empty() && !b.base_url.is_empty() {
        a.base_url == b.base_url
    } else {
        !a.provider.is_empty() && a.provider == b.provider
    }
}

/// Literal port of `same_deployment` (`backend_identity.py:99-118`).
///
/// Provider + model must match; base URL distinguishes only when BOTH sides carry
/// an explicit URL (same provider+model on two URLs is a pool, not a duplicate).
/// Same-host different-label shims at one URL + model are still one deployment
/// unless both labels are first-class registry providers (`#70893`).
pub fn same_deployment(
    a: &BackendIdentity,
    b: &BackendIdentity,
    a_in_registry: bool,
    b_in_registry: bool,
) -> bool {
    if a.provider.is_empty() || b.provider.is_empty() || a.provider != b.provider {
        return !a.base_url.is_empty()
            && a.base_url == b.base_url
            && !a.model.is_empty()
            && a.model == b.model
            && !both_first_class(a, b, a_in_registry, b_in_registry);
    }
    if a.model.is_empty() || b.model.is_empty() || a.model != b.model {
        return false;
    }
    a.base_url.is_empty() || b.base_url.is_empty() || a.base_url == b.base_url
}

/// Port of `should_skip_candidate` (`backend_identity.py:127-133`), dispatching
/// through the real `_SCOPE_PREDICATES` table (`:121-124`).
pub fn should_skip_candidate(
    candidate: &BackendIdentity,
    failed: &BackendIdentity,
    scope: FailureScope,
    candidate_in_registry: bool,
    failed_in_registry: bool,
) -> bool {
    match scope {
        FailureScope::Credential => same_credential_surface(candidate, failed),
        FailureScope::Endpoint => same_endpoint(candidate, failed),
        FailureScope::Model => {
            same_deployment(candidate, failed, candidate_in_registry, failed_in_registry)
        }
    }
}

/// Compose all six real helpers into one crate-facing verdict for a fact bundle.
pub fn identity_verdict(facts: &IdentityFacts) -> IdentityVerdict {
    let candidate = &facts.candidate;
    let failed = &facts.failed;
    let in_registry = (facts.candidate_in_registry, facts.failed_in_registry);
    IdentityVerdict {
        candidate: candidate.clone(),
        failed: failed.clone(),
        both_first_class: both_first_class(candidate, failed, in_registry.0, in_registry.1),
        same_credential_surface: same_credential_surface(candidate, failed),
        same_endpoint: same_endpoint(candidate, failed),
        same_deployment: same_deployment(candidate, failed, in_registry.0, in_registry.1),
        skip_model: should_skip_candidate(
            candidate,
            failed,
            FailureScope::Model,
            in_registry.0,
            in_registry.1,
        ),
        skip_credential: should_skip_candidate(
            candidate,
            failed,
            FailureScope::Credential,
            in_registry.0,
            in_registry.1,
        ),
        skip_endpoint: should_skip_candidate(
            candidate,
            failed,
            FailureScope::Endpoint,
            in_registry.0,
            in_registry.1,
        ),
    }
}
