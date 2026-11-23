//! Byte-equal replay of the recorded auxiliary fallback-recovery fixtures
//! (`migration/fixtures/aux_fallback_recovery.json`, written by
//! `gen_aux_fallback_recovery_fixtures.py`). Every fact is injected: no network,
//! clock, env, filesystem, credentials or LLM is touched.

use std::fs;
use std::path::PathBuf;

use hermes_providers::failover_reason_from_str;
use hermes_providers::{
    AuxRecoveryFacts, AuxRecoveryVerdict, FailureFacts, Repair, SendFacts, param_rung_accepts,
    reapply_repairs, resend_cannot_help, send_with_parameter_rungs,
};
use serde_json::Value;

fn fixtures() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/aux_fallback_recovery.json");
    let text = fs::read_to_string(path)
        .expect("fixture exists; regenerate with gen_aux_fallback_recovery_fixtures.py");
    serde_json::from_str(&text).expect("JSON")
}

fn repair(value: &Value) -> Repair {
    let raw = value.as_str().expect("repair name");
    [
        Repair::WithoutTemperature,
        Repair::WithoutStructuredOutputFormat,
        Repair::WithReasoningFloor,
        Repair::WithoutReasoningFields,
        Repair::WithoutMaxTokens,
    ]
    .into_iter()
    .find(|candidate| candidate.as_str() == raw)
    .expect("known repair")
}

fn verdict(value: &Value) -> AuxRecoveryVerdict {
    let raw = value.as_str().expect("verdict string");
    [
        AuxRecoveryVerdict::FirstSuccess,
        AuxRecoveryVerdict::Recovered,
        AuxRecoveryVerdict::Exhausted,
        AuxRecoveryVerdict::Reraised,
    ]
    .into_iter()
    .find(|candidate| candidate.as_str() == raw)
    .expect("known verdict")
}

fn failure(value: &Value) -> FailureFacts {
    let reason = failover_reason_from_str(value["reason"].as_str().expect("reason"))
        .expect("known failover reason");
    FailureFacts {
        reason,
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
    }
}

fn sends(value: &Value) -> Vec<SendFacts> {
    value
        .as_array()
        .expect("sends array")
        .iter()
        .map(|entry| {
            let rung_matches = entry["rung_matches"]
                .as_array()
                .expect("rung_matches array")
                .iter()
                .map(|bit| bit.as_bool().expect("bool"))
                .collect();
            let injected = entry["failure"].clone();
            SendFacts {
                ok: entry["ok"].as_bool().expect("bool"),
                response: if entry["response"].is_null() {
                    None
                } else {
                    Some(entry["response"].clone())
                },
                failure: if injected.is_null() {
                    None
                } else {
                    Some(failure(&injected))
                },
                rung_matches,
            }
        })
        .collect()
}

fn repairs(value: &Value) -> Vec<Repair> {
    value
        .as_array()
        .expect("repairs array")
        .iter()
        .map(repair)
        .collect()
}

#[test]
fn send_decision_parity() {
    for case in fixtures()["send_decision"].as_array().expect("array") {
        let facts = AuxRecoveryFacts {
            kwargs: case["facts"]["kwargs"].clone(),
            sends: sends(&case["facts"]["sends"]),
        };
        let got = send_with_parameter_rungs(&facts);
        let expected = &case["expected"];
        let context = format!("case={case}");
        assert_eq!(got.verdict, verdict(&expected["verdict"]), "{context}");
        assert_eq!(
            got.verdict.has_response(),
            expected["verdict"].as_str() != Some("exhausted")
                && expected["verdict"].as_str() != Some("reraised"),
            "{context}"
        );
        let expected_response = if expected["response"].is_null() {
            None
        } else {
            Some(expected["response"].clone())
        };
        assert_eq!(got.response, expected_response, "{context}");
        let expected_repairs: Vec<&str> = expected["repairs"]
            .as_array()
            .expect("array")
            .iter()
            .map(|entry| entry.as_str().expect("str"))
            .collect();
        let actual_repairs: Vec<&str> = got.repairs.iter().map(|entry| entry.as_str()).collect();
        assert_eq!(actual_repairs, expected_repairs, "{context}");
        assert_eq!(got.kwargs, expected["kwargs"], "{context}");
        let expected_reason = if expected["failure_reason"].is_null() {
            None
        } else {
            Some(expected["failure_reason"].as_str().expect("str"))
        };
        assert_eq!(
            got.failure_reason.map(|reason| reason.as_str()),
            expected_reason,
            "{context}"
        );
        assert_eq!(
            got.attempts,
            expected["attempts"].as_u64().expect("u64") as usize,
            "{context}"
        );
    }
}

#[test]
fn classification_parity() {
    for case in fixtures()["classification"].as_array().expect("array") {
        let facts = failure(&case["facts"]);
        let expected = &case["expected"];
        let context = format!("case={case}");
        assert_eq!(
            resend_cannot_help(&facts),
            expected["resend_cannot_help"].as_bool().expect("bool"),
            "{context}"
        );
        let label = hermes_providers::fallback_label(&facts, true);
        let expected_label = if expected["fallback_label"].is_null() {
            None
        } else {
            Some(
                expected["fallback_label"]
                    .as_str()
                    .expect("str")
                    .to_string(),
            )
        };
        assert_eq!(label, expected_label, "{context}");
        assert_eq!(
            hermes_providers::ladder_accepts(&facts, true),
            expected["ladder_accepts"].as_bool().expect("bool"),
            "{context}"
        );
        assert_eq!(
            param_rung_accepts(&facts),
            expected["param_rung_accepts"].as_bool().expect("bool"),
            "{context}"
        );
    }
}

#[test]
fn reapply_repairs_parity() {
    for case in fixtures()["reapply_repairs"].as_array().expect("array") {
        let rebuilt = reapply_repairs(
            case["facts"]["kwargs"].clone(),
            &repairs(&case["facts"]["repairs"]),
        );
        assert_eq!(rebuilt, case["expected"]["kwargs"], "case={case}");
    }
}

#[test]
fn strips_parity() {
    for case in fixtures()["strips"].as_array().expect("array") {
        let strip = repair(&case["facts"]["strip"]);
        let stripped = strip.strip(&case["facts"]["kwargs"]);
        let context = format!("case={case}");
        assert_eq!(
            stripped.is_some(),
            case["expected"]["changed"].as_bool().expect("bool"),
            "{context}"
        );
        let effective = if let Some(value) = stripped {
            value
        } else {
            case["facts"]["kwargs"].clone()
        };
        assert_eq!(effective, case["expected"]["kwargs"], "{context}");
    }
}
