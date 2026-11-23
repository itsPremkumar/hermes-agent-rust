//! Byte-equal replay of the recorded Nous rate-guard fixtures
//! (`migration/fixtures/nous_rate_guard.json`, written by
//! `gen_nous_rate_guard_fixtures.py`). Every impure fact is injected: no clock,
//! env, filesystem (beyond reading this fixture), network, credentials or state
//! file is touched.

use std::fs;
use std::path::PathBuf;

use hermes_providers::nous_rate_guard::{
    BucketFacts, NousGuardFacts, ObjectBucketFacts, RateLimitStateFacts, WelcomeReason,
    WelcomeRefusalFacts, evaluate, format_remaining, has_exhausted_bucket,
    has_exhausted_bucket_in_object, is_genuine_nous_rate_limit, is_long_welcome_rate_limit,
    parse_buckets_from_headers, parse_reset_seconds, welcome_refusal_from_headers,
};
use serde_json::Value;

fn fixtures() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/nous_rate_guard.json");
    let text = fs::read_to_string(path)
        .expect("fixture exists; regenerate with gen_nous_rate_guard_fixtures.py");
    serde_json::from_str(&text).expect("JSON")
}

fn headers(value: &Value) -> Vec<(String, String)> {
    value
        .as_array()
        .expect("header pairs")
        .iter()
        .map(|pair| {
            (
                pair[0].as_str().expect("header name").to_string(),
                pair[1].as_str().expect("header value").to_string(),
            )
        })
        .collect()
}

fn object_bucket(value: &Value) -> Option<ObjectBucketFacts> {
    if value.is_null() {
        return None;
    }
    Some(ObjectBucketFacts {
        limit: value["limit"].as_i64().expect("limit"),
        remaining: value["remaining"].as_i64().expect("remaining"),
        reset_seconds: value["reset_seconds"].as_f64().expect("reset_seconds"),
        remaining_seconds_now: value["remaining_seconds_now"].as_f64(),
    })
}

fn state(value: &Value) -> Option<RateLimitStateFacts> {
    if value.is_null() {
        return None;
    }
    Some(RateLimitStateFacts {
        requests_min: object_bucket(&value["requests_min"]),
        requests_hour: object_bucket(&value["requests_hour"]),
        tokens_min: object_bucket(&value["tokens_min"]),
        tokens_hour: object_bucket(&value["tokens_hour"]),
    })
}

fn welcome_facts(value: &Value) -> Option<WelcomeRefusalFacts> {
    if value.is_null() {
        return None;
    }
    Some(WelcomeRefusalFacts {
        reason: value["reason"].as_str().map(str::to_string),
        retry_after: value["retry_after"].as_f64().expect("retry_after"),
    })
}

fn body_wait(value: &Value) -> Option<f64> {
    value.as_f64()
}

#[test]
fn parse_reset_seconds_parity() {
    for case in fixtures()["parse_reset_seconds"].as_array().expect("array") {
        let got = parse_reset_seconds(&headers(&case["facts"]["headers"]));
        let expected = case["expected"]["reset_seconds"].as_f64();
        assert_eq!(got, expected, "case={case}");
    }
}

#[test]
fn bucket_parsing_parity() {
    for case in fixtures()["bucket_parsing"].as_array().expect("array") {
        let parsed = parse_buckets_from_headers(&headers(&case["facts"]["headers"]));
        let got: Vec<(&str, BucketFacts)> = parsed
            .iter()
            .map(|(tag, bucket)| (tag.as_str(), *bucket))
            .collect();
        let expected: Vec<(String, BucketFacts)> = case["expected"]["buckets"]
            .as_array()
            .expect("buckets")
            .iter()
            .map(|entry| {
                (
                    entry["tag"].as_str().expect("tag").to_string(),
                    BucketFacts {
                        remaining: entry["remaining"].as_i64(),
                        reset: entry["reset"].as_f64(),
                    },
                )
            })
            .collect();
        let expected: Vec<(&str, BucketFacts)> = expected
            .iter()
            .map(|(tag, bucket)| (tag.as_str(), *bucket))
            .collect();
        assert_eq!(got, expected, "case={case}");
    }
}

