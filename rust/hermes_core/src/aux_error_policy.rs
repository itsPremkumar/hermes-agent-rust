//! Pure auxiliary error-policy decisions — `hermes_core`-native port (F4).
//!
//! Faithful port of the eight pure top-level helpers in
//! `agent/auxiliary_error_policy.py` (found by grep; the only other top-level
//! def, `classify_attempt` at `:44-57`, is an impure adapter and is NOT ported):
//!
//! * `same_provider_retry` (`:60-61`), `auth_refresh` (`:64-65`),
//!   `same_key_retry` (`:68-69`), `resend_cannot_help` (`:72-74`),
//!   `benches_provider` (`:77-78`).
//! * `fallback_label` (`:81-104`) — the module's `_LABELS` (`:26-31`),
//!   `_REQUEST_SHAPE` (`:20-25`) and terminal-rung rules.
//! * `ladder_accepts` (`:107-109`) and `stream_negotiation_reraises`
//!   (`:112-117`) — the `_PROVIDER_REFUSALS` union (`:32`).
//!
//! Every impure dependency is injected through [`AuxErrorPolicyFacts`]: the
//! `ClassifiedError` reason / status / retry hints, its `error_context` reduced
//! to boolean flags, and `Failure.rejects_parameter`. `rung_spent` is a
//! keyword-only argument on the two helpers that read it, so it stays a
//! separate parameter (Python calls it explicitly at each site).
//!
//! # PARTIAL (documented honestly)
//!
//! * `classify_attempt` (`:44-57`) reads a client's `base_url` / `api_key`,
//!   late-imports `httpx` and calls `agent.error_classifier.classify_api_error`
//!   (plugin/profile hooks, welcome-host state). Its output — the reason and
//!   recovery hints — enters as facts; no classifier, credential, env, clock,
//!   filesystem, network or LLM is read here.
//! * Python's set memberships (`TRANSIENT_REASONS`, `POLICY_REFUSAL_REASONS`,
//!   `_REQUEST_SHAPE`, `_PROVIDER_REFUSALS`) and the `_LABELS` dict are mirrored
//!   as order-independent predicates/table lookups, so no iteration order is
//!   observable. The generator emits sorted allowlists for freshness checks.
//! * `error_context` values other than the recorded flags/key-presence are not
//!   represented; Python's `bool(context.get(...))` means only presence/truth
//!   matters for the decisions ported here.
//!
//! # Overlap note
//!
//! `hermes_providers::aux_error_policy` already carries the same decisions
//! under `AuxErrorFacts` / `AuxErrorVerdict`. This is the requested
//! `hermes_core`-native port with `AuxErrorPolicyFacts` /
//! `AuxErrorPolicyVerdict` and Python-defaulted `from_value`; it shares the
//! same fixture (`migration/fixtures/aux_error_policy.json`). Byte parity
//! lives in `tests/aux_error_policy_parity.rs`.

#![forbid(unsafe_code)]

use serde::Serialize;
use serde::ser::Serializer;
use serde_json::Value;

/// `agent/auxiliary_error_policy.py:17-18` module constants.
pub const AUTH_ERROR: &str = "auth error";
pub const PAYMENT_ERROR: &str = "payment error";
pub const MODEL_INCOMPATIBLE: &str = "model incompatible with route";
pub const MODEL_NOT_FOUND: &str = "model not found";
/// `:26-31` static label values.
pub const RATE_LIMIT: &str = "rate limit";
pub const INVALID_PROVIDER_RESPONSE: &str = "invalid provider response";
pub const PROVIDER_OVERLOADED: &str = "provider overloaded";
pub const SERVER_ERROR: &str = "server error";
pub const LONG_CONTEXT_TIER: &str = "long context tier";
/// Non-static label values produced by `fallback_label`'s branches.
pub const CONNECTION_ERROR: &str = "connection error";
pub const REQUEST_TIMED_OUT: &str = "request timed out";
pub const STRUCTURED_PROVIDER_ERROR: &str = "structured provider error";
/// `agent/error_classifier.py:69` — Python's classifier-failure fallback.
pub const UNKNOWN_REASON: &str = "unknown";

