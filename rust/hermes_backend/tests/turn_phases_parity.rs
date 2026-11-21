//! F4-Loop overflow / retry / truncation phase-decision parity. Replays the deterministic
//! injected-fact table from `migration/fixtures/turn_phases.json` (pinned from the Python
//! pure helpers by `migration/gen_turn_phases_fixtures.py`) against the pure Rust decision
//! core in `hermes_backend::agent_loop`. No network, no clock, no LLM.

use std::fs;
use std::path::PathBuf;

use hermes_backend::agent_loop::{
    InjectedCooldown, OverflowFacts, classify_overflow, classify_transient, plan_truncation,
};
use serde_json::Value;

fn fixture() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../migration/fixtures/turn_phases.json");
    let text = fs::read_to_string(&path).expect("turn_phases fixture exists");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn as_usize(value: &Value) -> usize {
    value.as_u64().expect("non-negative integer") as usize
}

#[test]
fn overflow_decisions_match_python() {
    for case in fixture()["overflow"].as_array().expect("array") {
        let facts: OverflowFacts =
            serde_json::from_value(case["facts"].clone()).expect("overflow facts");
        let decision = classify_overflow(
            as_usize(&case["estimated_tokens"]),
            as_usize(&case["context_limit"]),
            as_usize(&case["threshold"]),
            as_usize(&case["attempt"]),
            &facts,
        );
        assert_eq!(
            serde_json::to_value(&decision).expect("serializable decision"),
            case["decision"],
            "overflow case {}",
            case["name"]
        );
    }
}

#[test]
fn transient_decisions_match_python() {
    for case in fixture()["transient"].as_array().expect("array") {
        let cooldown: InjectedCooldown =
            serde_json::from_value(case["cooldown"].clone()).expect("cooldown facts");
        let kind = case["error_kind"].as_str().expect("error kind");
        let decision = classify_transient(
            kind,
            as_usize(&case["attempt"]),
            as_usize(&case["max_retries"]),
            &cooldown,
        );
        assert_eq!(
            serde_json::to_value(&decision).expect("serializable decision"),
            case["decision"],
            "transient case {}",
            case["name"]
        );
    }
}

#[test]
fn truncation_plans_match_python() {
    for case in fixture()["truncation"].as_array().expect("array") {
        let messages: Vec<Value> =
            serde_json::from_value(case["messages"].clone()).expect("message rows");
        let plan = plan_truncation(&messages, as_usize(&case["budget"]));
        assert_eq!(
            serde_json::to_value(&plan).expect("serializable plan"),
            case["plan"],
            "truncation case {}",
            case["name"]
        );
    }
}
