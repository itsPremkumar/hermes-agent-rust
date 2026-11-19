//! API-error classification for failover/retry decisions, ported from
//! `agent/error_classifier.py`.
//!
//! The staged Python classifier is broad; this Rust slice covers the status,
//! message-pattern and structured-code cases recorded in
//! `migration/fixtures/error_classifier.json` and is verified byte-for-byte
//! against them. Coverage beyond those fixtures is tracked in the §17.5 ledger.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailoverReason {
    Auth,
    /// Auth failed after refresh (Nous welcome-tier cross-route guard) — abort.
    AuthPermanent,
    Billing,
    RateLimit,
    /// An aggregator's upstream model 429: the key is healthy, fall back.
    UpstreamRateLimit,
    ModelNotFound,
    ServerError,
    Overloaded,
    FormatError,
    Timeout,
    ContextOverflow,
    PayloadTooLarge,
    RoleAlternation,
    ThinkingSignature,
    SslCertVerification,
    ContentPolicyBlocked,
    GuardrailBlocked,
    ModelEntitlement,
    /// Aggregator account data/privacy policy excluded the only endpoint.
    ProviderPolicyBlocked,
    /// Context holds a connector result needing a no-training model; none serves it.
    DataPolicyDenied,
    ImageTooLarge,
    ImageCorrupt,
    InvalidEncryptedContent,
    /// Provider rejected list-type content in a tool message — downgrade to text.
    MultimodalToolContentUnsupported,
    ReasoningMandatory,
    UpstreamBlocked,
    /// Codex/Responses turn emitted reasoning only after replay + nudge — hand off.
    IncompleteResponse,
    /// Anthropic "extra usage" tier gate on a long-context request.
    LongContextTier,
    /// Anthropic OAuth rejects the 1M beta header — disable it and retry.
    OAuthLongContextBetaForbidden,
    /// llama.cpp grammar rejects a regex `pattern`/`format` in tool schemas.
    LlamaCppGrammarPattern,
    Unknown,
}

impl FailoverReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auth => "auth",
            Self::AuthPermanent => "auth_permanent",
            Self::Billing => "billing",
            Self::RateLimit => "rate_limit",
            Self::UpstreamRateLimit => "upstream_rate_limit",
            Self::ModelNotFound => "model_not_found",
            Self::ServerError => "server_error",
            Self::Overloaded => "overloaded",
            Self::FormatError => "format_error",
            Self::Timeout => "timeout",
            Self::ContextOverflow => "context_overflow",
            Self::PayloadTooLarge => "payload_too_large",
            Self::RoleAlternation => "role_alternation",
            Self::ThinkingSignature => "thinking_signature",
            Self::SslCertVerification => "ssl_cert_verification",
            Self::ContentPolicyBlocked => "content_policy_blocked",
            Self::GuardrailBlocked => "guardrail_blocked",
            Self::ModelEntitlement => "model_entitlement",
            Self::ProviderPolicyBlocked => "provider_policy_blocked",
            Self::DataPolicyDenied => "data_policy_denied",
            Self::ImageTooLarge => "image_too_large",
            Self::ImageCorrupt => "image_corrupt",
            Self::InvalidEncryptedContent => "invalid_encrypted_content",
            Self::MultimodalToolContentUnsupported => "multimodal_tool_content_unsupported",
            Self::ReasoningMandatory => "reasoning_mandatory",
            Self::UpstreamBlocked => "upstream_blocked",
            Self::IncompleteResponse => "incomplete_response",
            Self::LongContextTier => "long_context_tier",
            Self::OAuthLongContextBetaForbidden => "oauth_long_context_beta_forbidden",
            Self::LlamaCppGrammarPattern => "llama_cpp_grammar_pattern",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassifiedError {
    pub reason: FailoverReason,
    pub status_code: Option<i64>,
    pub message: String,
    pub retryable: bool,
    pub should_compress: bool,
    pub should_rotate_credential: bool,
    pub should_fallback: bool,
}

