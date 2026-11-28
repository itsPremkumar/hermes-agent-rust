//! Pure PROVIDER ROUTING / FAILOVER / MEDIA decision core for the gateway backend.
//!
//! Rust port of the deterministic decisions pinned in
//! `migration/fixtures/gateway_provider_routes.json` (generator:
//! `migration/gen_gateway_provider_routes_fixtures.py`, which reads the real
//! Python sources through `ast` and mirrors them). The Python sources are
//! `providers/base.py`, `hermes_cli/providers.py`, `hermes_cli/runtime_provider.py`,
//! `agent/model_metadata.py`, `agent/error_classifier.py`,
//! `hermes_cli/urllib_security.py`, `agent/image_eviction_policy.py`,
//! `agent/image_gen_provider.py`, `agent/video_gen_provider.py`,
//! `agent/provider_media.py` and `gateway/config_env.py`.
//!
//! # Purity contract
//!
//! No environment reads, filesystem I/O, clock, catalog, config, store, socket,
//! network or real secret value. Every input arrives through [`RouteFacts`];
//! credentials are opaque presence/auth-type facts, never token material, and
//! no verdict field carries a secret. All ordering is deterministic (sort by
//! key, dedupe, then cap); there is no RNG and no map-iteration order dependence.
//!
//! # Reuse, not duplication
//!
//! Pure codecs already live in `hermes_providers` and are called here instead of
//! being re-implemented: `model_meta::vision_capable` (model-id capability),
//! `endpoint_resolve::{base_url_hostname, base_url_host_matches}` (exact-host
//! policy, never substring), `media::size_limit_check` (strict size cap) and
//! `relay::relay_operation_name` (api-mode -> Relay operation table).
//!
//! # PARTIAL - what stays Python-owned
//!
//! Catalog/provider-plugin discovery, credential-pool I/O, base-URL derivation
//! from a credential, the real TLS handshake / proxy install, HTTP redirects,
//! the full regex error classifier and actual route binding all stay in the
//! host. This module decides only: model -> provider + api_mode, auth mode,
//! failover ordering/classification, media eligibility, relay ownership and
//! endpoint policy, plus the fail-closed verdict over all of them.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use serde_json::json;

/// `ProviderProfile.api_mode` default.
const DEFAULT_API_MODE: &str = "chat_completions";
/// `ProviderProfile.auth_type` default.
const DEFAULT_AUTH_TYPE: &str = "api_key";
/// `hermes_cli/providers.py::_FLAT_NAMESPACE_RESELLERS`.
const FLAT_RESELLERS: [&str; 2] = ["opencode-go", "opencode"];
/// `hermes_cli/providers.py::_RESPONSES_NATIVE_HOSTS`.
const RESPONSES_HOSTS: [&str; 2] = ["api.meta.ai", "api.router.com"];
/// `hermes_cli/runtime_provider.py::_VERTEX_NAMES`.
const VERTEX_NAMES: [&str; 5] = [
    "vertex",
    "google-vertex",
    "vertex-ai",
    "gcp-vertex",
    "vertexai",
];
/// `hermes_cli/urllib_security.py::_CROSS_ORIGIN_SAFE_HEADERS`, sorted.
const CROSS_ORIGIN_SAFE_HEADERS: [&str; 2] = ["accept", "user-agent"];
/// `agent/image_eviction_policy.py` caps.
const OUTBOUND_IMAGE_LIMIT: i64 = 20;
const OUTBOUND_IMAGE_HARD_LIMIT: i64 = 100;
const OUTBOUND_IMAGE_BUDGET_BYTES: u64 = 24_000_000;
/// `agent/image_gen_provider.py::save_url_image` / `agent/video_gen_provider.py::save_url_video`.
const IMAGE_SAVE_CAP_BYTES: u64 = 25 * 1024 * 1024;
const VIDEO_SAVE_CAP_BYTES: u64 = 200 * 1024 * 1024;

/// One static provider wire declaration (the host reads it from `ProviderProfile`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderModeFact {
    pub provider: String,
    pub api_mode: String,
}

/// One injected fallback candidate. `order` is the author's deterministic rank.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FallbackCandidate {
    pub provider: String,
    pub model: String,
    pub order: i64,
    pub available: bool,
    pub cooling_down: bool,
}