#[test]
fn genuine_verdict_parity() {
    for case in fixtures()["genuine_verdict"].as_array().expect("array") {
        let facts = &case["facts"];
        let hdrs = headers(&facts["headers"]);
        let state = state(&facts["state"]);
        let expected = &case["expected"];
        let context = format!("case={case}");
        assert_eq!(
            is_genuine_nous_rate_limit(&hdrs, state.as_ref()),
            expected["genuine"].as_bool().expect("bool"),
            "{context}"
        );
        let parsed = parse_buckets_from_headers(&hdrs);
        assert_eq!(
            has_exhausted_bucket(&parsed),
            expected["exhausted_from_headers"].as_bool().expect("bool"),
            "{context}"
        );
        let from_state = state.as_ref().is_some_and(has_exhausted_bucket_in_object);
        assert_eq!(
            from_state,
            expected["exhausted_from_state"].as_bool().expect("bool"),
            "{context}"
        );
    }
}

#[test]
fn welcome_long_wait_parity() {
    for case in fixtures()["welcome_long_wait"].as_array().expect("array") {
        let facts = welcome_facts(&case["facts"]["welcome_refusal"]);
        assert_eq!(
            is_long_welcome_rate_limit(facts.as_ref()),
            case["expected"]["long_wait"].as_bool().expect("bool"),
            "case={case}"
        );
    }
}

#[test]
fn welcome_from_headers_parity() {
    for case in fixtures()["welcome_from_headers"]
        .as_array()
        .expect("array")
    {
        let facts = &case["facts"];
        let verdict = welcome_refusal_from_headers(
            &headers(&facts["headers"]),
            body_wait(&facts["body_wait"]),
        );
        let expected = &case["expected"];
        let context = format!("case={case}");
        assert_eq!(
            verdict.reason.as_str(),
            expected["reason"].as_str().expect("reason"),
            "{context}"
        );
        assert_eq!(
            verdict.retry_after,
            expected["retry_after"].as_i64().expect("retry_after"),
            "{context}"
        );
    }
}

#[test]
fn format_remaining_parity() {
    for case in fixtures()["format_remaining"].as_array().expect("array") {
        let seconds = case["facts"]["seconds"].as_f64().expect("seconds");
        assert_eq!(
            format_remaining(seconds),
            case["expected"]["text"].as_str().expect("text"),
            "case={case}"
        );
    }
}

#[test]
fn combined_verdict_parity() {
    for case in fixtures()["combined_verdict"].as_array().expect("array") {
        let facts = &case["facts"];
        let hdrs = headers(&facts["headers"]);
        let state = state(&facts["state"]);
        let welcome = welcome_facts(&facts["welcome_refusal"]);
        let input = NousGuardFacts {
            headers: &hdrs,
            body_wait: body_wait(&facts["body_wait"]),
            last_known_state: state.as_ref(),
            welcome_refusal: welcome.as_ref(),
        };
        let got = evaluate(&input);
        let expected = &case["expected"];
        let context = format!("case={case}");
        assert_eq!(
            got.genuine_rate_limit,
            expected["genuine_rate_limit"].as_bool().expect("bool"),
            "{context}"
        );
        assert_eq!(
            got.exhausted_from_headers,
            expected["exhausted_from_headers"].as_bool().expect("bool"),
            "{context}"
        );
        assert_eq!(
            got.exhausted_from_state,
            expected["exhausted_from_state"].as_bool().expect("bool"),
            "{context}"
        );
        assert_eq!(
            got.welcome_long_wait,
            expected["welcome_long_wait"].as_bool().expect("bool"),
            "{context}"
        );
        assert_eq!(
            got.welcome_refusal.reason,
            match expected["welcome_reason"].as_str().expect("reason") {
                "rate_limited" => WelcomeReason::RateLimited,
                "at_capacity" => WelcomeReason::AtCapacity,
                other => panic!("unknown reason: {other}"),
            },
            "{context}"
        );
        assert_eq!(
            got.welcome_refusal.retry_after,
            expected["welcome_retry_after"]
                .as_i64()
                .expect("retry_after"),
            "{context}"
        );
    }
}