/// Facts the Python classifier derives from Ctx, plugin hooks or exception classes.
/// They are injected by the caller (see the fixture generator) so this module stays pure:
/// no env reads, no URL parsing beyond what is handed in, no Python calls.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct CtxFlags {
    /// `is_anonymous_request(provider, api_key)` — gates the Nous welcome-tier rules.
    pub anonymous: bool,
    /// `route_is_welcome_host(base_url)` — the free tier's endpoint.
    pub welcome_host: bool,
    /// `_is_openrouter_upstream_error(body, provider)` — an upstream 429 wrapper.
    pub openrouter_upstream: bool,
}

#[derive(Debug, Default, Clone)]
pub struct ErrorInput<'a> {
    pub status_code: Option<i64>,
    /// `str(error)` from the SDK exception.
    pub message: &'a str,
    /// `error.message` from a structured body, when present.
    pub body_message: Option<&'a str>,
    /// `error.code` from a structured body, when present.
    pub body_code: Option<&'a str>,
    /// Numeric status carried inside a structured body (HTTP-200 SSE errors).
    pub body_status_code: Option<i64>,
    pub provider: &'a str,
    pub model: &'a str,
}

/// `ErrorInput` plus the Ctx/plugin/exception facts the Python classifier reads.
/// Kept as a sibling type because `transport.rs` constructs `ErrorInput` directly;
/// the plain-path entry point stays source-compatible with that caller.
#[derive(Debug, Default, Clone)]
pub struct ErrorInputWithCtx<'a> {
    pub status_code: Option<i64>,
    pub message: &'a str,
    pub body_message: Option<&'a str>,
    pub body_code: Option<&'a str>,
    pub body_status_code: Option<i64>,
    pub provider: &'a str,
    pub model: &'a str,
    /// Route the call went to; used for the welcome-tier and off-route-host rules.
    pub base_url: &'a str,
    /// `type(error).__name__` from the SDK exception.
    pub error_class: &'a str,
    /// Host Python would append to an auth message, or "" for an owned/empty route.
    pub off_route_host: &'a str,
    /// `welcome_route_refusal(status, msg, base_url)`: "" when no cross-route refusal.
    pub welcome_route_kind: &'a str,
    /// Ctx/plugin/exception facts that cannot be read from message + status alone.
    pub ctx_flags: CtxFlags,
}

fn verdict(
    reason: FailoverReason,
    retryable: bool,
    compress: bool,
    rotate: bool,
    fallback: bool,
) -> (FailoverReason, bool, bool, bool, bool) {
    (reason, retryable, compress, rotate, fallback)
}

fn has_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}

const BILLING_MARKERS: [&str; 10] = [
    "insufficient credits",
    "insufficient_quota",
    "insufficient balance",
    "credit balance",
    "payment required",
    "exceeded your current quota",
    "budget limit",
    "free tier",
    "model_not_supported_on_free_tier",
    "out of extra usage",
];

const CONTENT_POLICY_PATTERNS: [&str; 13] = [
    "flagged for possible cybersecurity risk",
    "trusted access for cyber",
    "violates our usage policies",
    "violates openai's usage policies",
    "your request was flagged by",
    "prompt was flagged by our safety",
    "responses cannot be generated due to safety",
    "content_filter",
    "responsibleaipolicyviolation",
    "new_sensitive",
    "content exists risk",
    "data may contain inappropriate content",
    "data_inspection_failed",
];
const IMAGE_TOO_LARGE_PATTERNS: [&str; 12] = [
    "image exceeds",
    "image too large",
    "image_too_large",
    "image size exceeds",
    "image dimensions exceed",
    "dimensions exceed max allowed size",
    "max allowed size: 8000",
    "media exceeds",
    "media too large",
    "patches after processing",
    "make sure your payload is below",
    "streamreadconstraints.getmaxstringlength",
];
const IMAGE_CORRUPT_PATTERNS: [&str; 4] = [
    "invalid png image",
    "invalid jpeg image",
    "base64 string of provided image cannot be decoded",
    "downloaded response does not contain a valid jpg, png, webp, or ico image",
];

