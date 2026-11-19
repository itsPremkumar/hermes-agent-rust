//! Byte-equal replay of recorded Python provider-policy fixtures.
//!
//! Fixture source: `migration/gen_provider_policy_fixtures.py` records the
//! pinned Python's results into `migration/fixtures/provider_policy.json`.

use std::fs;
use std::path::PathBuf;

use hermes_providers::{
    bedrock_floor, bound_codex_stale_timeout, cap_to_run_budget, codex_stale_timeout_floor,
    reasoning_floor, record_interrupted_provider_wait, scale_stale_timeout_for_context,
    stale_giveup_message,
};
use serde_json::Value;

fn fixtures() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/provider_policy.json");
    let text = fs::read_to_string(path)
        .expect("fixture file exists; regenerate with gen_provider_policy_fixtures.py");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn opt_str(value: &Value) -> Option<&str> {
    value.as_str()
}

fn as_f64(value: &Value) -> Option<f64> {
    value.as_f64()
}

#[test]
fn reasoning_floor_parity() {
    for case in fixtures()["reasoning_floor"].as_array().expect("array") {
        let model = opt_str(&case["model"]);
        let expected = as_f64(&case["expected"]);
        assert_eq!(reasoning_floor(model), expected, "case={case}");
    }
}

#[test]
fn bedrock_floor_parity() {
    for case in fixtures()["bedrock_floor"].as_array().expect("array") {
        let model_id = opt_str(&case["model_id"]);
        let expected = as_f64(&case["expected"]);
        assert_eq!(bedrock_floor(model_id), expected, "case={case}");
    }
}

#[test]
fn context_scaling_parity() {
    for case in fixtures()["scale_context"].as_array().expect("array") {
        let base = as_f64(&case["base"]).expect("number");
        let tokens = case["est_tokens"].as_i64().expect("integer");
        let expected = as_f64(&case["expected"]).expect("number");
        assert_eq!(
            scale_stale_timeout_for_context(base, tokens),
            expected,
            "case={case}"
        );
    }
}

#[test]
fn codex_floor_and_bound_parity() {
    for case in fixtures()["codex_floor"].as_array().expect("array") {
        let tokens = case["est_tokens"].as_i64().expect("integer");
        let expected = as_f64(&case["expected"]).expect("number");
        assert_eq!(codex_stale_timeout_floor(tokens), expected, "case={case}");
    }
    for case in fixtures()["codex_bound"].as_array().expect("array") {
        let stale = as_f64(&case["stale_timeout"]).expect("number");
        let tokens = case["est_tokens"].as_i64().expect("integer");
        let hard = 1500.0; // pinned by the fixture generator's env_float patch
        let expected = as_f64(&case["expected"]).expect("number");
        assert_eq!(
            bound_codex_stale_timeout(stale, tokens, hard),
            expected,
            "case={case}"
        );
    }
}

#[test]
fn run_budget_cap_parity() {
    for case in fixtures()["cap_run_budget"].as_array().expect("array") {
        let timeout = as_f64(&case["timeout"]).expect("number");
        let budget = as_f64(&case["run_budget"]).expect("number");
        let started = as_f64(&case["started"]).expect("number");
        let expected = as_f64(&case["expected"]).expect("number");
        assert_eq!(
            cap_to_run_budget(timeout, budget, started, 1000.0),
            expected,
            "case={case}"
        );
    }
}

#[test]
fn stale_giveup_parity() {
    for case in fixtures()["stale_giveup"].as_array().expect("array") {
        let streak = case["streak"].as_i64().expect("integer");
        let giveup = case["giveup"].as_i64().expect("integer");
        let expected = case["expected_message"].as_str().map(str::to_string);
        assert_eq!(
            stale_giveup_message(streak, giveup),
            expected,
            "case={case}"
        );
    }
}

#[test]
fn interrupted_wait_parity() {
    for case in fixtures()["interrupted_wait"].as_array().expect("array") {
        let elapsed = as_f64(&case["elapsed"]).expect("number");
        let started = case["response_started"].as_bool().expect("bool");
        let streak = case["start_streak"].as_i64().expect("integer");
        let flag = case["flagged"].as_bool().expect("bool");
        let end = case["end_streak"].as_i64().expect("integer");
        assert_eq!(
            record_interrupted_provider_wait(elapsed, started, streak),
            (flag, end),
            "case={case}"
        );
    }
}
