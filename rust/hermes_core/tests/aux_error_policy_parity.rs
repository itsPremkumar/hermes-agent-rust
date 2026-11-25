//! Byte-exact replay of the recorded auxiliary error-policy fixtures
//! (`migration/fixtures/aux_error_policy.json`, written by
//! `gen_aux_error_policy_fixtures.py`). Every fact is injected: the classified
//! verdict fields, its `error_context` flags and `Failure.rejects_parameter`
//! come from the fixture, so no classifier, credential, env, clock, filesystem,
//! network or LLM is read. The fixture is shared with the
//! `hermes_providers::aux_error_policy` replay; this file exercises the
//! `hermes_core`-native facts/verdict port.

use std::fs;
use std::path::PathBuf;

use hermes_core::aux_error_policy::{
    AUTH_ERROR, AuxErrorLabel, AuxErrorPolicyFacts, AuxErrorPolicyVerdict, AuxFailoverReason,
    MODEL_INCOMPATIBLE, MODEL_NOT_FOUND, PAYMENT_ERROR, policy_verdict, resend_cannot_help,
    same_provider_retry, stream_negotiation_reraises,
};
use serde_json::{Value, json};

fn cases() -> Vec<Value> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/aux_error_policy.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "fixture missing at {}: {error}; regenerate with gen_aux_error_policy_fixtures.py",
            path.display()
        )
    });
    let cases: Vec<Value> = serde_json::from_str(&text).expect("fixture is an array of cases");
    assert!(
        (15..=25).contains(&cases.len()),
        "expected 15-25 recorded cases, got {}",
        cases.len()
    );
    cases
}

#[test]
fn aux_error_policy_matches_python() {
    for case in cases() {
        let name = case["name"].as_str().unwrap_or("case");
        let facts = AuxErrorPolicyFacts::from_value(&case["facts"]);
        let rung_spent = case["facts"]["rung_spent"].as_bool().unwrap_or(false);
        let got: AuxErrorPolicyVerdict = policy_verdict(&facts, rung_spent);
        assert_eq!(
            serde_json::to_value(got).expect("verdict serializes"),
            case["expected"],
            "case={name}"
        );
    }
}

#[test]
fn aux_error_policy_labels_serialize_as_python_strings() {
    // `fallback_label` is consumed by logs / unhealthy marks / quarantine TTLs
    // as the exact Python string, not a Rust variant name.
    for (label, text) in [
        (AuxErrorLabel::AuthError, AUTH_ERROR),
        (AuxErrorLabel::PaymentError, PAYMENT_ERROR),
        (AuxErrorLabel::ModelNotFound, MODEL_NOT_FOUND),
        (AuxErrorLabel::ModelIncompatible, MODEL_INCOMPATIBLE),
        (AuxErrorLabel::RateLimit, "rate limit"),
        (AuxErrorLabel::ConnectionError, "connection error"),
        (AuxErrorLabel::RequestTimedOut, "request timed out"),
        (
            AuxErrorLabel::StructuredProviderError,
            "structured provider error",
        ),
        (
            AuxErrorLabel::InvalidProviderResponse,
            "invalid provider response",
        ),
        (AuxErrorLabel::ProviderOverloaded, "provider overloaded"),
        (AuxErrorLabel::ServerError, "server error"),
        (AuxErrorLabel::LongContextTier, "long context tier"),
        (
            AuxErrorLabel::Other("upstream blocked".to_string()),
            "upstream blocked",
        ),
    ] {
        assert_eq!(
            serde_json::to_value(&label).expect("serialize"),
            json!(text)
        );
        assert_eq!(label.as_str(), text);
        assert_eq!(AuxErrorLabel::from_label(text), label);
    }
    // `None` stays JSON null, as Python's `Optional[str]`.
    let facts = AuxErrorPolicyFacts::from_value(&json!({"reason": "unknown"}));
    assert_eq!(
        serde_json::to_value(policy_verdict(&facts, false).fallback_label).expect("serialize"),
        Value::Null
    );
}