// 400/422 rejections of list-type `content` in tool messages (Xiaomi MiMo et al).
const MULTIMODAL_TOOL_CONTENT_PATTERNS: [&str; 10] = [
    "text is not set",
    "tool message content must be a string",
    "tool content must be a string",
    "tool message must be a string",
    "expected string, got list",
    "expected string, got array",
    "tool_call.content must be string",
    "tool.content.str",
    "input should be a valid string",
    "chatcompletionrequesttoolmessagecontent",
];

// An account policy excluded every endpoint (OpenRouter), or a proxy relayed an upstream ban.
const PROVIDER_POLICY_BLOCKED_PATTERNS: [&str; 4] = [
    "no endpoints available matching your guardrail",
    "no endpoints available matching your data policy",
    "no endpoints found matching your data policy",
    "blocked for a previous policy violation",
];

/// llama.cpp / strict OpenAI-compatible validators reject regex tool-schema fields.
fn is_llama_grammar_rejection(msg: &str) -> bool {
    msg.contains("error parsing grammar")
        || msg.contains("json-schema-to-grammar")
        || (msg.contains("unable to generate parser") && msg.contains("template"))
        || (msg.contains("invalid json schema")
            && msg.contains("regex lookaround")
            && msg.contains("not supported"))
}

/// Verdicts that need a Ctx/plugin/hook/exception fact injected by the caller.
/// Kept separate from the pure pattern chain so the stage order matches Python's
/// `_provider_special_cases` → `_by_status` → `_moa_special_cases`.
fn injected_verdict(
    input: &ErrorInputWithCtx<'_>,
    msg: &str,
    status: Option<i64>,
) -> Option<(FailoverReason, bool, bool, bool, bool)> {
    // data_policy_denied is the very first `_provider_special_cases` check.
    if input
        .body_code
        .is_some_and(|code| code.eq_ignore_ascii_case("data_policy_denied"))
    {
        return Some(verdict(
            FailoverReason::DataPolicyDenied,
            false,
            false,
            false,
            false,
        ));
    }
    // Nous welcome-tier cross-route guards (`_nous_welcome_tier`), anonymous only.
    if input.ctx_flags.anonymous {
        if status == Some(402) && input.ctx_flags.welcome_host {
            return Some(verdict(
                FailoverReason::AuthPermanent,
                false,
                false,
                false,
                true,
            ));
        }
        if status == Some(403) && !input.welcome_route_kind.is_empty() {
            return Some(verdict(
                FailoverReason::AuthPermanent,
                false,
                false,
                false,
                true,
            ));
        }
    }
    // A 404/400/status-less account-policy block, before model_not_found/billing.
    if matches!(status, None | Some(400) | Some(404))
        && has_any(msg, &PROVIDER_POLICY_BLOCKED_PATTERNS)
    {
        return Some(verdict(
            FailoverReason::ProviderPolicyBlocked,
            false,
            false,
            false,
            true,
        ));
    }
    match status {
        // Anthropic long-context tier gate (429 "extra usage" + "long context").
        Some(429) if msg.contains("extra usage") && msg.contains("long context") => Some(verdict(
            FailoverReason::LongContextTier,
            true,
            true,
            false,
            false,
        )),
        // Anthropic OAuth rejects the 1M beta header.
        Some(400) if msg.contains("long context beta") && msg.contains("not yet available") => {
            Some(verdict(
                FailoverReason::OAuthLongContextBetaForbidden,
                true,
                false,
                false,
                false,
            ))
        }
        Some(400) if is_llama_grammar_rejection(msg) && !msg.contains("no user query found") => {
            Some(verdict(
                FailoverReason::LlamaCppGrammarPattern,
                true,
                false,
                false,
                false,
            ))
        }
        // `_moa_special_cases` runs after `_by_status`, so a status-less
        // InvalidProviderResponseError is the only reachable path.
        None if input.error_class == "InvalidProviderResponseError" => Some(verdict(
            FailoverReason::IncompleteResponse,
            false,
            false,
            false,
            true,
        )),
        _ => None,
    }
}

