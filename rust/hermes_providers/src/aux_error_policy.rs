//! Pure auxiliary error-policy decisions, ported from `agent/auxiliary_error_policy.py`.
//!
//! Every impure fact is injected in [`AuxErrorFacts`]: the classified verdict's
//! fields, the `error_context` flags, and `Failure.rejects_parameter`. The
//! error-string -> `ClassifiedError` step belongs to `agent/error_classifier.py`
//! (already ported as [`crate::classifier`]) and the fixture generator drives it
//! before recording the fields here. No network, clock, env, filesystem,
//! credentials or LLM read here.
//!
//! The helpers keep their Python names. `classify_attempt` is deliberately NOT
//! ported: it is an impure adapter (late `httpx` import, reads client attributes,
//! calls `classify_api_error`) rather than a pure policy decision.
//!
//! Fixture parity lives in `tests/aux_error_policy_parity.rs`.

#![forbid(unsafe_code)]

use crate::classifier::FailoverReason;

const AUTH_ERROR: &str = "auth error";
const PAYMENT_ERROR: &str = "payment error";
const MODEL_INCOMPATIBLE: &str = "model incompatible with route";
const MODEL_NOT_FOUND: &str = "model not found";
const RATE_LIMIT: &str = "rate limit";
const CONNECTION_ERROR: &str = "connection error";
const REQUEST_TIMED_OUT: &str = "request timed out";
const STRUCTURED_PROVIDER_ERROR: &str = "structured provider error";
const INVALID_PROVIDER_RESPONSE: &str = "invalid provider response";
const PROVIDER_OVERLOADED: &str = "provider overloaded";
const SERVER_ERROR: &str = "server error";
const LONG_CONTEXT_TIER: &str = "long context tier";

