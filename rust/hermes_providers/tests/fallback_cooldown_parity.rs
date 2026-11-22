//! Byte-equal replay of the recorded fallback-cooldown fixtures
//! (`migration/fixtures/fallback_cooldown.json`, written by
//! `gen_fallback_cooldown_fixtures.py`).

use std::fs;
use std::path::PathBuf;

use hermes_providers::classifier::FailoverReason;
use hermes_providers::fallback_cooldown::{
    CooldownFacts, CooldownSource, EligibilityFacts, NoticeCooldown, NoticeFacts, RejectionFacts,
    RejectionMarker, ResetAtFacts, ResetAtValue, RetryErrorFacts, RetryPolicyFacts, StashedTrigger,
    arm_cooldown, cooldown_allows, failover_reason_from_str, fallback_notice,
    is_entitlement_rejected, mark_entitlement_rejected, provider_reset_delay, retry_decision,
    surface_hidden_fallback, zai_coding_overload_retry_ceiling,
};
use serde_json::Value;

fn fixtures() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/fallback_cooldown.json");
    let text = fs::read_to_string(path)
        .expect("fixture exists; regenerate with gen_fallback_cooldown_fixtures.py");
    serde_json::from_str(&text).expect("JSON")
}

fn reason(value: &Value) -> FailoverReason {
    failover_reason_from_str(value.as_str().expect("reason string")).expect("known reason")
}

fn reset_at_value(value: &Value) -> Option<ResetAtValue> {
    if value.is_null() {
        None
    } else if let Some(text) = value.as_str() {
        Some(ResetAtValue::Text(text.to_string()))
    } else {
        value.as_f64().map(ResetAtValue::Number)
    }
}

fn assert_float(got: Option<f64>, expected: Option<f64>, context: &str) {
    match (got, expected) {
        (Some(got), Some(expected)) => assert!((got - expected).abs() < 1e-9, "{context}"),
        (None, None) => {}
        _ => panic!("mismatch: {context}"),
    }
}

#[test]
fn provider_reset_delay_parity() {
    for case in fixtures()["provider_reset_delay"]
        .as_array()
        .expect("array")
    {
        let facts = ResetAtFacts {
            reset_at: reset_at_value(&case["reset_at"]),
            now: case["now"].as_f64().expect("number"),
        };
        assert_float(
            provider_reset_delay(&facts),
            case["expected"].as_f64(),
            &format!("case={case}"),
        );
    }
}

#[test]
fn arm_cooldown_parity() {
    for case in fixtures()["arm_cooldown"].as_array().expect("array") {
        let reset = &case["reset"];
        let facts = CooldownFacts {
            reason: reason(&case["reason"]),
            fallback_activated: case["fallback_activated"].as_bool().expect("bool"),
            on_primary_route: case["on_primary_route"].as_bool().expect("bool"),
            backoff_count: case["backoff_count"].as_i64().expect("int"),
            reset: ResetAtFacts {
                reset_at: reset_at_value(&reset["reset_at"]),
                now: reset["now"].as_f64().expect("number"),
            },
            now_monotonic_ms: case["now_monotonic_ms"].as_f64().expect("number"),
        };
        let got = arm_cooldown(&facts);
        let expected = &case["expected"];
        let context = format!("case={case}");
        assert_eq!(
            got.armed,
            expected["armed"].as_bool().expect("bool"),
            "{context}"
        );
        assert_eq!(
            got.backoff_count_after,
            expected["backoff_count_after"].as_i64().expect("int"),
            "{context}"
        );
        assert_float(
            got.backoff_seconds,
            expected["backoff_seconds"].as_f64(),
            &context,
        );
        assert_float(
            got.rate_limited_until_ms,
            expected["rate_limited_until_ms"].as_f64(),
            &context,
        );
        let source = got.source.map(CooldownSource::as_str);
        match expected["source"].as_str() {
            Some(expected) => assert_eq!(source, Some(expected), "{context}"),
            None => assert!(source.is_none(), "{context}"),
        }
    }
}

#[test]
fn cooldown_allows_parity() {
    for case in fixtures()["cooldown_allows"].as_array().expect("array") {
        let facts = EligibilityFacts {
            rate_limited_until_ms: case["until_ms"].as_f64().expect("number"),
            now_ms: case["now_ms"].as_f64().expect("number"),
            quota_reopened_early: case["quota_reopened_early"].as_bool().expect("bool"),
        };
        assert_eq!(
            cooldown_allows(&facts),
            case["expected"].as_bool().expect("bool"),
            "case={case}"
        );
    }
}

#[test]
fn entitlement_rejection_parity() {
    for case in fixtures()["entitlement_rejection"]
        .as_array()
        .expect("array")
    {
        let facts = &case["facts"];
        let mut rejected: Vec<RejectionMarker> = facts["rejected"]
            .as_array()
            .expect("array")
            .iter()
            .map(|marker| RejectionMarker {
                provider: marker["provider"].as_str().expect("string").to_string(),
                model: marker["model"].as_str().expect("string").to_string(),
            })
            .collect();
        let inputs = RejectionFacts {
            status_code: facts["status_code"].as_i64(),
            message: facts["message"].as_str().expect("string"),
            provider: facts["provider"].as_str().expect("string"),
            model: facts["model"].as_str().expect("string"),
            pool_has_available: facts["pool_has_available"].as_bool().expect("bool"),
            rejected: &rejected,
        };
        let marked = mark_entitlement_rejected(&inputs);
        if let Some(ref marker) = marked {
            rejected.push(marker.clone());
        }
        let expected = &case["expected"];
        let context = format!("case={case}");
        if expected["marked"].as_bool().expect("bool") {
            let marker = marked.as_ref().expect("marked marker");
            assert_eq!(
                marker.provider,
                expected["provider"].as_str().expect("string"),
                "{context}"
            );
            assert_eq!(
                marker.model,
                expected["model"].as_str().expect("string"),
                "{context}"
            );
        } else {
            assert!(marked.is_none(), "{context}");
        }
        let provider = facts["provider"]
            .as_str()
            .expect("string")
            .trim()
            .to_lowercase();
        let model = facts["model"].as_str().expect("string").trim();
        assert_eq!(
            is_entitlement_rejected(
                &provider,
                model,
                facts["normalized_model"].as_str().expect("string"),
                &rejected,
            ),
            expected["is_rejected_after"].as_bool().expect("bool"),
            "{context}"
        );
    }
}