/// Classify one failed call with the full set of injected Ctx facts. Pure: no env
/// reads, no Python calls — every I/O-derived fact is passed in by the caller.
pub fn classify_api_error_with_ctx(input: &ErrorInputWithCtx<'_>) -> ClassifiedError {
    let msg = input.message.to_lowercase();
    let body_msg = input.body_message.unwrap_or("").to_lowercase();
    let combined = format!("{msg} {body_msg}");

    // Transport-class verdicts (status-less or body-carried).
    let status = input.status_code.or(input.body_status_code);
    let (reason, retryable, compress, rotate, fallback) = if let Some(injected) =
        injected_verdict(input, &msg, status)
    {
        injected
    } else if has_any(
        &combined,
        &[
            "certificate verify failed",
            "cert verify failed",
            "ssl cert",
        ],
    ) {
        verdict(
            FailoverReason::SslCertVerification,
            false,
            false,
            false,
            true,
        )
    } else if has_any(&combined, &CONTENT_POLICY_PATTERNS) {
        verdict(
            FailoverReason::ContentPolicyBlocked,
            false,
            false,
            false,
            true,
        )
    } else if has_any(&combined, &["prompt injection patterns detected"]) {
        verdict(FailoverReason::GuardrailBlocked, false, false, false, true)
    } else if combined.contains("model is not supported when using codex with a chatgpt account") {
        verdict(FailoverReason::ModelEntitlement, false, false, true, true)
    } else if matches!(status, None | Some(400) | Some(422))
        && has_any(&combined, &MULTIMODAL_TOOL_CONTENT_PATTERNS)
    {
        verdict(
            FailoverReason::MultimodalToolContentUnsupported,
            true,
            false,
            false,
            false,
        )
    } else if has_any(&combined, &IMAGE_TOO_LARGE_PATTERNS) {
        verdict(FailoverReason::ImageTooLarge, true, false, false, false)
    } else if has_any(&combined, &IMAGE_CORRUPT_PATTERNS) {
        verdict(FailoverReason::ImageCorrupt, true, false, false, false)
    } else if combined.contains("invalid_encrypted_content") {
        verdict(
            FailoverReason::InvalidEncryptedContent,
            true,
            false,
            false,
            false,
        )
    } else if combined.contains("reasoning is mandatory") {
        verdict(
            FailoverReason::ReasoningMandatory,
            true,
            false,
            false,
            false,
        )
    } else if has_any(&combined, &["request blocked by waf"]) {
        verdict(FailoverReason::UpstreamBlocked, false, false, false, true)
    } else if status.is_none() {
        if has_any(
            &combined,
            &[
                "timed out",
                "timeout",
                "connection reset",
                "connection closed",
                "read timed out",
            ],
        ) {
            verdict(FailoverReason::Timeout, true, false, false, false)
        } else {
            verdict(FailoverReason::Unknown, true, false, false, false)
        }
    } else {
        match status.unwrap_or(0) {
            401 => verdict(FailoverReason::Auth, false, false, true, true),
            402 => {
                if input.body_code == Some("usage_window_and_credits_exhausted")
                    && input.provider == "nous"
                {
                    verdict(FailoverReason::Billing, false, false, true, false)
                } else {
                    verdict(FailoverReason::Billing, false, false, true, true)
                }
            }
            403 => {
                if has_any(&combined, &BILLING_MARKERS) {
                    verdict(FailoverReason::Billing, false, false, true, true)
                } else {
                    verdict(FailoverReason::Auth, false, false, false, true)
                }
            }
            404 => verdict(FailoverReason::ModelNotFound, false, false, false, true),
            413 => verdict(FailoverReason::PayloadTooLarge, true, true, false, false),
            500 | 502 => verdict(FailoverReason::ServerError, true, false, false, false),
            503 | 529 => verdict(FailoverReason::Overloaded, true, false, false, false),
            429 => {
                if input.ctx_flags.openrouter_upstream {
                    // Aggregator's upstream 429: the key is healthy, fall back.
                    verdict(FailoverReason::UpstreamRateLimit, true, false, false, true)
                } else if has_any(
                    &combined,
                    &[
                        "insufficient credits",
                        "exceeded your current quota",
                        "quota exceeded",
                    ],
                ) {
                    verdict(FailoverReason::Billing, false, false, true, true)
                } else {
                    verdict(FailoverReason::RateLimit, true, false, true, true)
                }
            }
            400 => {
                if has_any(&combined, &BILLING_MARKERS) {
                    verdict(FailoverReason::Billing, false, false, true, true)
                } else if has_any(
                    &combined,
                    &["context length", "context window", "too many tokens"],
                ) {
                    verdict(FailoverReason::ContextOverflow, true, true, false, false)
                } else if has_any(&combined, &["roles must alternate", "must alternate"]) {
                    verdict(FailoverReason::RoleAlternation, false, false, false, true)
                } else if input.provider == "anthropic"
                    && has_any(
                        &combined,
                        &["thinking block signature", "thinking signature"],
                    )
                {
                    verdict(FailoverReason::ThinkingSignature, true, false, false, false)
                } else {
                    verdict(FailoverReason::FormatError, false, false, false, true)
                }
            }
            _ => verdict(FailoverReason::Unknown, true, false, false, false),
        }
    };

    let mut message = input.body_message.unwrap_or(input.message).to_string();
    // Python names the contacted host on an auth verdict from a non-owned route.
    if matches!(reason, FailoverReason::Auth | FailoverReason::AuthPermanent)
        && !input.off_route_host.is_empty()
    {
        message.push_str(" (endpoint: ");
        message.push_str(input.off_route_host);
        message.push(')');
    }

    ClassifiedError {
        reason,
        status_code: status,
        message,
        retryable,
        should_compress: compress,
        should_rotate_credential: rotate,
        should_fallback: fallback,
    }
}