/// The pure fields of `Failure` + its `ClassifiedError` verdict that the policy reads.
#[derive(Debug, Clone, PartialEq)]
pub struct AuxErrorFacts {
    pub reason: FailoverReason,
    /// `verdict.status_code` (checked by `stream_negotiation_reraises`).
    pub status_code: Option<i64>,
    pub retryable: bool,
    pub should_fallback: bool,
    pub should_rotate_credential: bool,
    /// `Failure.rejects_parameter`.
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

impl Default for AuxErrorFacts {
    fn default() -> Self {
        Self {
            reason: FailoverReason::Unknown,
            status_code: None,
            retryable: false,
            should_fallback: false,
            should_rotate_credential: false,
            rejects_parameter: false,
            interrupted: false,
            transport_connection: false,
            statusless_structured: false,
            hook_declines_fallback: false,
            route_rejects_model: false,
            quota_exhausted: false,
            welcome_refusal: false,
        }
    }
}

/// The real outcome vocabulary of the module: the labels `fallback_label`
/// returns and that logs / unhealthy marks / candidate quarantine TTLs key on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuxErrorVerdict {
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

impl AuxErrorVerdict {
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

/// `error_classifier.TRANSIENT_REASONS`.
fn is_transient(reason: FailoverReason) -> bool {
    matches!(
        reason,
        FailoverReason::Timeout | FailoverReason::Overloaded | FailoverReason::ServerError
    )
}

/// `error_classifier.POLICY_REFUSAL_REASONS`.
fn is_policy_refusal(reason: FailoverReason) -> bool {
    matches!(
        reason,
        FailoverReason::DataPolicyDenied
            | FailoverReason::ContentPolicyBlocked
            | FailoverReason::GuardrailBlocked
    )
}

/// `same_provider_retry`: a transient verdict that remains retryable.
pub fn same_provider_retry(facts: &AuxErrorFacts) -> bool {
    is_transient(facts.reason) && facts.retryable
}

/// `auth_refresh`: only a first-order auth failure rotates the credential.
pub fn auth_refresh(facts: &AuxErrorFacts) -> bool {
    facts.reason == FailoverReason::Auth && facts.should_rotate_credential
}

/// `same_key_retry`: a non-exhausted rate limit keeps the same key.
pub fn same_key_retry(facts: &AuxErrorFacts) -> bool {
    facts.reason == FailoverReason::RateLimit && facts.retryable && !facts.quota_exhausted
}

/// `resend_cannot_help`: a cancelled task or a policy refusal is unchanged by any strip.
pub fn resend_cannot_help(facts: &AuxErrorFacts) -> bool {
    is_policy_refusal(facts.reason) || facts.interrupted
}

/// `benches_provider`: billing or exhausted quota moves to another provider.
pub fn benches_provider(facts: &AuxErrorFacts) -> bool {
    facts.reason == FailoverReason::Billing || facts.quota_exhausted
}

/// The module's `_LABELS` table.
fn static_label(reason: FailoverReason) -> Option<AuxErrorVerdict> {
    match reason {
        FailoverReason::Auth | FailoverReason::AuthPermanent => Some(AuxErrorVerdict::AuthError),
        FailoverReason::Billing => Some(AuxErrorVerdict::PaymentError),
        FailoverReason::RateLimit | FailoverReason::UpstreamRateLimit => {
            Some(AuxErrorVerdict::RateLimit)
        }
        FailoverReason::ModelNotFound => Some(AuxErrorVerdict::ModelNotFound),
        FailoverReason::ModelEntitlement => Some(AuxErrorVerdict::ModelIncompatible),
        FailoverReason::IncompleteResponse => Some(AuxErrorVerdict::InvalidProviderResponse),
        FailoverReason::Overloaded => Some(AuxErrorVerdict::ProviderOverloaded),
        FailoverReason::ServerError => Some(AuxErrorVerdict::ServerError),
        FailoverReason::LongContextTier => Some(AuxErrorVerdict::LongContextTier),
        _ => None,
    }
}

/// The module's `_REQUEST_SHAPE` set.
fn is_request_shape(reason: FailoverReason) -> bool {
    matches!(
        reason,
        FailoverReason::FormatError
            | FailoverReason::RoleAlternation
            | FailoverReason::MultimodalToolContentUnsupported
            | FailoverReason::ReasoningMandatory
            | FailoverReason::LlamaCppGrammarPattern
            | FailoverReason::ImageTooLarge
            | FailoverReason::ImageCorrupt
            | FailoverReason::InvalidEncryptedContent
            | FailoverReason::ThinkingSignature
            | FailoverReason::ContextOverflow
            | FailoverReason::PayloadTooLarge
            | FailoverReason::OAuthLongContextBetaForbidden
    )
}

/// `fallback_label`: why another provider should take this request, or `None`
/// when the failure would follow it anywhere. `rung_spent` means a parameter
/// rung already changed the request and it still failed.
pub fn fallback_label(facts: &AuxErrorFacts, rung_spent: bool) -> Option<AuxErrorVerdict> {
    let structured = facts
        .statusless_structured
        .then_some(AuxErrorVerdict::StructuredProviderError);
    if facts.hook_declines_fallback {
        return None;
    }
    if benches_provider(facts) {
        return Some(AuxErrorVerdict::PaymentError);
    }
    if facts.reason == FailoverReason::Timeout {
        return Some(if facts.transport_connection {
            AuxErrorVerdict::ConnectionError
        } else {
            AuxErrorVerdict::RequestTimedOut
        });
    }
    if let Some(labelled) = static_label(facts.reason) {
        return Some(labelled);
    }
    // Terminal: every provider would get the same request (a safety refusal is of the content itself).
    if facts.reason == FailoverReason::ContentPolicyBlocked
        || !(facts.retryable || facts.should_fallback)
    {
        return None;
    }
    if facts.rejects_parameter || (is_request_shape(facts.reason) && !facts.route_rejects_model) {
        if rung_spent {
            return Some(AuxErrorVerdict::ModelIncompatible);
        }
        return if facts.rejects_parameter {
            None
        } else {
            structured
        };
    }
    if facts.route_rejects_model {
        return Some(AuxErrorVerdict::ModelIncompatible);
    }
    if facts.should_fallback {
        Some(AuxErrorVerdict::Other(
            facts.reason.as_str().replace('_', " "),
        ))
    } else {
        structured
    }
}

/// `ladder_accepts`: a later rung acts on this failure; else it re-raises.
pub fn ladder_accepts(facts: &AuxErrorFacts, rung_spent: bool) -> bool {
    facts.should_rotate_credential || fallback_label(facts, rung_spent).is_some()
}

/// `stream_negotiation_reraises`: a failed stream negotiation that is the
/// provider's answer (or a certificate no stream flag repairs) re-raises instead
/// of being re-sent non-streaming.
pub fn stream_negotiation_reraises(facts: &AuxErrorFacts) -> bool {
    let provider_refusal = is_transient(facts.reason)
        || matches!(
            facts.reason,
            FailoverReason::Auth
                | FailoverReason::AuthPermanent
                | FailoverReason::Billing
                | FailoverReason::RateLimit
                | FailoverReason::UpstreamRateLimit
        );
    provider_refusal
        || facts.reason == FailoverReason::SslCertVerification
        || facts.status_code == Some(429)
        || benches_provider(facts)
        || facts.welcome_refusal
        || resend_cannot_help(facts)
}

/// The "verdict copy" over one injected failure: every policy decision at once.
#[derive(Debug, Clone, PartialEq)]
pub struct AuxErrorDecision {
    pub same_provider_retry: bool,
    pub auth_refresh: bool,
    pub same_key_retry: bool,
    pub resend_cannot_help: bool,
    pub benches_provider: bool,
    pub fallback_label: Option<AuxErrorVerdict>,
    pub ladder_accepts: bool,
    pub stream_negotiation_reraises: bool,
}

/// Compute the full [`AuxErrorDecision`] for one injected failure.
pub fn policy_verdict(facts: &AuxErrorFacts, rung_spent: bool) -> AuxErrorDecision {
    AuxErrorDecision {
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