/// Opaque credential presence/auth-type fact. No token or key value is present.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CredentialFact {
    pub provider: String,
    /// `ProviderProfile.auth_type` / registry row: api_key, oauth_*, aws_sdk,
    /// external_process, vertex, plugin-defined.
    pub auth_type: String,
    pub present: bool,
    pub valid: bool,
}

/// Media attachment request. `byte_len` is the decoded size; counts are injected.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MediaFacts {
    /// `image` or `video`; anything else fails closed.
    pub kind: String,
    pub byte_len: u64,
    pub image_parts: i64,
    /// Injected `ProviderProfile.supports_vision` / catalog lookup result.
    pub supports_vision: bool,
    /// Injected `ProviderProfile.supports_vision_tool_messages`.
    pub supports_vision_tool_messages: bool,
    /// Whether a tool message carries list-type multipart content.
    pub tool_message_list_content: bool,
}

/// Relay ownership facts (from `gateway/config_env.py` + the connector).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RelayFacts {
    pub relay_url_set: bool,
    pub allow_direct_platforms: bool,
    pub platform: String,
    pub fronted_platforms: Vec<String>,
}

/// Base-URL / proxy / TLS policy inputs. No socket or certificate is touched.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EndpointFacts {
    pub base_url: String,
    pub ssl_verify: bool,
    pub custom_ca: bool,
    pub proxy_configured: bool,
    pub cross_origin: bool,
}

/// The already-classified failure signal (classification is injected, not regex'd here).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FailureFacts {
    pub status_code: Option<i64>,
    pub reason: String,
}

/// Every input to one gateway provider-route decision, supplied by the host.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RouteFacts {
    /// Raw model string (may carry `provider:` or `vendor/` routing segments).
    pub model: String,
    /// Configured provider (`""`/`auto` = derive from the model or base URL).
    pub requested_provider: String,
    /// Registry names + aliases (the live registry stays Python/plugin-owned).
    pub known_providers: Vec<String>,
    pub provider_modes: Vec<ProviderModeFact>,
    pub registered_api_modes: Vec<String>,
    /// Already-resolved effective base URL (the host derives it from the credential).
    pub base_url: String,
    /// Persisted `model.api_mode`, or `""`.
    pub api_mode_configured: String,
    pub nous_native_wire: bool,
    pub fallback_limit: i64,
    pub candidates: Vec<FallbackCandidate>,
    pub credentials: Vec<CredentialFact>,
    pub media: MediaFacts,
    pub relay: RelayFacts,
    pub endpoint: EndpointFacts,
    pub failure: FailureFacts,
}

/// Failover treatment of one classified failure.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FailoverVerdict {
    pub reason: String,
    pub class: String,
    pub retryable: bool,
    pub rotate_credential: bool,
    pub fallback: bool,
    pub compress: bool,
}

/// Media eligibility verdict.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MediaVerdict {
    pub eligibility: String,
    pub reason: String,
    pub cap_bytes: u64,
    pub effective_count: i64,
}

/// Relay ownership verdict.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RelayVerdict {
    pub decision: String,
    pub operation: String,
}

/// Base-URL / proxy / TLS policy verdict.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EndpointVerdict {
    pub host: String,
    pub tls: String,
    pub proxy: String,
    pub origin: String,
    #[serde(rename = "cross_origin_safe_headers")]
    pub cross_origin_safe_headers: Vec<String>,
}

/// Composed typed verdict. Field order mirrors the Python mirror exactly so
/// both `serde_json::Value` equality and canonical text replay are stable.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RouteVerdict {
    /// `routed`, `fallback` or `refused`.
    pub verdict: String,
    /// Empty unless refused; an opaque reason code, never a diagnostic with secrets.
    pub reason: String,
    pub provider: String,
    pub api_mode: String,
    /// Bare model id (provider/vendor segment removed); never contains a secret.
    pub model: String,
    pub base_url: String,
    /// `api_key`, `oauth`, `aws`, `vertex`, `external_process` or `none`.
    pub auth_mode: String,
    pub fallback_order: Vec<String>,
    pub failover: FailoverVerdict,
    pub media: MediaVerdict,
    pub relay: RelayVerdict,
    pub endpoint: EndpointVerdict,
}