/// Lightweight entry point for callers that only have message/status/body facts.
pub fn classify_api_error(input: &ErrorInput<'_>) -> ClassifiedError {
    classify_api_error_with_ctx(&ErrorInputWithCtx {
        status_code: input.status_code,
        message: input.message,
        body_message: input.body_message,
        body_code: input.body_code,
        body_status_code: input.body_status_code,
        provider: input.provider,
        model: input.model,
        ..ErrorInputWithCtx::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_401_rotates() {
        let c = classify_api_error(&ErrorInput {
            status_code: Some(401),
            message: "bad key",
            ..ErrorInput::default()
        });
        assert_eq!(c.reason, FailoverReason::Auth);
        assert!(c.should_rotate_credential);
        assert!(!c.retryable);
    }

    #[test]
    fn statusless_timeout_is_retryable() {
        let c = classify_api_error(&ErrorInput {
            message: "Read timed out",
            ..ErrorInput::default()
        });
        assert_eq!(c.reason, FailoverReason::Timeout);
        assert!(c.retryable);
    }

    #[test]
    fn context_overflow_compresses() {
        let c = classify_api_error(&ErrorInput {
            status_code: Some(400),
            message: "maximum context length exceeded",
            ..ErrorInput::default()
        });
        assert_eq!(c.reason, FailoverReason::ContextOverflow);
        assert!(c.should_compress);
    }

    #[test]
    fn injected_reasons_round_trip_their_names() {
        let names = [
            (FailoverReason::AuthPermanent, "auth_permanent"),
            (FailoverReason::UpstreamRateLimit, "upstream_rate_limit"),
            (FailoverReason::LongContextTier, "long_context_tier"),
            (
                FailoverReason::OAuthLongContextBetaForbidden,
                "oauth_long_context_beta_forbidden",
            ),
            (
                FailoverReason::LlamaCppGrammarPattern,
                "llama_cpp_grammar_pattern",
            ),
            (
                FailoverReason::MultimodalToolContentUnsupported,
                "multimodal_tool_content_unsupported",
            ),
            (FailoverReason::IncompleteResponse, "incomplete_response"),
            (
                FailoverReason::ProviderPolicyBlocked,
                "provider_policy_blocked",
            ),
            (FailoverReason::DataPolicyDenied, "data_policy_denied"),
        ];
        for (reason, name) in names {
            assert_eq!(reason.as_str(), name);
        }
    }

    #[test]
    fn injected_special_cases_classify() {
        let cases: [(&str, ErrorInputWithCtx<'_>, FailoverReason); 9] = [
            (
                "welcome 403",
                ErrorInputWithCtx {
                    status_code: Some(403),
                    message: "Forbidden",
                    welcome_route_kind: "tier_disabled",
                    off_route_host: "welcome-api.nousresearch.com",
                    ctx_flags: CtxFlags {
                        anonymous: true,
                        welcome_host: true,
                        ..CtxFlags::default()
                    },
                    ..ErrorInputWithCtx::default()
                },
                FailoverReason::AuthPermanent,
            ),
            (
                "upstream wrapper",
                ErrorInputWithCtx {
                    status_code: Some(429),
                    message: "Provider returned error",
                    ctx_flags: CtxFlags {
                        openrouter_upstream: true,
                        ..CtxFlags::default()
                    },
                    ..ErrorInputWithCtx::default()
                },
                FailoverReason::UpstreamRateLimit,
            ),
            (
                "long context tier",
                ErrorInputWithCtx {
                    status_code: Some(429),
                    message: "extra usage required for long context",
                    ..ErrorInputWithCtx::default()
                },
                FailoverReason::LongContextTier,
            ),
            (
                "oauth beta",
                ErrorInputWithCtx {
                    status_code: Some(400),
                    message: "Long context beta is not yet available",
                    ..ErrorInputWithCtx::default()
                },
                FailoverReason::OAuthLongContextBetaForbidden,
            ),
            (
                "grammar",
                ErrorInputWithCtx {
                    status_code: Some(400),
                    message: "error parsing grammar",
                    ..ErrorInputWithCtx::default()
                },
                FailoverReason::LlamaCppGrammarPattern,
            ),
            (
                "multimodal tool",
                ErrorInputWithCtx {
                    status_code: Some(400),
                    message: "Tool message content must be a string",
                    ..ErrorInputWithCtx::default()
                },
                FailoverReason::MultimodalToolContentUnsupported,
            ),
            (
                "incomplete response",
                ErrorInputWithCtx {
                    message: "No usable choices in response",
                    error_class: "InvalidProviderResponseError",
                    ..ErrorInputWithCtx::default()
                },
                FailoverReason::IncompleteResponse,
            ),
            (
                "policy block",
                ErrorInputWithCtx {
                    message: "blocked for a previous policy violation",
                    ..ErrorInputWithCtx::default()
                },
                FailoverReason::ProviderPolicyBlocked,
            ),
            (
                "data policy",
                ErrorInputWithCtx {
                    status_code: Some(400),
                    message: "API error",
                    body_code: Some("data_policy_denied"),
                    ..ErrorInputWithCtx::default()
                },
                FailoverReason::DataPolicyDenied,
            ),
        ];
        for (label, input, expected) in cases {
            let got = classify_api_error_with_ctx(&input);
            assert_eq!(got.reason, expected, "{label}");
        }
    }
}
