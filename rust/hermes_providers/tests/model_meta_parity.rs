//! Byte-equal replay of recorded Python model-metadata fixtures.
//!
//! Fixture source: `migration/gen_model_meta_fixtures.py` records the pinned
//! Python's results into `migration/fixtures/model_meta.json`.

use std::fs;
use std::path::PathBuf;

use hermes_providers::{
    context_length_for, estimate_tokens_rough, is_fast_mode_model, model_family, reasoning_capable,
    vision_capable,
};
use serde_json::Value;

fn fixtures() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../migration/fixtures/model_meta.json");
    let text = fs::read_to_string(path)
        .expect("fixture file exists; regenerate with gen_model_meta_fixtures.py");
    serde_json::from_str(&text).expect("fixture is JSON")
}

#[test]
fn context_length_parity() {
    for case in fixtures()["context_length"].as_array().expect("array") {
        let model = case["model"].as_str().expect("model string");
        let expected = case["expected"].as_i64();
        assert_eq!(context_length_for(model), expected, "case={case}");
    }
}

#[test]
fn family_parity() {
    for case in fixtures()["family"].as_array().expect("array") {
        let model = case["model"].as_str().expect("model string");
        let expected = case["expected"].as_str().expect("family string");
        assert_eq!(model_family(model).as_str(), expected, "case={case}");
    }
}

#[test]
fn fast_mode_parity() {
    for case in fixtures()["fast_mode"].as_array().expect("array") {
        let model = case["model"].as_str().expect("model string");
        let expected = case["expected"].as_bool().expect("bool");
        assert_eq!(is_fast_mode_model(Some(model)), expected, "case={case}");
    }
}

#[test]
fn capability_parity() {
    for case in fixtures()["capability"].as_array().expect("array") {
        let model = case["model"].as_str().expect("model string");
        let reasoning = case["reasoning"].as_bool().expect("bool");
        let vision = case["vision"].as_bool().expect("bool");
        assert_eq!(reasoning_capable(model), reasoning, "case={case}");
        assert_eq!(vision_capable(model), vision, "case={case}");
    }
}

#[test]
fn tokens_parity() {
    for case in fixtures()["tokens"].as_array().expect("array") {
        let text = case["text"].as_str().expect("text string");
        let expected = case["expected"].as_i64().expect("integer");
        assert_eq!(estimate_tokens_rough(text), expected, "case={case}");
    }
}
