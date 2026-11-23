//! Byte-equal replay of the recorded auxiliary error-policy fixtures
//! (`migration/fixtures/aux_error_policy.json`, written by
//! `gen_aux_error_policy_fixtures.py`). Every fact is injected: no network,
//! clock, env, filesystem, credentials or LLM is touched.

use std::fs;
use std::path::PathBuf;

use hermes_providers::{
    AuxErrorDecision, AuxErrorFacts, AuxErrorVerdict, failover_reason_from_str, policy_verdict,
};
use serde_json::{Value, json};

fn fixtures() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/aux_error_policy.json");
    let text = fs::read_to_string(path)
        .expect("fixture exists; regenerate with gen_aux_error_policy_fixtures.py");
    serde_json::from_str(&text).expect("JSON")
}

fn facts(value: &Value) -> AuxErrorFacts {
    let reason = failover_reason_from_str(value["reason"].as_str().expect("reason"))
        .expect("known failover reason");
    let status_code = if value["status_code"].is_null() {
        None
    } else {
        Some(value["status_code"].as_i64().expect("i64"))
    };
    AuxErrorFacts {
        reason,
        status_code,
        retryable: value["retryable"].as_bool().expect("bool"),
        should_fallback: value["should_fallback"].as_bool().expect("bool"),
        should_rotate_credential: value["should_rotate_credential"].as_bool().expect("bool"),
        rejects_parameter: value["rejects_parameter"].as_bool().expect("bool"),
        interrupted: value["interrupted"].as_bool().expect("bool"),
        transport_connection: value["transport_connection"].as_bool().expect("bool"),
        statusless_structured: value["statusless_structured"].as_bool().expect("bool"),
        hook_declines_fallback: value["hook_declines_fallback"].as_bool().expect("bool"),
        route_rejects_model: value["route_rejects_model"].as_bool().expect("bool"),
        quota_exhausted: value["quota_exhausted"].as_bool().expect("bool"),
        welcome_refusal: value["welcome_refusal"].as_bool().expect("bool"),
    }
}

fn decision_json(decision: &AuxErrorDecision) -> Value {
    json!({
        "same_provider_retry": decision.same_provider_retry,
        "auth_refresh": decision.auth_refresh,
        "same_key_retry": decision.same_key_retry,
        "resend_cannot_help": decision.resend_cannot_help,
        "benches_provider": decision.benches_provider,
        "fallback_label": decision.fallback_label.as_ref().map(|label| label.as_str()),
        "ladder_accepts": decision.ladder_accepts,
        "stream_negotiation_reraises": decision.stream_negotiation_reraises,
    })
}

#[test]
fn aux_error_policy_parity() {
    for case in fixtures().as_array().expect("array") {
        let facts = facts(&case["facts"]);
        let rung_spent = case["facts"]["rung_spent"].as_bool().expect("bool");
        let got = policy_verdict(&facts, rung_spent);
        assert_eq!(decision_json(&got), case["expected"], "case={case}");
    }
}

#[test]
fn verdict_label_round_trip() {
    // `from_label` is the inverse the recorded fixtures rely on: every emitted
    // label must parse back to an equal verdict, including dynamic ones.
    for verdict in [
        AuxErrorVerdict::AuthError,
        AuxErrorVerdict::PaymentError,
        AuxErrorVerdict::ModelNotFound,
        AuxErrorVerdict::ModelIncompatible,
        AuxErrorVerdict::RateLimit,
        AuxErrorVerdict::ConnectionError,
        AuxErrorVerdict::RequestTimedOut,
        AuxErrorVerdict::StructuredProviderError,
        AuxErrorVerdict::InvalidProviderResponse,
        AuxErrorVerdict::ProviderOverloaded,
        AuxErrorVerdict::ServerError,
        AuxErrorVerdict::LongContextTier,
        AuxErrorVerdict::Other("upstream blocked".to_string()),
    ] {
        assert_eq!(AuxErrorVerdict::from_label(verdict.as_str()), verdict);
    }
}
