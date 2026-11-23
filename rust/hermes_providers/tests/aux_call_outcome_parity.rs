//! Byte-equal replay of the recorded auxiliary call-outcome fixtures
//! (`migration/fixtures/aux_call_outcome.json`, written by
//! `gen_aux_call_outcome_fixtures.py`). Every dependency is injected: the
//! classifier reason and the exception's Python class shape come from the
//! fixture, so no network, clock, env, filesystem, config or credential is read.

use std::fs;
use std::path::PathBuf;

use hermes_providers::aux_call_outcome::{
    OutcomeFacts, OutcomeVerdict, embedded_provider_error, error_class, is_cancellation,
    outcome_for,
};
use serde_json::Value;

fn fixtures() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/aux_call_outcome.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "fixture missing at {}: {error}; regenerate with gen_aux_call_outcome_fixtures.py",
            path.display()
        )
    });
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn cases() -> Vec<Value> {
    fixtures().as_array().expect("array of cases").clone()
}

fn facts_of(case: &Value) -> OutcomeFacts<'_> {
    let facts = &case["facts"];
    OutcomeFacts {
        response: &facts["response"],
        error_is_dict: facts["error_is_dict"].as_bool().expect("bool"),
        has_error: facts["has_error"].as_bool().expect("bool"),
        is_exception: facts["is_exception"].as_bool().expect("bool"),
        is_interrupted: facts["is_interrupted"].as_bool().expect("bool"),
        classified_reason: if facts["classified_reason"].is_null() {
            None
        } else {
            Some(facts["classified_reason"].as_str().expect("string"))
        },
        logical_model_name_present: facts["logical_model_name_present"].as_bool().expect("bool"),
    }
}

fn incoming_outcome(case: &Value) -> OutcomeVerdict {
    OutcomeVerdict::from_outcome(case["facts"]["outcome"].as_str().expect("outcome"))
        .expect("known outcome")
}

#[test]
fn embedded_provider_error_parity() {
    for case in cases() {
        let facts = facts_of(&case);
        let want = &case["expected"]["embedded"];
        let got = embedded_provider_error(facts.response, facts.error_is_dict);
        let context = format!("case={}", case["name"]);
        match want {
            Value::Null => assert!(got.is_none(), "{context}"),
            _ => assert_eq!(got.as_ref().expect("embedded"), want, "{context}"),
        }
    }
}

#[test]
fn is_cancellation_parity() {
    for case in cases() {
        let facts = facts_of(&case);
        if !facts.has_error {
            continue;
        }
        assert_eq!(
            is_cancellation(&facts),
            case["expected"]["is_cancellation"].as_bool().expect("bool"),
            "case={}",
            case["name"]
        );
    }
}

#[test]
fn error_class_parity() {
    for case in cases() {
        let facts = facts_of(&case);
        if !facts.has_error {
            continue;
        }
        assert_eq!(
            error_class(&facts),
            case["expected"]["error_class"].as_str().expect("string"),
            "case={}",
            case["name"]
        );
    }
}

#[test]
fn outcome_for_parity() {
    for case in cases() {
        let facts = facts_of(&case);
        let expected = &case["expected"];
        let got = outcome_for(incoming_outcome(&case), &facts);
        let context = format!("case={}", case["name"]);

        assert_eq!(
            got.outcome.as_str(),
            expected["final_outcome"].as_str().expect("final outcome"),
            "{context}"
        );
        match &expected["final_error_class"] {
            Value::Null => assert!(got.error_class.is_none(), "{context}"),
            _ => assert_eq!(
                got.error_class.as_deref().expect("error class"),
                expected["final_error_class"].as_str().expect("string"),
                "{context}"
            ),
        }
    }
}

#[test]
fn outcome_verdict_strings_round_trip() {
    for (verdict, text) in [
        (OutcomeVerdict::Success, "success"),
        (OutcomeVerdict::Failed, "failed"),
        (OutcomeVerdict::Cancelled, "cancelled"),
    ] {
        assert_eq!(verdict.as_str(), text);
        assert_eq!(OutcomeVerdict::from_outcome(text), Some(verdict));
    }
    assert_eq!(OutcomeVerdict::from_outcome("other"), None);
}