/// `agent/model_metadata.py::_OLLAMA_TAG_PATTERN` without a regex crate:
/// `^(\d+\.?\d*b|latest|stable|q\d|fp?\d|instruct|chat|coder|vision|text)`.
fn is_ollama_tag(s: &str) -> bool {
    let t = s.trim().to_ascii_lowercase();
    for literal in [
        "latest", "stable", "instruct", "chat", "coder", "vision", "text",
    ] {
        if t.starts_with(literal) {
            return true;
        }
    }
    let bytes = t.as_bytes();
    if bytes.len() >= 2 && bytes[0] == b'q' && bytes[1].is_ascii_digit() {
        return true;
    }
    if bytes.len() >= 2 && bytes[0] == b'f' {
        let digit_at = if bytes.get(1) == Some(&b'p') { 2 } else { 1 };
        if bytes.get(digit_at).is_some_and(u8::is_ascii_digit) {
            return true;
        }
    }
    let mut i = 0usize;
    let mut digits = 0usize;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
        digits += 1;
    }
    if digits == 0 {
        return false;
    }
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
    }
    bytes.get(i) == Some(&b'b')
}

/// `hermes_cli/providers.py::host_mandated_api_mode` - exact-hostname only.
/// Host parsing/matching is delegated to the existing pure codec in
/// `hermes_providers::endpoint_resolve` so lookalike hosts never match.
fn host_mandated_api_mode(base_url: &str) -> String {
    if base_url.is_empty() {
        return String::new();
    }
    let url_lower = base_url.trim_end_matches('/').to_ascii_lowercase();
    let host = hermes_providers::endpoint_resolve::base_url_hostname(base_url);
    if host == "api.actual.inc" {
        return DEFAULT_API_MODE.to_string();
    }
    if host == "api.kimi.com" && url_lower.contains("/coding") {
        return "anthropic_messages".to_string();
    }
    if host == "api.anthropic.com" || url_lower.ends_with("/anthropic") {
        return "anthropic_messages".to_string();
    }
    if RESPONSES_HOSTS.contains(&host.as_str())
        || hermes_providers::endpoint_resolve::base_url_host_matches(base_url, "api.openai.com")
    {
        return "codex_responses".to_string();
    }
    if host.starts_with("bedrock-runtime.")
        && hermes_providers::endpoint_resolve::base_url_host_matches(base_url, "amazonaws.com")
    {
        return "bedrock_converse".to_string();
    }
    String::new()
}

/// Model string -> `(provider, api_mode, bare_model, refusal_reason)`.
/// Mirrors `_strip_provider_prefix` + `determine_api_mode` + `_fallback_api_mode`.
fn resolve_route(facts: &RouteFacts) -> (String, String, String, String) {
    let model = facts.model.trim();
    if model.is_empty() {
        return (
            String::new(),
            String::new(),
            String::new(),
            "unknown_model".to_string(),
        );
    }
    let lower = model.to_ascii_lowercase();
    let known: Vec<String> = facts
        .known_providers
        .iter()
        .map(|p| p.trim().to_ascii_lowercase())
        .collect();
    let requested = facts.requested_provider.trim().to_ascii_lowercase();

    let mut provider = String::new();
    let mut bare = model.to_string();
    if !requested.is_empty() && requested != "auto" {
        provider = requested;
    } else if lower.contains(':') && !lower.starts_with("http") {
        if let Some((prefix, suffix)) = lower.split_once(':') {
            if known.iter().any(|p| p == prefix) && !is_ollama_tag(suffix.trim()) {
                provider = prefix.to_string();
                bare = model
                    .split_once(':')
                    .map_or(model.to_string(), |(_, s)| s.to_string());
            }
        }
    }
    if provider.is_empty() && model.contains('/') {
        if let Some((head, tail)) = model.split_once('/') {
            let head_lower = head.trim().to_ascii_lowercase();
            if known.iter().any(|p| p == &head_lower) {
                provider = head_lower;
                bare = tail.to_string();
            }
        }
    }
    if provider.is_empty() || provider == "auto" {
        provider = if facts.base_url.trim().is_empty() {
            String::new()
        } else {
            "custom".to_string()
        };
    }
    if provider.is_empty() {
        return (
            String::new(),
            String::new(),
            String::new(),
            "unknown_provider".to_string(),
        );
    }
    if provider != "custom" && !known.iter().any(|p| p == &provider) {
        return (
            String::new(),
            String::new(),
            String::new(),
            "unknown_provider".to_string(),
        );
    }

    let mode_for = |name: &str| -> String {
        facts
            .provider_modes
            .iter()
            .find(|row| row.provider.trim().to_ascii_lowercase() == name)
            .map_or_else(|| DEFAULT_API_MODE.to_string(), |row| row.api_mode.clone())
    };
    let registered = |mode: &str| -> bool {
        matches!(
            mode,
            "chat_completions" | "codex_responses" | "anthropic_messages" | "bedrock_converse"
        ) || facts.registered_api_modes.iter().any(|m| m == mode)
    };

    let mandated = host_mandated_api_mode(&facts.base_url);
    let configured = facts.api_mode_configured.trim().to_ascii_lowercase();
    let mode = if !mandated.is_empty() {
        mandated
    } else if ["nous", "nous-portal", "nousresearch"].contains(&provider.as_str()) {
        if facts.nous_native_wire && lower.starts_with("anthropic/") {
            "anthropic_messages".to_string()
        } else {
            DEFAULT_API_MODE.to_string()
        }
    } else if FLAT_RESELLERS.contains(&provider.as_str()) {
        DEFAULT_API_MODE.to_string()
    } else if provider == "bedrock" {
        "bedrock_converse".to_string()
    } else if !configured.is_empty()
        && registered(&configured)
        && provider != "actual"
        && !FLAT_RESELLERS.contains(&provider.as_str())
    {
        configured
    } else {
        let mode = mode_for(&provider);
        if registered(&mode) {
            mode
        } else {
            DEFAULT_API_MODE.to_string()
        }
    };
    (provider, mode, bare, String::new())
}

