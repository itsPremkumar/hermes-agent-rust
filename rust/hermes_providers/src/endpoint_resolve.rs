//! Pure Anthropic-compatible endpoint / base-URL helpers.
//!
//! Ported from `agent/anthropic_endpoints.py` (every predicate/normalizer in
//! that file) plus the two `utils.urls` primitives it imports
//! (`base_url_hostname`, `base_url_host_matches`). These are the decisions the
//! Anthropic adapter makes from the configured base URL: which endpoint family
//! it belongs to, which auth style (x-api-key vs `Authorization: Bearer`) and
//! which host-level routing/beta flags apply. All inputs are injected string
//! facts via [`EndpointFacts`]; nothing here reads env, config, the clock, the
//! network or the filesystem. Byte-parity fixtures live in
//! `migration/fixtures/endpoint_resolve.json`.
//!
//! PARTIAL by design (not ported, because it is not pure): Python's
//! `_is_nous_portal_endpoint` reads the profile-scoped `NOUS_INFERENCE_BASE_URL`
//! override through `hermes_cli.auth._nous_inference_env_override` (the only
//! I/O seam in the source module). The resolved override *base URL string* is
//! injected as [`EndpointFacts::nous_inference_override`] instead; the caller
//! owns the env read. `agent/anthropic_endpoints.py` also contains no endpoint
//! URL-construction helper — it is purely detection/normalization — so none is
//! fabricated here.

/// Anthropic-compatible base URLs that use `Authorization: Bearer` and reject
/// the fine-grained-tool-streaming / context-1m betas (`_MINIMAX_ANTHROPIC_PREFIXES`).
const MINIMAX_ANTHROPIC_PREFIXES: [&str; 2] = [
    "https://api.minimax.io/anthropic",
    "https://api.minimaxi.com/anthropic",
];

/// Kimi / Moonshot model-id prefixes (`_KIMI_FAMILY_MODEL_PREFIXES`), matched
/// case-insensitively after stripping a `vendor/` segment.
const KIMI_FAMILY_MODEL_PREFIXES: [&str; 12] = [
    "kimi-",
    "kimi_",
    "moonshot-",
    "moonshot_",
    "k1.",
    "k1-",
    "k2.",
    "k2-",
    "k25",
    "k2.5",
    "k3.",
    "k3-",
];

/// Known DeepSeek thinking families behind an Anthropic-compatible relay
/// (`_DEEPSEEK_THINKING_MODEL_PREFIXES`).
const DEEPSEEK_THINKING_MODEL_PREFIXES: [&str; 7] = [
    "deepseek-r",
    "deepseek-v4",
    "deepseek_v4",
    "deepseek-pro",
    "deepseek_pro",
    "deepseek-flash",
    "deepseek_flash",
];

/// All string facts the endpoint predicates need. `base_url` and `model`
/// mirror the optional arguments of the Python helpers; `nous_inference_override`
/// is the already-resolved `NOUS_INFERENCE_BASE_URL` string (the one impure
/// seam in the Python source, injected here so the port stays pure).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EndpointFacts {
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub nous_inference_override: Option<String>,
}

impl EndpointFacts {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_base_url(base_url: impl Into<String>) -> Self {
        Self {
            base_url: Some(base_url.into()),
            ..Self::default()
        }
    }

    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    pub fn with_nous_override(mut self, override_url: impl Into<String>) -> Self {
        self.nous_inference_override = Some(override_url.into());
        self
    }

    fn base_url_str(&self) -> &str {
        self.base_url.as_deref().unwrap_or("")
    }
}

// ---------------------------------------------------------------------------
// URL parsing (mirrors Python `urllib.parse.urlsplit` / `utils.urls`)
// ---------------------------------------------------------------------------

/// The netloc/authority and path fields these helpers read from a URL.
struct UrlParts {
    netloc: Option<String>,
    path: String,
}

