//! Byte-exact replay of the recorded auxiliary call-outcome fixtures
//! (`migration/fixtures/aux_call_outcome.json`, written by
//! `gen_aux_call_outcome_fixtures.py`). Every dependency is injected: the
//! classifier reason and the exception's Python class shape come from the
//! fixture, so no network, clock, env, filesystem, config or credential is read.

use std::fs;
use std::path::PathBuf;

use hermes_core::aux_call_outcome::{
    CallOutcomeFacts, CallOutcomeVerdict, PROVIDER_ERROR_ATTR, embedded_provider_error,
    error_class, is_cancellation, outcome_for,
};
use serde_json::{Value, json};

fn cases() -> Vec<Value> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/aux_call_outcome.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "fixture missing at {}: {error}; regenerate with gen_aux_call_outcome_fixtures.py",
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
fn aux_call_outcome_matches_python() {
    for case in cases() {
        let name = case["name"].as_str().unwrap_or("case");
        let facts = CallOutcomeFacts::from_value(&case["facts"]).expect("injected facts");
        let expected = &case["expected"];

        // 1. embedded_provider_error: dict errors verbatim, attribute errors reduced.
        let embedded = embedded_provider_error(&facts.response, facts.error_is_dict);
        match &expected["embedded"] {
            Value::Null => assert!(embedded.is_none(), "case={name} embedded"),
            want => assert_eq!(embedded.as_ref(), Some(want), "case={name} embedded"),
        }

        if facts.has_error {
            // 2. `is_cancellation` / `error_class` over the injected exception shape.
            assert_eq!(
                is_cancellation(&facts),
                expected["is_cancellation"].as_bool().expect("bool"),
                "case={name} is_cancellation"
            );
            assert_eq!(
                error_class(&facts),
                expected["error_class"].as_str().expect("string"),
                "case={name} error_class"
            );
        } else {
            assert!(
                expected["is_cancellation"].is_null() && expected["error_class"].is_null(),
                "case={name} no-error expected values"
            );
        }

        // 3. relay_llm._finish_logical's (outcome, error_class) composition.
        let result = outcome_for(&facts);
        assert_eq!(
            result.outcome.as_str(),
            expected["final_outcome"].as_str().expect("final outcome"),
            "case={name} final_outcome"
        );
        match &expected["final_error_class"] {
            Value::Null => assert!(result.error_class.is_none(), "case={name} final class"),
            want => assert_eq!(
                result.error_class.as_deref(),
                want.as_str(),
                "case={name} final class"
            ),
        }
    }
}

#[test]
fn aux_call_outcome_verdict_serializes_to_python_outcome() {
    // The verdict is recorded into a JSON log row; its serde wire name must be
    // the exact lowercase Python string, not the Rust variant name.
    for (verdict, text) in [
        (CallOutcomeVerdict::Success, "success"),
        (CallOutcomeVerdict::Failed, "failed"),
        (CallOutcomeVerdict::Cancelled, "cancelled"),
    ] {
        assert_eq!(
            serde_json::to_value(verdict).expect("serialize"),
            json!(text)
        );
        assert_eq!(verdict.as_str(), text);
        assert_eq!(CallOutcomeVerdict::from_outcome(text), Some(verdict));
    }
    assert_eq!(CallOutcomeVerdict::from_outcome("other"), None);
    assert_eq!(PROVIDER_ERROR_ATTR, "provider_error");
}

#[test]
fn aux_call_outcome_from_value_uses_python_defaults() {
    let missing = CallOutcomeFacts::from_value(&Value::Null);
    assert!(missing.is_none());

    let facts = CallOutcomeFacts::from_value(&json!({})).expect("empty fact bundle");
    assert_eq!(facts.response, Value::Null);
    assert!(!facts.error_is_dict);
    assert!(!facts.has_error);
    assert!(!facts.is_exception);
    assert!(!facts.is_interrupted);
    assert_eq!(facts.classified_reason, None);
    assert!(facts.logical_model_name_present);
    assert_eq!(facts.outcome, CallOutcomeVerdict::Failed);
    assert_eq!(facts.provider, "");
    assert_eq!(facts.model, "");
    assert_eq!(error_class(&facts), "unknown");
    assert!(is_cancellation(&facts));
    assert_eq!(outcome_for(&facts).outcome, CallOutcomeVerdict::Failed);

    let explicit = CallOutcomeFacts::from_value(&json!({
        "classified_reason": "rate_limit",
        "outcome": "cancelled",
        "provider": "p",
        "model": "m",
    }))
    .expect("explicit facts");
    assert_eq!(explicit.classified_reason.as_deref(), Some("rate_limit"));
    assert_eq!(explicit.outcome, CallOutcomeVerdict::Cancelled);
    assert_eq!(explicit.provider, "p");
    assert_eq!(explicit.model, "m");
}

#[test]
fn aux_call_outcome_embedded_error_edge_shapes() {
    // `error or None`: falsy non-dict values become None, as in Python.
    assert_eq!(embedded_provider_error(&json!({"error": 0}), true), None);
    assert_eq!(embedded_provider_error(&json!({"error": ""}), true), None);
    assert_eq!(
        embedded_provider_error(&json!({"error": false}), true),
        None
    );
    assert_eq!(
        embedded_provider_error(&json!({"choices": []}), false),
        None
    );

    // Attribute objects: `getattr(..., None)` drops null fields but keeps "".
    assert_eq!(
        embedded_provider_error(&json!({"error": {"message": null, "code": null}}), false),
        None
    );
    assert_eq!(
        embedded_provider_error(&json!({"error": {"message": "", "code": null}}), false),
        Some(json!({"message": ""}))
    );
    assert_eq!(
        embedded_provider_error(&json!({"error": {"message": "m", "code": "E"}}), false),
        Some(json!({"message": "m", "code": "E"}))
    );
}