fn find_credential<'a>(facts: &'a RouteFacts, provider: &str) -> Option<&'a CredentialFact> {
    facts
        .credentials
        .iter()
        .find(|row| row.provider.trim().to_ascii_lowercase() == provider)
}

/// Auth-mode selection. Returns `(mode, refusal_reason)`; no secret is read or emitted.
fn auth_mode(facts: &RouteFacts, provider: &str) -> (String, String) {
    let cred = find_credential(facts, provider);
    let present = cred.is_some_and(|row| row.present && row.valid);
    let auth_type = cred.map_or_else(String::new, |row| row.auth_type.trim().to_ascii_lowercase());
    let mode = if VERTEX_NAMES.contains(&provider) || auth_type == "vertex" {
        "vertex"
    } else if auth_type == "aws_sdk" || provider == "bedrock" {
        "aws"
    } else if matches!(
        auth_type.as_str(),
        "oauth" | "oauth_device_code" | "oauth_external"
    ) {
        "oauth"
    } else if auth_type == "external_process" {
        "external_process"
    } else if matches!(auth_type.as_str(), "" | "api_key" | "plugin-defined") {
        DEFAULT_AUTH_TYPE
    } else {
        "none"
    };
    if !present {
        return ("none".to_string(), "missing_credentials".to_string());
    }
    if mode == "none" {
        return ("none".to_string(), "unsupported_auth_type".to_string());
    }
    (mode.to_string(), String::new())
}

/// `agent/error_classifier.py::FailoverReason` treatment table. `status_code`
/// is mapped to a reason first when the caller did not supply one.
fn failover(facts: &RouteFacts) -> FailoverVerdict {
    let reason = if !facts.failure.reason.trim().is_empty() {
        facts.failure.reason.trim().to_ascii_lowercase()
    } else {
        match facts.failure.status_code {
            Some(401) | Some(403) => "auth",
            Some(402) => "billing",
            Some(404) => "model_not_found",
            Some(413) => "payload_too_large",
            Some(429) => "rate_limit",
            Some(500) | Some(502) => "server_error",
            Some(503) | Some(529) => "overloaded",
            _ => "",
        }
        .to_string()
    };
    let (class, retryable, rotate, fallback, compress) = match reason.as_str() {
        "auth" => ("rotate", true, true, true, false),
        "billing" => ("rotate", false, true, true, false),
        "rate_limit" => ("rotate", true, true, true, false),
        "upstream_rate_limit" => ("fallback", false, false, true, false),
        "upstream_blocked" => ("fallback", false, false, true, false),
        "overloaded" | "server_error" | "timeout" => ("transient", true, false, true, false),
        "ssl_cert_verification" => ("deterministic", false, false, true, false),
        "context_overflow" | "payload_too_large" => ("compress", false, false, false, true),
        "image_too_large" => ("compress", true, false, false, true),
        "image_corrupt" => ("deterministic", true, false, false, false),
        "model_not_found" => ("deterministic", false, false, true, false),
        "provider_policy_blocked" => ("policy", false, false, true, false),
        "data_policy_denied" | "content_policy_blocked" | "guardrail_blocked" => {
            ("policy", false, false, false, false)
        }
        "model_entitlement" => ("rotate", false, true, true, false),
        "format_error" => ("deterministic", false, false, false, false),
        "role_alternation" | "reasoning_mandatory" => ("deterministic", true, false, false, false),
        _ => ("unknown", true, false, true, false),
    };
    FailoverVerdict {
        reason,
        class: class.to_string(),
        retryable,
        rotate_credential: rotate,
        fallback,
        compress,
    }
}

