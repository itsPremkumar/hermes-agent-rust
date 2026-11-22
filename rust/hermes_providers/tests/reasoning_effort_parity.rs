//! Byte-equal replay of recorded Python reasoning-effort fixtures.
//!
//! Fixture source: `migration/gen_reasoning_effort_fixtures.py` records the pinned
//! Python's results into `migration/fixtures/reasoning_effort.json`.

use std::fs;
use std::path::PathBuf;

use hermes_providers::{
    ReasoningFacts, clamp_effort, clamp_reasoning_config, codex_supported_efforts,
    dashscope_preserve_thinking_extras, effort_for_model, generic_nested_reasoning,
    kimi_supported_efforts, normalize_effort, ox_alpha_reasoning_extras, requested_effort,
    supports_effort, thinking_toggle_extras, tokenhub_effort,
};
use serde_json::Value;

fn fixtures() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/reasoning_effort.json");
    let text = fs::read_to_string(path)
        .expect("fixture file exists; regenerate with gen_reasoning_effort_fixtures.py");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn str_array(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .expect("array")
        .iter()
        .map(|v| v.as_str().expect("string"))
        .collect()
}

fn overrides(value: &Value) -> Vec<(&str, &str)> {
    value
        .as_object()
        .expect("overrides object")
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str().expect("string")))
        .collect()
}

fn facts(case: &Value) -> ReasoningFacts {
    ReasoningFacts {
        provider: case["provider"].as_str().map(str::to_string),
        api_mode: case["api_mode"].as_str().map(str::to_string),
        managed_local_efforts: case["managed_local"].as_array().map(|a| {
            a.iter()
                .map(|v| v.as_str().expect("string").to_string())
                .collect()
        }),
    }
}

#[test]
fn normalize_parity() {
    for case in fixtures()["normalize"].as_array().expect("array") {
        let value = case["value"].as_str();
        let expected = case["expected"].as_str();
        assert_eq!(normalize_effort(value).as_deref(), expected, "case={case}");
    }
}

#[test]
fn clamp_parity() {
    for case in fixtures()["clamp"].as_array().expect("array") {
        let effort = case["effort"].as_str();
        let supported = str_array(&case["supported"]);
        let ov = overrides(&case["overrides"]);
        let expected = case["expected"].as_str().expect("string");
        assert_eq!(
            clamp_effort(effort, Some(&supported), Some(&ov)).as_deref(),
            Some(expected),
            "case={case}"
        );
    }
}

#[test]
fn model_efforts_parity() {
    for case in fixtures()["model_efforts"].as_array().expect("array") {
        let model = case["model"].as_str();
        let expected = str_array(&case["expected"]);
        let actual = match case["kind"].as_str().expect("kind") {
            "codex" => codex_supported_efforts(model),
            "kimi" => kimi_supported_efforts(model),
            other => panic!("unknown kind {other}"),
        };
        let actual_refs: Vec<&str> = actual.iter().map(|s| s.as_str()).collect();
        assert_eq!(actual_refs, expected, "case={case}");
    }
}

#[test]
fn route_parity() {
    for case in fixtures()["route"].as_array().expect("array") {
        let model = case["model"].as_str();
        let injected = facts(case);
        let actual = effort_for_model(model, &injected);
        let actual_refs: Vec<&str> = actual.iter().map(|s| s.as_str()).collect();
        assert_eq!(actual_refs, str_array(&case["expected"]), "case={case}");
    }
}

#[test]
fn supports_parity() {
    for case in fixtures()["supports"].as_array().expect("array") {
        let model = case["model"].as_str();
        let effort = case["effort"].as_str();
        let injected = facts(case);
        let expected = case["expected"].as_bool().expect("bool");
        assert_eq!(
            supports_effort(model, effort, &injected),
            expected,
            "case={case}"
        );
    }
}

#[test]
fn requested_parity() {
    for case in fixtures()["requested"].as_array().expect("array") {
        let config = &case["config"];
        let expected = case["expected"].as_str();
        assert_eq!(
            requested_effort(Some(config)).as_deref(),
            expected,
            "case={case}"
        );
    }
}

#[test]
fn tokenhub_parity() {
    for case in fixtures()["tokenhub"].as_array().expect("array") {
        let requested = case["requested"].as_str();
        let expected = case["expected"].as_str().expect("string");
        assert_eq!(tokenhub_effort(requested), expected, "case={case}");
    }
}

#[test]
fn generic_nested_parity() {
    for case in fixtures()["generic_nested"].as_array().expect("array") {
        let expected = case["expected"].clone();
        assert_eq!(
            generic_nested_reasoning(Some(&case["config"])),
            expected,
            "case={case}"
        );
    }
}

#[test]
fn clamp_config_parity() {
    for case in fixtures()["clamp_config"].as_array().expect("array") {
        let supported = str_array(&case["supported"]);
        let expected = case["expected"].clone();
        assert_eq!(
            clamp_reasoning_config(Some(&case["config"]), &supported),
            expected,
            "case={case}"
        );
    }
}

#[test]
fn thinking_toggle_parity() {
    for case in fixtures()["thinking_toggle"].as_array().expect("array") {
        let efforts = str_array(&case["efforts"]);
        let ov = overrides(&case["overrides"]);
        let always = case["always_emit_toggle"].as_bool().expect("bool");
        let (extra_body, top_level) =
            thinking_toggle_extras(Some(&case["config"]), &efforts, Some(&ov), always);
        assert_eq!(extra_body, case["extra_body"].clone(), "case={case}");
        assert_eq!(top_level, case["top_level"].clone(), "case={case}");
    }
}

#[test]
fn dashscope_parity() {
    for case in fixtures()["dashscope"].as_array().expect("array") {
        let expected = case["expected"].clone();
        assert_eq!(
            dashscope_preserve_thinking_extras(case["model"].as_str()),
            expected,
            "case={case}"
        );
    }
}

#[test]
fn ox_alpha_parity() {
    for case in fixtures()["ox_alpha"].as_array().expect("array") {
        let (extra_body, top_level) =
            ox_alpha_reasoning_extras(Some(&case["config"]), case["model"].as_str());
        assert_eq!(extra_body, case["extra_body"].clone(), "case={case}");
        assert_eq!(top_level, case["top_level"].clone(), "case={case}");
    }
}
