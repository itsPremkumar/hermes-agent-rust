//! Byte-equal replay of the recorded stream-lifetime fixtures
//! (`migration/fixtures/stream_lifetime.json`, written by
//! `gen_stream_lifetime_fixtures.py`) for the pure port in
//! `hermes_providers::stream_lifetime`.

use std::fs;
use std::path::PathBuf;

use hermes_providers::{
    ConfigValue, LifetimeVerdict, StreamLifetimeFacts, StreamLifetimeState, exceeded,
    resolve_stream_max_lifetime,
};
use serde_json::Value;

fn fixtures() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/stream_lifetime.json");
    let text = fs::read_to_string(path)
        .expect("fixture exists; regenerate with gen_stream_lifetime_fixtures.py");
    serde_json::from_str(&text).expect("JSON")
}

/// Decode a JSON-safe float (`"inf"` / `"-inf"` / `"nan"` sentinels or a number).
fn dec_float(value: &Value) -> f64 {
    match value {
        Value::String(s) => match s.as_str() {
            "inf" => f64::INFINITY,
            "-inf" => f64::NEG_INFINITY,
            "nan" => f64::NAN,
            other => panic!("bad float sentinel: {other}"),
        },
        other => other.as_f64().expect("number"),
    }
}

fn dec_opt_float(value: &Value) -> Option<f64> {
    if value.is_null() {
        None
    } else {
        Some(dec_float(value))
    }
}

fn dec_opt_i64(value: &Value) -> Option<i64> {
    if value.is_null() {
        None
    } else {
        Some(value.as_i64().expect("int"))
    }
}

fn dec_config(value: &Value) -> ConfigValue {
    match value["kind"].as_str().expect("kind") {
        "int" => ConfigValue::Int(value["value"].as_i64().expect("int")),
        "float" => ConfigValue::Float(dec_float(&value["value"])),
        "bool" => ConfigValue::Bool(value["value"].as_bool().expect("bool")),
        "str" => ConfigValue::Str,
        "null" => ConfigValue::Null,
        other => panic!("bad config kind: {other}"),
    }
}

fn verdict_label(verdict: LifetimeVerdict) -> &'static str {
    match verdict {
        LifetimeVerdict::Disabled => "disabled",
        LifetimeVerdict::NewAttempt => "new_attempt",
        LifetimeVerdict::WithinCap => "within_cap",
        LifetimeVerdict::Exceeded { .. } => "exceeded",
    }
}

#[test]
fn resolve_stream_max_lifetime_parity() {
    for case in fixtures()["resolve_stream_max_lifetime"]
        .as_array()
        .expect("array")
    {
        let got = resolve_stream_max_lifetime(&StreamLifetimeFacts {
            configured: dec_config(&case["configured"]),
            stale_timeout_secs: dec_opt_float(&case["stale_timeout"]),
        });
        assert_eq!(got, dec_float(&case["expected"]), "case={case}");
    }
}

#[test]
fn exceeded_parity() {
    for case in fixtures()["exceeded"].as_array().expect("array") {
        let state = StreamLifetimeState {
            cap_secs: dec_float(&case["cap"]),
            attempt: dec_opt_i64(&case["prev_attempt"]),
            started_secs: dec_float(&case["started"]),
        };
        let (verdict, after) = exceeded(
            state,
            dec_opt_i64(&case["attempt"]),
            dec_float(&case["now"]),
        );

        assert_eq!(
            verdict_label(verdict),
            case["expected_verdict"].as_str().expect("string"),
            "case={case}"
        );
        assert_eq!(
            verdict.elapsed(),
            dec_opt_float(&case["expected_elapsed"]),
            "case={case}"
        );
        assert_eq!(
            after.attempt,
            dec_opt_i64(&case["expected_attempt"]),
            "case={case}"
        );
        assert_eq!(
            after.started_secs,
            dec_float(&case["expected_started"]),
            "case={case}"
        );
    }
}

#[test]
fn verdict_elapsed_matches_python_return_shape() {
    // Python returns `None` for every non-kill branch and the elapsed float for a kill.
    let within = LifetimeVerdict::WithinCap;
    assert_eq!(within.elapsed(), None);
    assert_eq!(LifetimeVerdict::NewAttempt.elapsed(), None);
    assert_eq!(LifetimeVerdict::Disabled.elapsed(), None);
    assert_eq!(
        LifetimeVerdict::Exceeded { elapsed_secs: 7.5 }.elapsed(),
        Some(7.5)
    );

    // A freshly constructed state has no attempt and a zeroed (injected) start.
    let fresh = StreamLifetimeState::new(60.0);
    assert_eq!(fresh.attempt, None);
    assert_eq!(fresh.started_secs, 0.0);
}