/// `urllib.parse.urlsplit`-shaped split for the two fields used here.
///
/// `bare_as_authority=true` mirrors `utils.urls._parse_base_url`: a value
/// without `://` is prefixed with `//` so a bare `host[:port][/path]` parses as
/// an authority. `false` mirrors the direct `urlparse(normalized)` call in
/// `_is_azure_anthropic_endpoint` (a scheme-less string is a path, not a host).
/// CPython removes `\t`, `\r` and `\n` anywhere in the URL before splitting.
fn split_url(input: &str, bare_as_authority: bool) -> UrlParts {
    let cleaned: String = input
        .chars()
        .filter(|c| *c != '\t' && *c != '\r' && *c != '\n')
        .collect();
    let trimmed = cleaned.trim();
    if bare_as_authority && !trimmed.contains("://") {
        let prefixed = format!("//{trimmed}");
        return split_authority(&prefixed);
    }
    let mut rest = trimmed;
    if let Some(colon) = rest.find(':') {
        let scheme = &rest[..colon];
        let valid = !scheme.is_empty()
            && scheme.as_bytes()[0].is_ascii_alphabetic()
            && scheme
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'+' || c == b'-' || c == b'.');
        if valid {
            rest = &rest[colon + 1..];
        }
    }
    split_authority(rest)
}

/// The `//authority/path?query#fragment` half of urlsplit: no leading `//`
/// means there is no netloc and the whole remainder is the path.
fn split_authority(url: &str) -> UrlParts {
    let Some(after) = url.strip_prefix("//") else {
        return UrlParts {
            netloc: None,
            path: url.to_string(),
        };
    };
    let end = after.find(['/', '?', '#']).unwrap_or(after.len());
    let (netloc, path) = after.split_at(end);
    UrlParts {
        netloc: Some(netloc.to_string()),
        path: path.to_string(),
    }
}

/// `netloc.rpartition("@")` — the part after the last `@`.
fn userinfo_stripped(netloc: &str) -> &str {
    netloc
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(netloc)
}

/// Bracketed IPv6 content when `[` leads, else everything before the first `:`.
fn hostname_token(hostinfo: &str) -> &str {
    match hostinfo.strip_prefix('[') {
        Some(bracketed) => bracketed.split(']').next().unwrap_or(bracketed),
        None => hostinfo.split(':').next().unwrap_or(hostinfo),
    }
}

/// Python `parsed.hostname` lowercased with trailing FQDN dots stripped
/// (the source then applies `.lower().rstrip(".")` itself).
fn hostname_of(netloc: &str) -> String {
    hostname_token(userinfo_stripped(netloc))
        .to_lowercase()
        .trim_end_matches('.')
        .to_string()
}

/// Port of `utils.urls.base_url_hostname`: lowercased hostname, or `""`.
/// Hostname equality (not substring) is what keeps lookalike URLs from matching.
pub fn base_url_hostname(base_url: &str) -> String {
    let parts = split_url(base_url, true);
    hostname_of(parts.netloc.as_deref().unwrap_or(""))
}

/// Port of `utils.urls.base_url_host_matches`: hostname equals `domain` or is a
/// subdomain of it. Never matches a suffix in the path or a lookalike host.
pub fn base_url_host_matches(base_url: &str, domain: &str) -> bool {
    let hostname = base_url_hostname(base_url);
    let domain = domain.trim().to_lowercase();
    let domain = domain.trim_end_matches('.');
    !hostname.is_empty()
        && !domain.is_empty()
        && (hostname.as_str() == domain || hostname.ends_with(&format!(".{domain}")))
}

// ---------------------------------------------------------------------------
// Normalizers
// ---------------------------------------------------------------------------

/// `_normalize_base_url_text`: `str(base_url).strip()` for a truthy value, else
/// `""`. Injected facts are strings, so a present non-empty string is truthy.
pub fn normalize_base_url_text(base_url: Option<&str>) -> String {
    match base_url {
        Some(s) if !s.is_empty() => s.trim().to_string(),
        _ => String::new(),
    }
}

/// `_normalized_lower`: normalized text with trailing `/` removed and lowercased.
pub fn normalized_lower(base_url: Option<&str>) -> String {
    normalize_base_url_text(base_url)
        .trim_end_matches('/')
        .to_lowercase()
}

// ---------------------------------------------------------------------------
// Endpoint-family / auth-host predicates
// ---------------------------------------------------------------------------

/// `_is_third_party_anthropic_endpoint`: any non-anthropic.com endpoint (own
/// x-api-key keys; skip OAuth detection). No base URL = direct Anthropic API.
pub fn is_third_party_anthropic_endpoint(facts: &EndpointFacts) -> bool {
    let normalized = normalized_lower(facts.base_url.as_deref());
    !normalized.is_empty() && !normalized.contains("anthropic.com")
}