/// `agent.error_classifier.FailoverReason` (`:35-69`), stored by its
/// `.value` so `reason is _R.x` becomes an equality check on the canonical
/// string. `Other` carries an unrecognised future reason verbatim, so the
/// dynamic `reason.value.replace("_", " ")` branch still works.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuxFailoverReason {
    Auth,
    AuthPermanent,
    Billing,
    RateLimit,
    UpstreamRateLimit,
    UpstreamBlocked,
    Overloaded,
    ServerError,
    Timeout,
    SslCertVerification,
    ContextOverflow,
    PayloadTooLarge,
    ImageTooLarge,
    ImageCorrupt,
    ModelNotFound,
    ProviderPolicyBlocked,
    DataPolicyDenied,
    ContentPolicyBlocked,
    GuardrailBlocked,
    ModelEntitlement,
    IncompleteResponse,
    FormatError,
    RoleAlternation,
    InvalidEncryptedContent,
    MultimodalToolContentUnsupported,
    ReasoningMandatory,
    ThinkingSignature,
    LongContextTier,
    OAuthLongContextBetaForbidden,
    LlamaCppGrammarPattern,
    Unknown,
    Other(String),
}

impl AuxFailoverReason {
    /// The exact Python `FailoverReason.value` string.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Auth => "auth",
            Self::AuthPermanent => "auth_permanent",
            Self::Billing => "billing",
            Self::RateLimit => "rate_limit",
            Self::UpstreamRateLimit => "upstream_rate_limit",
            Self::UpstreamBlocked => "upstream_blocked",
            Self::Overloaded => "overloaded",
            Self::ServerError => "server_error",
            Self::Timeout => "timeout",
            Self::SslCertVerification => "ssl_cert_verification",
            Self::ContextOverflow => "context_overflow",
            Self::PayloadTooLarge => "payload_too_large",
            Self::ImageTooLarge => "image_too_large",
            Self::ImageCorrupt => "image_corrupt",
            Self::ModelNotFound => "model_not_found",
            Self::ProviderPolicyBlocked => "provider_policy_blocked",
            Self::DataPolicyDenied => "data_policy_denied",
            Self::ContentPolicyBlocked => "content_policy_blocked",
            Self::GuardrailBlocked => "guardrail_blocked",
            Self::ModelEntitlement => "model_entitlement",
            Self::IncompleteResponse => "incomplete_response",
            Self::FormatError => "format_error",
            Self::RoleAlternation => "role_alternation",
            Self::InvalidEncryptedContent => "invalid_encrypted_content",
            Self::MultimodalToolContentUnsupported => "multimodal_tool_content_unsupported",
            Self::ReasoningMandatory => "reasoning_mandatory",
            Self::ThinkingSignature => "thinking_signature",
            Self::LongContextTier => "long_context_tier",
            Self::OAuthLongContextBetaForbidden => "oauth_long_context_beta_forbidden",
            Self::LlamaCppGrammarPattern => "llama_cpp_grammar_pattern",
            Self::Unknown => UNKNOWN_REASON,
            Self::Other(text) => text,
        }
    }

    /// Inverse of [`Self::as_str`], total over arbitrary injected strings.
    pub fn from_reason(text: &str) -> Self {
        match text {
            "auth" => Self::Auth,
            "auth_permanent" => Self::AuthPermanent,
            "billing" => Self::Billing,
            "rate_limit" => Self::RateLimit,
            "upstream_rate_limit" => Self::UpstreamRateLimit,
            "upstream_blocked" => Self::UpstreamBlocked,
            "overloaded" => Self::Overloaded,
            "server_error" => Self::ServerError,
            "timeout" => Self::Timeout,
            "ssl_cert_verification" => Self::SslCertVerification,
            "context_overflow" => Self::ContextOverflow,
            "payload_too_large" => Self::PayloadTooLarge,
            "image_too_large" => Self::ImageTooLarge,
            "image_corrupt" => Self::ImageCorrupt,
            "model_not_found" => Self::ModelNotFound,
            "provider_policy_blocked" => Self::ProviderPolicyBlocked,
            "data_policy_denied" => Self::DataPolicyDenied,
            "content_policy_blocked" => Self::ContentPolicyBlocked,
            "guardrail_blocked" => Self::GuardrailBlocked,
            "model_entitlement" => Self::ModelEntitlement,
            "incomplete_response" => Self::IncompleteResponse,
            "format_error" => Self::FormatError,
            "role_alternation" => Self::RoleAlternation,
            "invalid_encrypted_content" => Self::InvalidEncryptedContent,
            "multimodal_tool_content_unsupported" => Self::MultimodalToolContentUnsupported,
            "reasoning_mandatory" => Self::ReasoningMandatory,
            "thinking_signature" => Self::ThinkingSignature,
            "long_context_tier" => Self::LongContextTier,
            "oauth_long_context_beta_forbidden" => Self::OAuthLongContextBetaForbidden,
            "llama_cpp_grammar_pattern" => Self::LlamaCppGrammarPattern,
            UNKNOWN_REASON => Self::Unknown,
            other => Self::Other(other.to_string()),
        }
    }
}

