//! F8 credential timestamps — byte-equal replay of the recorded fixtures
//! (`migration/fixtures/credential_timestamps.json`, written by
//! `gen_credential_timestamps_fixtures.py` from the real pinned Python helpers).
//!
//! No environment is read, no clock is consulted and no credential value is
//! resolved: fixtures carry opaque stamps, status codes and verdict names only.

use std::fs;
use std::path::PathBuf;

use hermes_backend::credential_timestamps::{
    STATUS_EXHAUSTED, TimestampFacts, TimestampValue, expiry_verdict, parse_absolute_timestamp,
    rotation_due, rotation_verdict,
};
use serde_json::Value;

fn fixtures() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/credential_timestamps.json");
    let text = fs::read_to_string(&path).expect("credential_timestamps fixture exists");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn cases<'a>(doc: &'a Value, key: &str) -> &'a [Value] {
    doc[key].as_array().expect("case array")
}

fn timestamp_value(raw: &Value) -> Option<TimestampValue> {
    if raw.is_null() {
        None
    } else if let Some(text) = raw.as_str() {
        Some(TimestampValue::Text(text.to_string()))
    } else {
        raw.as_f64().map(TimestampValue::Number)
    }
}

fn expiry_facts(raw: &Value) -> TimestampFacts {
    TimestampFacts {
        value: None,
        exhausted: raw["last_status"].as_str() == Some(STATUS_EXHAUSTED),
        last_error_reset_at: timestamp_value(&raw["last_error_reset_at"]),
        last_status_at: raw["last_status_at"].as_f64(),
        error_code: raw["error_code"].as_i64(),
        sole_credential: raw["sole_credential"].as_bool().unwrap_or(false),
        failure_reason: raw["failure_reason"].as_str().map(str::to_string),
        singleton_last_refresh: None,
        entry_last_refresh: None,
    }
}

fn rotation_facts(raw: &Value) -> TimestampFacts {
    TimestampFacts {
        singleton_last_refresh: timestamp_value(&raw["singleton_last_refresh"]),
        entry_last_refresh: timestamp_value(&raw["entry_last_refresh"]),
        ..TimestampFacts::default()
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
fn parse_absolute_timestamp_parity() {
    let doc = fixtures();
    let all = cases(&doc, "parse_absolute_timestamp");
    assert_eq!(all.len(), 13, "parse case count");
    for case in all {
        let facts = TimestampFacts {
            value: timestamp_value(&case["value"]),
            ..TimestampFacts::default()
        };
        assert_float(
            parse_absolute_timestamp(&facts),
            case["expected"].as_f64(),
            &format!("case={case}"),
        );
    }
}

#[test]
fn expiry_verdict_parity() {
    let doc = fixtures();
    let all = cases(&doc, "expiry_verdict");
    assert_eq!(all.len(), 8, "expiry case count");
    for case in all {
        let decision = expiry_verdict(&expiry_facts(&case["facts"]));
        let expected = &case["expected"];
        let context = format!("case={case}");
        assert_eq!(
            decision.verdict.as_str(),
            expected["verdict"].as_str().expect("verdict string"),
            "{context}"
        );
        assert_float(decision.until, expected["until"].as_f64(), &context);
        assert_eq!(
            decision.ttl_seconds,
            expected["ttl_seconds"].as_i64().expect("ttl int"),
            "{context}"
        );
    }
}

#[test]
fn rotation_due_parity() {
    let doc = fixtures();
    let all = cases(&doc, "rotation_due");
    assert_eq!(all.len(), 4, "rotation case count");
    for case in all {
        let facts = rotation_facts(&case["facts"]);
        let expected = case["expected"].as_bool().expect("bool");
        let context = format!("case={case}");
        assert_eq!(rotation_due(&facts), expected, "{context}");
        let verdict = if expected {
            "rotation_due"
        } else {
            "rotation_not_due"
        };
        assert_eq!(rotation_verdict(&facts).as_str(), verdict, "{context}");
    }
}