/// `_is_kimi_coding_endpoint`: Kimi's `/coding` route needs a claude-code UA.
pub fn is_kimi_coding_endpoint(facts: &EndpointFacts) -> bool {
    normalized_lower(facts.base_url.as_deref()).starts_with("https://api.kimi.com/coding")
}

/// `_is_opencode_endpoint`: OpenCode's Zen/Go relay (`opencode.ai` host).
pub fn is_opencode_endpoint(facts: &EndpointFacts) -> bool {
    base_url_host_matches(facts.base_url_str(), "opencode.ai")
}

/// `_model_name_is_kimi_family`: official slugs and release lines, matched
/// case-insensitively after stripping a `vendor/` prefix.
pub fn model_name_is_kimi_family(model: Option<&str>) -> bool {
    let Some(model) = model else {
        return false;
    };
    let lower = model.trim().to_lowercase();
    let name = lower.rsplit('/').next().unwrap_or("");
    !name.is_empty()
        && (name == "k3"
            || KIMI_FAMILY_MODEL_PREFIXES
                .iter()
                .any(|p| name.starts_with(*p)))
}

/// `_is_kimi_family_endpoint`: the `/coding` route, any Kimi/Moonshot host, or
/// any endpoint (e.g. a private gateway) whose *model* is in the Kimi family.
pub fn is_kimi_family_endpoint(facts: &EndpointFacts) -> bool {
    is_kimi_coding_endpoint(facts)
        || ["api.kimi.com", "moonshot.ai", "moonshot.cn"]
            .iter()
            .any(|domain| base_url_host_matches(facts.base_url_str(), domain))
        || model_name_is_kimi_family(facts.model.as_deref())
}

/// `_model_name_is_deepseek_thinking`: known DeepSeek thinking families behind
/// an Anthropic-compatible relay (vendor namespace stripped, not arbitrary
/// chat/distill names).
pub fn model_name_is_deepseek_thinking(model: Option<&str>) -> bool {
    let Some(model) = model else {
        return false;
    };
    let lower = model.trim().to_lowercase();
    let name = lower.rsplit('/').next().unwrap_or("");
    !name.is_empty()
        && DEEPSEEK_THINKING_MODEL_PREFIXES
            .iter()
            .any(|p| name.starts_with(*p))
}

/// `_is_deepseek_anthropic_endpoint`: DeepSeek's `/anthropic` route only (the
/// OpenAI-compatible base URL must not be misclassified).
pub fn is_deepseek_anthropic_endpoint(facts: &EndpointFacts) -> bool {
    base_url_host_matches(facts.base_url_str(), "api.deepseek.com")
        && normalized_lower(facts.base_url.as_deref()).contains("/anthropic")
}

/// `_is_nous_portal_endpoint`: the trusted prod host, or a host equal to the
/// injected `NOUS_INFERENCE_BASE_URL` override host (exact hostname equality).
pub fn is_nous_portal_endpoint(facts: &EndpointFacts) -> bool {
    if base_url_host_matches(facts.base_url_str(), "inference-api.nousresearch.com") {
        return true;
    }
    let override_host = facts
        .nous_inference_override
        .as_deref()
        .filter(|value| !value.is_empty())
        .map(base_url_hostname)
        .unwrap_or_default();
    !override_host.is_empty() && base_url_hostname(facts.base_url_str()) == override_host
}

/// `_requires_bearer_auth`: MiniMax, Azure AI Foundry, Palantir/CommandCode
/// proxies and Nous Portal use `Authorization: Bearer` instead of `x-api-key`.
pub fn requires_bearer_auth(facts: &EndpointFacts) -> bool {
    let normalized = normalized_lower(facts.base_url.as_deref());
    is_nous_portal_endpoint(facts)
        || MINIMAX_ANTHROPIC_PREFIXES
            .iter()
            .any(|prefix| normalized.starts_with(*prefix))
        || normalized.contains("azure.com")
        || base_url_host_matches(&normalized, "palantirfoundry.com")
        || base_url_host_matches(&normalized, "api.commandcode.ai")
}

/// `_base_url_needs_context_1m_beta`: Azure still gates 1M context behind a beta.
pub fn base_url_needs_context_1m_beta(facts: &EndpointFacts) -> bool {
    normalize_base_url_text(facts.base_url.as_deref())
        .to_lowercase()
        .contains("azure.com")
}