/// Every fact the eight policy decisions read. Missing / wrong-typed fields
/// use the Python defaults documented on [`Self::from_value`]; there is no
/// `unwrap`/`expect` on a production path.
#[derive(Debug, Clone, PartialEq)]
pub struct AuxErrorPolicyFacts {
    /// `verdict.reason.value` — `FailoverReason.unknown` when absent.
    pub reason: AuxFailoverReason,
    /// `verdict.status_code`, checked only by `stream_negotiation_reraises`.
    pub status_code: Option<i64>,
    /// `ClassifiedError.retryable` — Python default `True`.
    pub retryable: bool,
    pub should_fallback: bool,
    pub should_rotate_credential: bool,
    /// `Failure.rejects_parameter` — namedtuple default `False`.
    pub rejects_parameter: bool,
    // `verdict.error_context` flags, injected as booleans.
    pub interrupted: bool,
    pub transport_connection: bool,
    pub statusless_structured: bool,
    pub hook_declines_fallback: bool,
    pub route_rejects_model: bool,
    pub quota_exhausted: bool,
    /// Key presence of `error_context["welcome_refusal"]`.
    pub welcome_refusal: bool,
}

impl AuxErrorPolicyFacts {
    /// Build the facts from one fixture's `facts` object.
    ///
    /// Python defaults: `reason=unknown` (classifier fallback),
    /// `status_code=None`, `retryable=True` (`ClassifiedError` dataclass
    /// default), `should_fallback=False`, `should_rotate_credential=False`
    /// (dataclass defaults), `rejects_parameter=False` (`Failure` namedtuple
    /// default), and every `error_context.get(...)` flag `False`. The fixture
    /// harness always supplies all keys explicitly, so these defaults only
    /// matter for direct callers. `rung_spent` is a helper argument, not a
    /// fact, and is deliberately not read here.
    pub fn from_value(value: &Value) -> Self {
        let bool_field = |key: &str| value.get(key).and_then(Value::as_bool).unwrap_or(false);
        let reason = value
            .get("reason")
            .and_then(Value::as_str)
            .map(AuxFailoverReason::from_reason)
            .unwrap_or(AuxFailoverReason::Unknown);
        Self {
            reason,
            status_code: value.get("status_code").and_then(Value::as_i64),
            retryable: value
                .get("retryable")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            should_fallback: bool_field("should_fallback"),
            should_rotate_credential: bool_field("should_rotate_credential"),
            rejects_parameter: bool_field("rejects_parameter"),
            interrupted: bool_field("interrupted"),
            transport_connection: bool_field("transport_connection"),
            statusless_structured: bool_field("statusless_structured"),
            hook_declines_fallback: bool_field("hook_declines_fallback"),
            route_rejects_model: bool_field("route_rejects_model"),
            quota_exhausted: bool_field("quota_exhausted"),
            welcome_refusal: bool_field("welcome_refusal"),
        }
    }
}

/// The label vocabulary `fallback_label` returns and that logs / unhealthy
/// marks / candidate quarantine TTLs key on (`agent/auxiliary_error_policy.py`
/// `:17-31,86-104`). Serializes as the exact Python string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuxErrorLabel {
    AuthError,
    PaymentError,
    ModelNotFound,
    ModelIncompatible,
    RateLimit,
    ConnectionError,
    RequestTimedOut,
    StructuredProviderError,
    InvalidProviderResponse,
    ProviderOverloaded,
    ServerError,
    LongContextTier,
    /// `reason.value.replace("_", " ")` for a `should_fallback` reason with no
    /// static label.
    Other(String),
}

impl AuxErrorLabel {
    /// The exact string Python records for this label.
    pub fn as_str(&self) -> &str {
        match self {
            Self::AuthError => AUTH_ERROR,
            Self::PaymentError => PAYMENT_ERROR,
            Self::ModelNotFound => MODEL_NOT_FOUND,
            Self::ModelIncompatible => MODEL_INCOMPATIBLE,
            Self::RateLimit => RATE_LIMIT,
            Self::ConnectionError => CONNECTION_ERROR,
            Self::RequestTimedOut => REQUEST_TIMED_OUT,
            Self::StructuredProviderError => STRUCTURED_PROVIDER_ERROR,
            Self::InvalidProviderResponse => INVALID_PROVIDER_RESPONSE,
            Self::ProviderOverloaded => PROVIDER_OVERLOADED,
            Self::ServerError => SERVER_ERROR,
            Self::LongContextTier => LONG_CONTEXT_TIER,
            Self::Other(text) => text,
        }
    }