#[test]
fn retry_decision_parity() {
    for case in fixtures()["retry_decision"].as_array().expect("array") {
        let error = &case["error"];
        let error_facts = RetryErrorFacts {
            status_code: error["status_code"].as_i64(),
            message: error["message"].as_str().expect("string").to_string(),
            base_url: error["base_url"].as_str().expect("string").to_string(),
            model: error["model"].as_str().expect("string").to_string(),
        };
        let policy = &case["policy"];
        let policy_facts = RetryPolicyFacts {
            default_wait: policy["default_wait"].as_f64().expect("number"),
            short_attempts: policy["short_attempts"].as_i64().expect("int"),
            jitter_seconds: policy["jitter_seconds"].as_f64().expect("number"),
        };
        let got = retry_decision(
            case["attempt"].as_i64().expect("int"),
            &error_facts,
            &policy_facts,
        );
        let context = format!("case={case}");
        assert_float(
            Some(got.delay_ms()),
            case["expected"]["delay_ms"].as_f64(),
            &context,
        );
        assert_eq!(got.label(), case["expected"]["label"].as_str(), "{context}");
    }
}

#[test]
fn retry_ceiling_parity() {
    for case in fixtures()["retry_ceiling"].as_array().expect("array") {
        assert_eq!(
            zai_coding_overload_retry_ceiling(case["short_attempts"].as_i64().expect("int")),
            case["expected"].as_i64().expect("int")
        );
    }
}

fn stashed_trigger(value: &Value) -> Option<StashedTrigger<'_>> {
    if value.is_null() {
        None
    } else {
        Some(StashedTrigger {
            reason: reason(&value["reason"]),
            detail: value["detail"].as_str().expect("string"),
        })
    }
}

fn notice_facts(case: &Value) -> NoticeFacts<'_> {
    let facts = &case["facts"];
    NoticeFacts {
        reason: Some(reason(&facts["reason"])),
        old_model: facts["old_model"].as_str().expect("string"),
        old_provider: facts["old_provider"].as_str().expect("string"),
        new_model: facts["new_model"].as_str().expect("string"),
        new_provider: facts["new_provider"].as_str().expect("string"),
        stashed: stashed_trigger(&facts["stashed"]),
        cooldown: if facts["cooldown"].is_null() {
            None
        } else {
            Some(NoticeCooldown {
                until_ms: facts["cooldown"]["until_ms"].as_f64().expect("number"),
                now_ms: facts["cooldown"]["now_ms"].as_f64().expect("number"),
            })
        },
        display_kind: facts["display_kind"].as_str(),
    }
}

#[test]
fn fallback_notice_parity() {
    for case in fixtures()["fallback_notice"].as_array().expect("array") {
        let got = fallback_notice(&notice_facts(case));
        let expected = &case["expected"];
        let context = format!("case={case}");
        assert_eq!(
            got.text,
            expected["text"].as_str().expect("string"),
            "{context}"
        );
        assert_eq!(
            got.hidden,
            expected["hidden"].as_bool().expect("bool"),
            "{context}"
        );
        assert_eq!(
            got.announce,
            expected["announce"].as_bool().expect("bool"),
            "{context}"
        );
        assert_eq!(
            got.detail_used,
            expected["detail_used"].as_bool().expect("bool"),
            "{context}"
        );
        let held = got.held_notice.as_deref();
        match expected["held_notice"].as_str() {
            Some(expected) => assert_eq!(held, Some(expected), "{context}"),
            None => assert!(held.is_none(), "{context}"),
        }
    }
}

#[test]
fn surface_hidden_fallback_parity() {
    for case in fixtures()["surface_hidden_fallback"]
        .as_array()
        .expect("array")
    {
        let hidden = case["display_kind"]
            .as_str()
            .is_some_and(|kind| hermes_providers::is_machinery_display_kind(Some(kind)));
        let got = surface_hidden_fallback(
            case["held_notice"].as_str(),
            hidden,
            case["fallback_active"].as_bool().expect("bool"),
        );
        let expected = &case["expected"];
        let context = format!("case={case}");
        assert_eq!(
            got.announce,
            expected["announce"].as_bool().expect("bool"),
            "{context}"
        );
        let message = got.message.as_deref();
        match expected["message"].as_str() {
            Some(expected) => assert_eq!(message, Some(expected), "{context}"),
            None => assert!(message.is_none(), "{context}"),
        }
        let held = got.held_notice.as_deref();
        match expected["held_notice"].as_str() {
            Some(expected) => assert_eq!(held, Some(expected), "{context}"),
            None => assert!(held.is_none(), "{context}"),
        }
    }
}