/// Deterministic fallback ordering: filter, auth-skip, sort by key, dedupe, cap.
fn fallback_order(facts: &RouteFacts, provider: &str, fail: &FailoverVerdict) -> Vec<String> {
    let mut rows: Vec<&FallbackCandidate> = facts
        .candidates
        .iter()
        .filter(|c| c.available && !c.cooling_down)
        .collect();
    if (fail.class == "rotate" || fail.class == "deterministic")
        && (fail.reason == "auth" || fail.reason == "model_entitlement")
    {
        rows.retain(|c| c.provider.trim().to_ascii_lowercase() != provider);
    }
    rows.sort_by(|a, b| {
        let ak = (
            a.order,
            a.provider.to_ascii_lowercase(),
            a.model.to_ascii_lowercase(),
        );
        let bk = (
            b.order,
            b.provider.to_ascii_lowercase(),
            b.model.to_ascii_lowercase(),
        );
        ak.cmp(&bk)
    });
    let mut seen: Vec<(String, String)> = Vec::new();
    let mut out = Vec::new();
    for row in rows {
        let key = (
            row.provider.to_ascii_lowercase(),
            row.model.to_ascii_lowercase(),
        );
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        out.push(format!("{}/{}", row.provider, row.model));
    }
    out.truncate(facts.fallback_limit.max(0) as usize);
    out
}

/// Media attachment eligibility + size caps.
fn media_decision(facts: &RouteFacts, bare: &str) -> MediaVerdict {
    let m = &facts.media;
    let kind = m.kind.trim().to_ascii_lowercase();
    let count = m.image_parts;
    let size = m.byte_len;
    if kind == "image" {
        let cap = IMAGE_SAVE_CAP_BYTES;
        if count > OUTBOUND_IMAGE_HARD_LIMIT {
            return MediaVerdict {
                eligibility: "refused".to_string(),
                reason: "hard_image_limit".to_string(),
                cap_bytes: cap,
                effective_count: count,
            };
        }
        if hermes_providers::media::size_limit_check(size, cap).is_err() {
            return MediaVerdict {
                eligibility: "refused".to_string(),
                reason: "over_cap".to_string(),
                cap_bytes: cap,
                effective_count: count,
            };
        }
        if !m.supports_vision && !hermes_providers::model_meta::vision_capable(bare) {
            return MediaVerdict {
                eligibility: "refused".to_string(),
                reason: "provider_no_vision".to_string(),
                cap_bytes: cap,
                effective_count: count,
            };
        }
        if m.tool_message_list_content && !m.supports_vision_tool_messages {
            return MediaVerdict {
                eligibility: "refused".to_string(),
                reason: "tool_content_unsupported".to_string(),
                cap_bytes: cap,
                effective_count: count,
            };
        }
        let effective = count.min(OUTBOUND_IMAGE_LIMIT);
        if size > OUTBOUND_IMAGE_BUDGET_BYTES {
            return MediaVerdict {
                eligibility: "downgraded".to_string(),
                reason: "over_outbound_budget".to_string(),
                cap_bytes: cap,
                effective_count: effective,
            };
        }
        if effective != count {
            return MediaVerdict {
                eligibility: "downgraded".to_string(),
                reason: "image_count_capped".to_string(),
                cap_bytes: cap,
                effective_count: effective,
            };
        }
        return MediaVerdict {
            eligibility: "allowed".to_string(),
            reason: String::new(),
            cap_bytes: cap,
            effective_count: effective,
        };
    }
    if kind == "video" {
        let cap = VIDEO_SAVE_CAP_BYTES;
        if hermes_providers::media::size_limit_check(size, cap).is_err() {
            return MediaVerdict {
                eligibility: "refused".to_string(),
                reason: "over_cap".to_string(),
                cap_bytes: cap,
                effective_count: 0,
            };
        }
        return MediaVerdict {
            eligibility: "allowed".to_string(),
            reason: String::new(),
            cap_bytes: cap,
            effective_count: 0,
        };
    }
    MediaVerdict {
        eligibility: "refused".to_string(),
        reason: "unknown_kind".to_string(),
        cap_bytes: 0,
        effective_count: 0,
    }
}