    /// Inverse of [`Self::as_str`], used by the recorded fixtures.
    pub fn from_label(label: &str) -> Self {
        match label {
            AUTH_ERROR => Self::AuthError,
            PAYMENT_ERROR => Self::PaymentError,
            MODEL_NOT_FOUND => Self::ModelNotFound,
            MODEL_INCOMPATIBLE => Self::ModelIncompatible,
            RATE_LIMIT => Self::RateLimit,
            CONNECTION_ERROR => Self::ConnectionError,
            REQUEST_TIMED_OUT => Self::RequestTimedOut,
            STRUCTURED_PROVIDER_ERROR => Self::StructuredProviderError,
            INVALID_PROVIDER_RESPONSE => Self::InvalidProviderResponse,
            PROVIDER_OVERLOADED => Self::ProviderOverloaded,
            SERVER_ERROR => Self::ServerError,
            LONG_CONTEXT_TIER => Self::LongContextTier,
            other => Self::Other(other.to_string()),
        }
    }
}

impl Serialize for AuxErrorLabel {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

/// `error_classifier.TRANSIENT_REASONS` (`:73`).
fn is_transient(reason: &AuxFailoverReason) -> bool {
    matches!(
        reason,
        AuxFailoverReason::Timeout | AuxFailoverReason::Overloaded | AuxFailoverReason::ServerError
    )
}

/// `error_classifier.POLICY_REFUSAL_REASONS` (`:75-76`).
fn is_policy_refusal(reason: &AuxFailoverReason) -> bool {
    matches!(
        reason,
        AuxFailoverReason::DataPolicyDenied
            | AuxFailoverReason::ContentPolicyBlocked
            | AuxFailoverReason::GuardrailBlocked
    )
}

/// `_PROVIDER_REFUSALS = TRANSIENT_REASONS | {...}` (`:32`).
fn is_provider_refusal(reason: &AuxFailoverReason) -> bool {
    is_transient(reason)
        || matches!(
            reason,
            AuxFailoverReason::Auth
                | AuxFailoverReason::AuthPermanent
                | AuxFailoverReason::Billing
                | AuxFailoverReason::RateLimit
                | AuxFailoverReason::UpstreamRateLimit
        )
}

/// The module's `_REQUEST_SHAPE` frozenset (`:20-25`).
fn is_request_shape(reason: &AuxFailoverReason) -> bool {
    matches!(
        reason,
        AuxFailoverReason::FormatError
            | AuxFailoverReason::RoleAlternation
            | AuxFailoverReason::MultimodalToolContentUnsupported
            | AuxFailoverReason::ReasoningMandatory
            | AuxFailoverReason::LlamaCppGrammarPattern
            | AuxFailoverReason::ImageTooLarge
            | AuxFailoverReason::ImageCorrupt
            | AuxFailoverReason::InvalidEncryptedContent
            | AuxFailoverReason::ThinkingSignature
            | AuxFailoverReason::ContextOverflow
            | AuxFailoverReason::PayloadTooLarge
            | AuxFailoverReason::OAuthLongContextBetaForbidden
    )
}

/// The module's `_LABELS` table (`:26-31`).
fn static_label(reason: &AuxFailoverReason) -> Option<AuxErrorLabel> {
    match reason {
        AuxFailoverReason::Auth | AuxFailoverReason::AuthPermanent => {
            Some(AuxErrorLabel::AuthError)
        }
        AuxFailoverReason::Billing => Some(AuxErrorLabel::PaymentError),
        AuxFailoverReason::RateLimit | AuxFailoverReason::UpstreamRateLimit => {
            Some(AuxErrorLabel::RateLimit)
        }
        AuxFailoverReason::ModelNotFound => Some(AuxErrorLabel::ModelNotFound),
        AuxFailoverReason::ModelEntitlement => Some(AuxErrorLabel::ModelIncompatible),
        AuxFailoverReason::IncompleteResponse => Some(AuxErrorLabel::InvalidProviderResponse),
        AuxFailoverReason::Overloaded => Some(AuxErrorLabel::ProviderOverloaded),
        AuxFailoverReason::ServerError => Some(AuxErrorLabel::ServerError),
        AuxFailoverReason::LongContextTier => Some(AuxErrorLabel::LongContextTier),
        _ => None,
    }
}

/// Port of `same_provider_retry` (`:60-61`).
pub fn same_provider_retry(facts: &AuxErrorPolicyFacts) -> bool {
    is_transient(&facts.reason) && facts.retryable
}

/// Port of `auth_refresh` (`:64-65`): only a first-order auth rotates.
pub fn auth_refresh(facts: &AuxErrorPolicyFacts) -> bool {
    facts.reason == AuxFailoverReason::Auth && facts.should_rotate_credential
}

/// Port of `same_key_retry` (`:68-69`): a non-exhausted rate limit keeps the key.
pub fn same_key_retry(facts: &AuxErrorPolicyFacts) -> bool {
    facts.reason == AuxFailoverReason::RateLimit && facts.retryable && !facts.quota_exhausted
}

/// Port of `resend_cannot_help` (`:72-74`).
pub fn resend_cannot_help(facts: &AuxErrorPolicyFacts) -> bool {
    is_policy_refusal(&facts.reason) || facts.interrupted
}

/// Port of `benches_provider` (`:77-78`).
pub fn benches_provider(facts: &AuxErrorPolicyFacts) -> bool {
    facts.reason == AuxFailoverReason::Billing || facts.quota_exhausted
}

/// Port of `fallback_label` (`:81-104`), including Python's `and`-before-`or`
/// precedence on line 98.
pub fn fallback_label(facts: &AuxErrorPolicyFacts, rung_spent: bool) -> Option<AuxErrorLabel> {
    let structured = facts
        .statusless_structured
        .then_some(AuxErrorLabel::StructuredProviderError);
    if facts.hook_declines_fallback {
        return None;
    }
    if benches_provider(facts) {
        return Some(AuxErrorLabel::PaymentError);
    }
    if facts.reason == AuxFailoverReason::Timeout {
        return Some(if facts.transport_connection {
            AuxErrorLabel::ConnectionError
        } else {
            AuxErrorLabel::RequestTimedOut
        });
    }
    if let Some(labelled) = static_label(&facts.reason) {
        return Some(labelled);
    }
    // Terminal: every provider would get the same request (a safety refusal is
    // of the content itself).
    if facts.reason == AuxFailoverReason::ContentPolicyBlocked
        || !(facts.retryable || facts.should_fallback)
    {
        return None;
    }
    if facts.rejects_parameter || (is_request_shape(&facts.reason) && !facts.route_rejects_model) {
        if rung_spent {
            return Some(AuxErrorLabel::ModelIncompatible);
        }
        return if facts.rejects_parameter {
            None
        } else {
            structured
        };
    }
    if facts.route_rejects_model {
        return Some(AuxErrorLabel::ModelIncompatible);
    }
    if facts.should_fallback {
        Some(AuxErrorLabel::Other(
            facts.reason.as_str().replace('_', " "),
        ))
    } else {
        structured
    }
}

/// Port of `ladder_accepts` (`:107-109`).
pub fn ladder_accepts(facts: &AuxErrorPolicyFacts, rung_spent: bool) -> bool {
    facts.should_rotate_credential || fallback_label(facts, rung_spent).is_some()
}

/// Port of `stream_negotiation_reraises` (`:112-117`).
pub fn stream_negotiation_reraises(facts: &AuxErrorPolicyFacts) -> bool {
    is_provider_refusal(&facts.reason)
        || facts.reason == AuxFailoverReason::SslCertVerification
        || facts.status_code == Some(429)
        || benches_provider(facts)
        || facts.welcome_refusal
        || resend_cannot_help(facts)
}

/// The full eight-decision "verdict copy" over one injected failure.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AuxErrorPolicyVerdict {
    pub same_provider_retry: bool,
    pub auth_refresh: bool,
    pub same_key_retry: bool,
    pub resend_cannot_help: bool,
    pub benches_provider: bool,
    /// The exact Python `str | None` label; serialized as a JSON string/null.
    pub fallback_label: Option<AuxErrorLabel>,
    pub ladder_accepts: bool,
    pub stream_negotiation_reraises: bool,
}

/// Compute every policy decision for one injected failure.
pub fn policy_verdict(facts: &AuxErrorPolicyFacts, rung_spent: bool) -> AuxErrorPolicyVerdict {
    AuxErrorPolicyVerdict {
        same_provider_retry: same_provider_retry(facts),
        auth_refresh: auth_refresh(facts),
        same_key_retry: same_key_retry(facts),
        resend_cannot_help: resend_cannot_help(facts),
        benches_provider: benches_provider(facts),
        fallback_label: fallback_label(facts, rung_spent),
        ladder_accepts: ladder_accepts(facts, rung_spent),
        stream_negotiation_reraises: stream_negotiation_reraises(facts),
    }
}