/// `_is_minimax_anthropic_endpoint`: MiniMax rejects the fine-grained-tool-
/// streaming and context-1m betas (even though it also uses Bearer auth).
pub fn is_minimax_anthropic_endpoint(facts: &EndpointFacts) -> bool {
    let normalized = normalized_lower(facts.base_url.as_deref());
    MINIMAX_ANTHROPIC_PREFIXES
        .iter()
        .any(|prefix| normalized.starts_with(*prefix))
}

/// `_is_azure_anthropic_endpoint`: Azure Foundry / Azure OpenAI hosts serving
/// `/anthropic` (no finite TLD allow-list, so sovereign clouds work). Uses a
/// direct `urlparse` — a scheme-less string has no hostname and cannot match.
pub fn is_azure_anthropic_endpoint(facts: &EndpointFacts) -> bool {
    let normalized = normalize_base_url_text(facts.base_url.as_deref());
    if normalized.is_empty() {
        return false;
    }
    let parts = split_url(&normalized, false);
    let host = hostname_of(parts.netloc.as_deref().unwrap_or(""));
    let host_padded = format!(".{host}.");
    let is_azure_host =
        host_padded.contains(".services.ai.azure.") || host_padded.contains(".openai.azure.");
    is_azure_host && parts.path.to_lowercase().contains("/anthropic")
}

/// `_is_bedrock_runtime_endpoint`: Bedrock runtime hosts (regional, FIPS, `.cn`
/// and VPC names carrying the same label).
pub fn is_bedrock_runtime_endpoint(facts: &EndpointFacts) -> bool {
    let host = base_url_hostname(facts.base_url_str());
    let has_label = host
        .split('.')
        .any(|label| label.starts_with("bedrock-runtime"));
    has_label
        && (base_url_host_matches(&host, "amazonaws.com")
            || base_url_host_matches(&host, "amazonaws.com.cn"))
}

/// `_is_vertex_ai_endpoint`: global and regional `aiplatform.googleapis.com`.
pub fn is_vertex_ai_endpoint(facts: &EndpointFacts) -> bool {
    let host = base_url_hostname(facts.base_url_str());
    host == "aiplatform.googleapis.com" || host.ends_with("-aiplatform.googleapis.com")
}

/// `_is_claude_platform_endpoint`: cloud platforms replay Anthropic's own
/// thinking signatures (Bedrock, Vertex AI, Azure Foundry `/anthropic`).
pub fn is_claude_platform_endpoint(facts: &EndpointFacts) -> bool {
    is_bedrock_runtime_endpoint(facts)
        || is_vertex_ai_endpoint(facts)
        || is_azure_anthropic_endpoint(facts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizers_match_python_shapes() {
        assert_eq!(
            normalize_base_url_text(Some("  https://api.minimax.io/anthropic/  ")),
            "https://api.minimax.io/anthropic/"
        );
        assert_eq!(normalize_base_url_text(None), "");
        assert_eq!(
            normalized_lower(Some("https://API.KIMI.COM/coding/")),
            "https://api.kimi.com/coding"
        );
    }

    #[test]
    fn hostname_is_exact_and_lookalikes_do_not_match() {
        assert_eq!(
            base_url_hostname("http://user:pw@Sub.OPENCODE.ai.:8080/v1"),
            "sub.opencode.ai"
        );
        assert!(base_url_host_matches(
            "https://api.kimi.com/coding",
            "api.kimi.com"
        ));
        assert!(!base_url_host_matches(
            "https://api.kimi.com.evil.com/v1",
            "api.kimi.com"
        ));
        assert!(!base_url_host_matches(
            "https://evil.com/api.kimi.com/v1",
            "api.kimi.com"
        ));
    }

    #[test]
    fn azure_needs_a_scheme_and_anthropic_path() {
        assert!(is_azure_anthropic_endpoint(&EndpointFacts::with_base_url(
            "https://foo.services.ai.azure.net/anthropic"
        )));
        assert!(!is_azure_anthropic_endpoint(&EndpointFacts::with_base_url(
            "foo.services.ai.azure.net/anthropic"
        )));
    }

    #[test]
    fn nous_override_is_injected_not_read() {
        let facts = EndpointFacts::with_base_url("https://staging.nousresearch.com/v1")
            .with_nous_override("https://staging.nousresearch.com/v1");
        assert!(is_nous_portal_endpoint(&facts));
        assert!(requires_bearer_auth(&facts));
    }
}