#[test]
fn aux_error_policy_from_value_uses_python_defaults() {
    let facts = AuxErrorPolicyFacts::from_value(&json!({}));
    // ClassifiedError defaults: reason is the classifier fallback, retryable
    // is True, the two recovery hints and status are unset. Failure's
    // rejects_parameter defaults to False; absent context flags are falsy.
    assert_eq!(facts.reason, AuxFailoverReason::Unknown);
    assert_eq!(facts.status_code, None);
    assert!(facts.retryable);
    assert!(!facts.should_fallback);
    assert!(!facts.should_rotate_credential);
    assert!(!facts.rejects_parameter);
    assert!(!facts.interrupted);
    assert!(!facts.transport_connection);
    assert!(!facts.statusless_structured);
    assert!(!facts.hook_declines_fallback);
    assert!(!facts.route_rejects_model);
    assert!(!facts.quota_exhausted);
    assert!(!facts.welcome_refusal);

    let explicit = AuxErrorPolicyFacts::from_value(&json!({
        "reason": "rate_limit",
        "status_code": 429,
        "retryable": false,
        "should_fallback": true,
        "should_rotate_credential": true,
        "rejects_parameter": true,
        "quota_exhausted": true,
        "welcome_refusal": true,
    }));
    assert_eq!(explicit.reason, AuxFailoverReason::RateLimit);
    assert_eq!(explicit.status_code, Some(429));
    assert!(!explicit.retryable);
    assert!(explicit.should_fallback);
    assert!(explicit.should_rotate_credential);
    assert!(explicit.rejects_parameter);
    assert!(explicit.quota_exhausted);
    assert!(explicit.welcome_refusal);
    // Quota exhaustion benchs the provider and re-raises a stream negotiation.
    assert!(stream_negotiation_reraises(&explicit));
}

#[test]
fn aux_error_policy_reason_codes_round_trip_sorted() {
    // Every real `FailoverReason` value, normalized to sorted order so the
    // set-derived tables cannot depend on iteration order.
    let mut codes = [
        "auth",
        "auth_permanent",
        "billing",
        "rate_limit",
        "upstream_rate_limit",
        "upstream_blocked",
        "overloaded",
        "server_error",
        "timeout",
        "ssl_cert_verification",
        "context_overflow",
        "payload_too_large",
        "image_too_large",
        "image_corrupt",
        "model_not_found",
        "provider_policy_blocked",
        "data_policy_denied",
        "content_policy_blocked",
        "guardrail_blocked",
        "model_entitlement",
        "incomplete_response",
        "format_error",
        "role_alternation",
        "invalid_encrypted_content",
        "multimodal_tool_content_unsupported",
        "reasoning_mandatory",
        "thinking_signature",
        "long_context_tier",
        "oauth_long_context_beta_forbidden",
        "llama_cpp_grammar_pattern",
        "unknown",
    ];
    codes.sort_unstable();
    for code in codes {
        let reason = AuxFailoverReason::from_reason(code);
        assert_eq!(reason.as_str(), code, "round-trip {code}");
        let facts = AuxErrorPolicyFacts::from_value(&json!({"reason": code}));
        assert_eq!(facts.reason.as_str(), code, "injected {code}");
    }
    // A future reason is preserved verbatim for the dynamic label branch.
    assert_eq!(
        AuxFailoverReason::from_reason("future_reason").as_str(),
        "future_reason"
    );
}

#[test]
fn aux_error_policy_transient_and_refusal_sets_match_python() {
    for code in ["timeout", "overloaded", "server_error"] {
        let facts = AuxErrorPolicyFacts::from_value(&json!({"reason": code, "retryable": true}));
        assert!(same_provider_retry(&facts), "transient {code}");
        assert!(
            stream_negotiation_reraises(&facts),
            "provider refusal {code}"
        );
    }
    for code in [
        "data_policy_denied",
        "content_policy_blocked",
        "guardrail_blocked",
    ] {
        let facts = AuxErrorPolicyFacts::from_value(&json!({"reason": code}));
        assert!(resend_cannot_help(&facts), "policy refusal {code}");
    }
    for code in [
        "auth",
        "auth_permanent",
        "billing",
        "rate_limit",
        "upstream_rate_limit",
    ] {
        let facts = AuxErrorPolicyFacts::from_value(&json!({"reason": code}));
        assert!(
            stream_negotiation_reraises(&facts),
            "provider refusal {code}"
        );
    }
}