/// Relay ownership. The operation name comes from the existing Relay codec.
fn relay_decision(facts: &RouteFacts, api_mode: &str) -> RelayVerdict {
    let r = &facts.relay;
    let platform = r.platform.trim().to_ascii_lowercase();
    let special = ["relay", "local", "api_server", "webhook"];
    let mut owns = r.relay_url_set
        && (!r.allow_direct_platforms
            || r.fronted_platforms
                .iter()
                .any(|p| p.trim().to_ascii_lowercase() == platform));
    if special.contains(&platform.as_str()) {
        owns = false;
    }
    let operation =
        hermes_providers::relay::relay_operation_name("", Some(&json!({ "api_mode": api_mode })));
    let decision = if owns {
        if operation.is_empty() {
            "relay_operation_unavailable"
        } else {
            "relay_owns_platform"
        }
    } else {
        "direct_allowed"
    };
    RelayVerdict {
        decision: decision.to_string(),
        operation,
    }
}

/// Base-URL / proxy / TLS origin policy (no socket or certificate is touched).
fn endpoint_decision(facts: &RouteFacts) -> EndpointVerdict {
    let e = &facts.endpoint;
    let base = if e.base_url.trim().is_empty() {
        facts.base_url.trim()
    } else {
        e.base_url.trim()
    };
    let lowered = base.to_ascii_lowercase();
    let tls = if lowered.starts_with("https://") {
        if e.custom_ca {
            "custom_ca"
        } else if e.ssl_verify {
            "verify"
        } else {
            "no_verify"
        }
    } else if lowered.starts_with("http://") {
        "plaintext"
    } else {
        "no_endpoint"
    };
    let proxy = if e.proxy_configured {
        "preserve_installed"
    } else {
        "direct"
    };
    let origin = if e.cross_origin {
        "sanitize_cross_origin_headers"
    } else {
        "preserve_same_origin"
    };
    EndpointVerdict {
        host: hermes_providers::endpoint_resolve::base_url_hostname(base),
        tls: tls.to_string(),
        proxy: proxy.to_string(),
        origin: origin.to_string(),
        cross_origin_safe_headers: CROSS_ORIGIN_SAFE_HEADERS
            .iter()
            .map(|name| (*name).to_string())
            .collect(),
    }
}

