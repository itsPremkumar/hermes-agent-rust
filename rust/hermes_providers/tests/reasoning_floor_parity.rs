//! Byte-equal replay of the recorded auxiliary reasoning-floor fixtures
//! (`migration/fixtures/reasoning_floor.json`, written by
//! `gen_reasoning_floor_fixtures.py`). `with_reasoning_floor` is intentionally
//! excluded: it is replayed by `aux_fallback_recovery_parity.rs`. Every fact is
//! injected — no clock, env, filesystem, network, credentials or LLM is touched.

use std::fs;
use std::path::PathBuf;

use hermes_providers::{
    FloorVerdict, ReasoningFloorFacts, catalog_marks_mandatory, floor_reasoning_config,
    is_disabled, is_disabled_effort, known_reasoning_floor, route_key,
};
use serde_json::Value;

fn fixtures() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/reasoning_floor.json");
    let text = fs::read_to_string(path)
        .expect("fixture exists; regenerate with gen_reasoning_floor_fixtures.py");
    serde_json::from_str(&text).expect("JSON")
}

fn opt_str(value: &Value) -> Option<String> {
    value.as_str().map(str::to_string)
}

fn facts(case: &Value) -> ReasoningFloorFacts {
    let given = &case["facts"];
    ReasoningFloorFacts {
        reasoning_config: given["reasoning_config"].clone(),
        provider: opt_str(&given["provider"]),
        base_url: opt_str(&given["base_url"]),
        model: opt_str(&given["model"]),
        floor_learned: given["floor_learned"].as_bool().unwrap_or(false),
        catalog_caps: if given["caps"].is_null() {
            None
        } else {
            Some(given["caps"].clone())
        },
    }
}

#[test]
fn route_key_parity() {
    for case in fixtures()["route_key"].as_array().expect("array") {
        let key = route_key(
            opt_str(&case["facts"]["provider"]).as_deref(),
            opt_str(&case["facts"]["base_url"]).as_deref(),
        );
        assert_eq!(
            key,
            case["expected"]["key"].as_str().expect("str"),
            "case={case}"
        );
    }
}

#[test]
fn config_parity() {
    for case in fixtures()["config"].as_array().expect("array") {
        let config = &case["facts"]["config"];
        let expected = &case["expected"];
        let context = format!("case={case}");
        assert_eq!(
            is_disabled(config),
            expected["is_disabled"].as_bool().expect("bool"),
            "{context}"
        );
        assert_eq!(
            floor_reasoning_config(config),
            expected["floored"],
            "{context}"
        );
    }
}

#[test]
fn effort_threshold_parity() {
    for case in fixtures()["effort_threshold"].as_array().expect("array") {
        let effort = case["facts"]["effort"].as_str().expect("str");
        assert_eq!(
            is_disabled_effort(Some(effort)),
            case["expected"]["disabled"].as_bool().expect("bool"),
            "case={case}"
        );
    }
}

#[test]
fn catalog_parity() {
    for case in fixtures()["catalog"].as_array().expect("array") {
        assert_eq!(
            catalog_marks_mandatory(&facts(case)),
            case["expected"]["mandatory"].as_bool().expect("bool"),
            "case={case}"
        );
    }
}

#[test]
fn known_floor_parity() {
    for case in fixtures()["known"].as_array().expect("array") {
        let got: FloorVerdict = known_reasoning_floor(&facts(case));
        let expected = &case["expected"];
        let verdict = expected["verdict"].as_str().expect("str");
        let context = format!("case={case}");
        assert_eq!(got.as_str(), verdict, "{context}");
        assert_eq!(got.config(), &expected["config"], "{context}");
        assert_eq!(
            got.lifts_floor(),
            verdict == "learned_floor" || verdict == "catalog_mandatory",
            "{context}"
        );
    }
}
