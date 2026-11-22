//! Byte-equal replay of the recorded Python usage-gauge fixtures.
//!
//! Fixture source: `migration/gen_usage_gauges_fixtures.py` records the pinned
//! `agent/usage_gauges.py` results into `migration/fixtures/usage_gauges.json`.
//! The pure core lives in `hermes_providers::usage_gauges`; the source's one
//! clock read is injected as `GaugeFacts.now_ms`, so no live time is consulted.

use std::fs;
use std::path::PathBuf;

use hermes_providers::{
    GaugeFacts, WindowGauge, all_scope, binding_gauge, gauge_limit_name, gauge_short, gauge_title,
    parse_gauges, paused_for_payment, top_tier_gauge,
};
use serde_json::Value;

fn fixtures() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/usage_gauges.json");
    let text = fs::read_to_string(path)
        .expect("fixture file exists; regenerate with gen_usage_gauges_fixtures.py");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn as_values(value: &Value) -> Vec<Value> {
    value.as_array().cloned().unwrap_or_default()
}

fn gauge_of(value: &Value, case: &str) -> WindowGauge {
    WindowGauge::from_json(value).unwrap_or_else(|| panic!("{case}: malformed gauge record"))
}

#[test]
fn paused_parity() {
    for case in as_values(&fixtures()["paused"]) {
        let name = case["name"].as_str().unwrap_or("?");
        assert_eq!(
            Some(paused_for_payment(&case["reason"])),
            case["expected"].as_bool(),
            "{name}: paused_for_payment"
        );
    }
}

#[test]
fn gauge_math_and_words_parity() {
    for case in as_values(&fixtures()["gauge"]) {
        let name = case["name"].as_str().unwrap_or("?");
        let gauge = gauge_of(&case["gauge"], name);
        let expected = &case["expected"];
        assert_eq!(
            Some(gauge.full()),
            expected["full"].as_bool(),
            "{name}: full"
        );
        assert_eq!(
            gauge.used_fraction(),
            expected["used_fraction"].as_f64().expect("fraction"),
            "{name}: used_fraction"
        );
        assert_eq!(
            Some(gauge_title(&gauge)),
            expected["title"].as_str(),
            "{name}: title"
        );
        assert_eq!(
            Some(gauge_limit_name(&gauge)),
            expected["limit_name"].as_str(),
            "{name}: limit_name"
        );
        assert_eq!(
            Some(gauge_short(&gauge)),
            expected["short"].as_str(),
            "{name}: short"
        );
    }
}

#[test]
fn parse_parity() {
    for case in as_values(&fixtures()["parse"]) {
        let name = case["name"].as_str().unwrap_or("?");
        let now_ms = case["now_ms"].as_i64().expect("now_ms");
        let parsed = parse_gauges(&case["value"], GaugeFacts { now_ms });
        let actual = match parsed {
            Some(gauges) => Value::Array(gauges.iter().map(WindowGauge::to_json).collect()),
            None => Value::Null,
        };
        assert_eq!(actual, case["expected"], "{name}: parse_gauges");
    }
}

#[test]
fn select_parity() {
    for case in as_values(&fixtures()["select"]) {
        let name = case["name"].as_str().unwrap_or("?");
        let gauges: Vec<WindowGauge> = as_values(&case["gauges"])
            .iter()
            .map(|raw| gauge_of(raw, name))
            .collect();
        let expected = &case["expected"];

        let expected_all_values = as_values(&expected["all_scope"]);
        let expected_all: Vec<&str> = expected_all_values
            .iter()
            .filter_map(|value| value.as_str())
            .collect();
        let actual_all_gauges = all_scope(&gauges);
        let actual_all: Vec<&str> = actual_all_gauges
            .iter()
            .map(|gauge| gauge.id.as_str())
            .collect();
        assert_eq!(actual_all, expected_all, "{name}: all_scope");

        let top = top_tier_gauge(&gauges);
        assert_eq!(
            top.as_ref().map(|gauge| gauge.id.as_str()),
            expected["top_tier"].as_str(),
            "{name}: top_tier_gauge"
        );
        let binding = binding_gauge(&gauges);
        assert_eq!(
            binding.as_ref().map(|gauge| gauge.id.as_str()),
            expected["binding"].as_str(),
            "{name}: binding_gauge"
        );
    }
}

#[test]
fn fixture_shape_counts() {
    let data = fixtures();
    let paused = as_values(&data["paused"]).len();
    let gauge = as_values(&data["gauge"]).len();
    let parse = as_values(&data["parse"]).len();
    let select = as_values(&data["select"]).len();
    assert_eq!((paused, gauge, parse, select), (5, 6, 8, 5));
    assert_eq!(paused + gauge + parse + select, 24);
}
