//! Byte-equal replay of the recorded Python usage/cost/anchor fixtures.
//!
//! Fixture source: `migration/gen_usage_ledger_fixtures.py` records the pinned
//! Python's results into `migration/fixtures/usage_ledger.json`. The pure core
//! lives in `hermes_providers::usage_ledger`; price lookup, agent state and
//! session persistence stay on the Python side.

use std::fs;
use std::path::PathBuf;

use hermes_providers::{
    AnchorDecision, PriceTable, UsageAnchor, UsageFacts, aggregate_turn, anchor_decision,
    anchor_matches, capture_usage_anchor, normalize_usage_for, price_call,
};
use serde_json::{Value, json};

fn fixtures() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/usage_ledger.json");
    let text = fs::read_to_string(path)
        .expect("fixture file exists; regenerate with gen_usage_ledger_fixtures.py");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn as_values(value: &Value) -> Vec<Value> {
    value.as_array().cloned().unwrap_or_default()
}

fn assert_usage(actual: &UsageFacts, expected: &Value, case: &str) {
    for (label, value) in [
        ("input_tokens", actual.input_tokens),
        ("output_tokens", actual.output_tokens),
        ("cache_read_tokens", actual.cache_read_tokens),
        ("cache_write_tokens", actual.cache_write_tokens),
        ("reasoning_tokens", actual.reasoning_tokens),
        ("request_count", actual.request_count),
        ("prompt_tokens", actual.prompt_tokens()),
        ("total_tokens", actual.total_tokens()),
    ] {
        assert_eq!(Some(value), expected[label].as_i64(), "{case}: {label}");
    }
    let ttl: Vec<Value> = actual
        .cache_write_by_ttl
        .iter()
        .map(|(tier, tokens)| json!([tier, tokens]))
        .collect();
    assert_eq!(Value::Array(ttl), expected["cache_write_by_ttl"], "{case}");
}

fn usage_of(case: &Value) -> UsageFacts {
    let provider = case["provider"].as_str();
    let mode = case["api_mode"].as_str();
    normalize_usage_for(&case["usage"], provider, mode)
}

fn amount_string(value: Option<&hermes_providers::Amount>) -> Option<String> {
    value.map(|amount| amount.to_decimal_string())
}

#[test]
fn normalize_parity() {
    for case in as_values(&fixtures()["normalize"]) {
        let name = case["name"].as_str().unwrap_or("?");
        let actual = normalize_usage_for(
            &case["response"],
            case["provider"].as_str(),
            case["api_mode"].as_str(),
        );
        assert_usage(&actual, &case["expected"], name);
    }
}

#[test]
fn price_parity() {
    for case in as_values(&fixtures()["price"]) {
        let name = case["name"].as_str().unwrap_or("?");
        let table = PriceTable::from_json(&case["price"]).expect("price table");
        let priced = price_call(&usage_of(&case), &table);
        let expected = &case["expected"];
        assert_eq!(
            amount_string(priced.amount.as_ref()),
            expected["amount_usd"].as_str().map(str::to_string),
            "{name}: amount"
        );
        assert_eq!(
            Some(priced.label.as_str()),
            expected["label"].as_str(),
            "{name}: label"
        );
        assert_eq!(
            Some(priced.status),
            expected["status"].as_str(),
            "{name}: status"
        );
    }
}

#[test]
fn aggregate_parity() {
    for case in as_values(&fixtures()["aggregate"]) {
        let name = case["name"].as_str().unwrap_or("?");
        let mut calls = Vec::new();
        for call in as_values(&case["calls"]) {
            let table = PriceTable::from_json(&call["price"]).expect("price table");
            calls.push(price_call(&usage_of(&call), &table));
        }
        let totals = aggregate_turn(&calls);
        let expected = &case["expected"];
        assert_usage(&totals.usage, &expected["usage"], name);
        assert_eq!(
            amount_string(totals.amount_usd.as_ref()),
            expected["amount_usd"].as_str().map(str::to_string),
            "{name}: amount"
        );
        assert_eq!(
            Some(totals.priced_calls as i64),
            expected["priced_calls"].as_i64(),
            "{name}: priced_calls"
        );
        assert_eq!(
            Some(totals.total_calls as i64),
            expected["total_calls"].as_i64(),
            "{name}: total_calls"
        );
    }
}

fn decision_name(decision: &AnchorDecision) -> &'static str {
    match decision {
        AnchorDecision::Unanchored => "unanchored",
        AnchorDecision::Stale => "stale",
        AnchorDecision::Live { .. } => "live",
    }
}

#[test]
fn anchor_parity() {
    for case in as_values(&fixtures()["anchor"]) {
        let name = case["name"].as_str().unwrap_or("?");
        let messages = as_values(&case["messages"]);
        let probe = as_values(&case["probe_messages"]);

        let captured = capture_usage_anchor(
            &case["prompt_tokens"],
            &case["completion_tokens"],
            &messages,
        );
        let captured_json = captured
            .as_ref()
            .map(|anchor| anchor.to_json())
            .unwrap_or(Value::Null);
        assert_eq!(captured_json, case["captured"], "{name}: captured");

        if let Some(expected) = captured.as_ref() {
            assert!(
                anchor_matches(&messages, expected),
                "{name}: fresh anchor must match its own transcript"
            );
        }
        assert_eq!(
            Some(
                captured
                    .as_ref()
                    .is_some_and(|anchor| anchor_matches(&messages, anchor))
            ),
            case["capture_matches"].as_bool(),
            "{name}: capture_matches"
        );

        let anchor: Option<UsageAnchor> = UsageAnchor::from_json(&case["anchor"]);
        let probe_matches = anchor
            .as_ref()
            .is_some_and(|anchor| anchor_matches(&probe, anchor));
        assert_eq!(
            Some(probe_matches),
            case["probe_matches"].as_bool(),
            "{name}: probe_matches"
        );
        let decision = anchor_decision(&probe, anchor.as_ref());
        assert_eq!(
            Some(decision_name(&decision)),
            case["expected_decision"].as_str(),
            "{name}: decision"
        );

        if name == "live_identical" {
            assert_eq!(
                decision,
                AnchorDecision::Live {
                    prompt_plus_completion: 1250,
                    delta_messages: 0,
                }
            );
        }
        if name == "live_with_delta" {
            // The appended assistant reply is already billed by completion_tokens.
            assert_eq!(
                decision,
                AnchorDecision::Live {
                    prompt_plus_completion: 1250,
                    delta_messages: 1,
                }
            );
        }
    }
}