/// Compose the typed verdict. Unknown provider/model, missing credentials and
/// a refused media attachment all fail closed with an opaque reason code.
pub fn decide(facts: &RouteFacts) -> RouteVerdict {
    let (provider, api_mode, bare, route_reason) = resolve_route(facts);
    let fail = failover(facts);
    let media = media_decision(facts, &bare);
    let relay = relay_decision(facts, &api_mode);
    let endpoint = endpoint_decision(facts);
    let (auth, auth_reason) = auth_mode(facts, &provider);
    let order = fallback_order(facts, &provider, &fail);

    let mut refusal = route_reason;
    if refusal.is_empty() {
        refusal = auth_reason;
    }
    if refusal.is_empty() && media.eligibility == "refused" {
        refusal = format!("media_{}", media.reason);
    }
    let verdict = if !refusal.is_empty() {
        "refused"
    } else if fail.fallback && !order.is_empty() {
        "fallback"
    } else {
        "routed"
    };

    RouteVerdict {
        verdict: verdict.to_string(),
        reason: refusal,
        provider,
        api_mode,
        model: bare,
        base_url: facts.base_url.clone(),
        auth_mode: auth,
        fallback_order: order,
        failover: fail,
        media,
        relay,
        endpoint,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ollama_tags_are_preserved_but_versions_are_not_providers() {
        assert!(is_ollama_tag("0.5b"));
        assert!(is_ollama_tag("7B"));
        assert!(is_ollama_tag("latest"));
        assert!(is_ollama_tag("fp8"));
        assert!(is_ollama_tag("instruct"));
        assert!(!is_ollama_tag("gpt-5.5"));
        assert!(!is_ollama_tag("5"));
    }

    #[test]
    fn unknown_provider_and_model_fail_closed() {
        let empty = RouteFacts::default();
        assert_eq!(decide(&empty).verdict, "refused");
        assert_eq!(decide(&empty).reason, "unknown_model");

        let facts = RouteFacts {
            model: "m".to_string(),
            requested_provider: "mystery".to_string(),
            ..RouteFacts::default()
        };
        assert_eq!(decide(&facts).reason, "unknown_provider");
    }

    #[test]
    fn missing_credentials_never_emit_a_secret() {
        let facts = RouteFacts {
            model: "gpt-5.5".to_string(),
            requested_provider: "openai".to_string(),
            known_providers: vec!["openai".to_string()],
            credentials: vec![CredentialFact {
                provider: "openai".to_string(),
                auth_type: "api_key".to_string(),
                present: false,
                valid: true,
            }],
            ..RouteFacts::default()
        };
        let verdict = decide(&facts);
        assert_eq!(verdict.verdict, "refused");
        assert_eq!(verdict.reason, "missing_credentials");
        assert_eq!(verdict.auth_mode, "none");
        // The verdict has no credential carrier field at all.
        let wire = serde_json::to_value(&verdict).expect("verdict serializes");
        for carrier in [
            "token",
            "api_key",
            "password",
            "client_secret",
            "access_token",
        ] {
            assert!(
                wire.get(carrier).is_none(),
                "no {carrier} field in a verdict"
            );
        }
    }

    #[test]
    fn host_mandate_uses_hostname_not_substring() {
        assert_eq!(
            host_mandated_api_mode("https://api.openai.com/v1"),
            "codex_responses"
        );
        assert_eq!(
            host_mandated_api_mode("https://us.api.openai.com/v1"),
            "codex_responses"
        );
        assert_eq!(
            host_mandated_api_mode("https://api.openai.com.attacker.test/v1"),
            ""
        );
        assert_eq!(
            host_mandated_api_mode("https://api.anthropic.com/v1"),
            "anthropic_messages"
        );
    }

    #[test]
    fn failover_policy_refusal_does_not_fallback() {
        let facts = RouteFacts {
            failure: FailureFacts {
                status_code: None,
                reason: "content_policy_blocked".to_string(),
            },
            candidates: vec![FallbackCandidate {
                provider: "anthropic".to_string(),
                model: "claude-opus-5".to_string(),
                order: 0,
                available: true,
                cooling_down: false,
            }],
            ..RouteFacts::default()
        };
        let fail = failover(&facts);
        assert_eq!(fail.class, "policy");
        assert!(!fail.fallback);
        assert!(!fail.retryable);
    }

    #[test]
    fn media_caps_are_strict_and_fail_closed() {
        let mut facts = RouteFacts::default();
        facts.media.kind = "video".to_string();
        facts.media.byte_len = VIDEO_SAVE_CAP_BYTES;
        assert_eq!(
            media_decision(&facts, "claude-opus-5").eligibility,
            "allowed"
        );
        facts.media.byte_len = VIDEO_SAVE_CAP_BYTES + 1;
        assert_eq!(media_decision(&facts, "claude-opus-5").reason, "over_cap");
    }

    #[test]
    fn relay_operation_comes_from_the_existing_codec() {
        let facts = RouteFacts {
            relay: RelayFacts {
                relay_url_set: true,
                allow_direct_platforms: false,
                platform: "telegram".to_string(),
                fronted_platforms: Vec::new(),
            },
            ..RouteFacts::default()
        };
        let verdict = relay_decision(&facts, "chat_completions");
        assert_eq!(verdict.decision, "relay_owns_platform");
        assert_eq!(verdict.operation, "openai.chat_completions");
        assert_eq!(relay_decision(&facts, "custom_wire").operation, "");
    }
}
