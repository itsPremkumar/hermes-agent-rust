//! Byte-equal replay of recorded Python provider-profile helper fixtures.
//!
//! Fixture source: `migration/gen_profile_helpers_fixtures.py` records the
//! pinned Python's results (ProviderProfile defaults + its pure hook seams)
//! into `migration/fixtures/profile_helpers.json`.

use std::fs;
use std::path::PathBuf;

use hermes_providers::profile_helpers::{
    GenericRules, ProfileFacts, api_mode_for_model, build_extra_body_for_session,
    effective_api_mode, generic_model_id, normalize_model_id, normalized_model_id,
    reasoning_payload, request_headers, request_headers_for_turn, streaming_fact,
    supports_health_check, supports_model_listing, supports_prompt_cache_key, supports_streaming,
    supports_vision,
};
use serde_json::Value;

fn fixtures() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/profile_helpers.json");
    let text = fs::read_to_string(path)
        .expect("fixture exists; regenerate with gen_profile_helpers_fixtures.py");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn str_field<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn bool_field(value: &Value, key: &str, default: bool) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn pairs(value: Option<&Value>) -> Vec<(String, String)> {
    value
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .filter_map(|(key, val)| val.as_str().map(|s| (key.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

fn facts_from_value(value: &Value) -> ProfileFacts {
    let mut profile = ProfileFacts::named(str_field(value, "name"));
    if let Some(mode) = value.get("api_mode").and_then(Value::as_str) {
        profile.api_mode = mode.to_string();
    }
    profile.model_api_modes = pairs(value.get("model_api_modes"));
    profile.model_id_aliases = pairs(value.get("model_id_aliases"));
    profile.header_shapes = pairs(value.get("header_shapes"));
    profile.attribution_shapes = pairs(value.get("attribution_shapes"));
    profile.supports_streaming = value.get("supports_streaming").and_then(Value::as_bool);
    profile.supports_vision = bool_field(value, "supports_vision", false);
    profile.supports_model_listing = bool_field(value, "supports_model_listing", true);
    profile.supports_prompt_cache_key = bool_field(value, "supports_prompt_cache_key", false);
    profile.supports_health_check = bool_field(value, "supports_health_check", true);
    profile.extra_body = value
        .get("extra_body")
        .cloned()
        .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
    profile.session_id_key = str_field(value, "session_id_key").to_string();
    profile.reasoning_template = value
        .get("reasoning_template")
        .cloned()
        .unwrap_or(Value::Null);
    let no_rules = Value::Null;
    let rules = value.get("generic_rules").unwrap_or(&no_rules);
    profile.generic_rules = GenericRules {
        strip_provider_prefix: bool_field(rules, "strip_provider_prefix", false),
        deepseek: bool_field(rules, "deepseek", false),
        dot_to_hyphen: bool_field(rules, "dot_to_hyphen", false),
        lowercase: bool_field(rules, "lowercase", false),
    };
    profile
}

#[test]
fn fixture_case_count_is_bounded() {
    let doc = fixtures();
    let cases = doc["cases"].as_array().expect("cases array");
    assert!(
        cases.len() >= 15 && cases.len() <= 25,
        "case count = {}",
        cases.len()
    );
}

#[test]
fn all_profile_helper_cases_replay_byte_equal() {
    let root = fixtures();
    let cases = root["cases"].as_array().expect("cases array");
    for case in cases {
        let id = str_field(case, "id");
        let profile_facts = &case["profile"];
        let profile = facts_from_value(profile_facts);
        let model = str_field(case, "model");
        let config = case.get("config").filter(|value| !value.is_null());
        let session_id = case.get("session_id").and_then(Value::as_str);
        let external_process = bool_field(profile_facts, "external_process", false);
        let expected = &case["expected"];

        assert_eq!(
            api_mode_for_model(&profile, model),
            expected["api_mode"].as_str(),
            "case={id}: api_mode_for_model"
        );
        assert_eq!(
            effective_api_mode(&profile, model),
            expected["effective_api_mode"].as_str().unwrap_or(""),
            "case={id}: effective_api_mode"
        );
        assert_eq!(
            normalize_model_id(&profile, model).as_deref(),
            expected["normalize_model_id"].as_str(),
            "case={id}: normalize_model_id"
        );
        assert_eq!(
            generic_model_id(&profile, model),
            expected["generic_model_id"].as_str().unwrap_or(""),
            "case={id}: generic_model_id"
        );
        assert_eq!(
            normalized_model_id(&profile, model),
            expected["normalized_model_id"].as_str().unwrap_or(""),
            "case={id}: normalized_model_id"
        );

        assert_eq!(
            streaming_fact(&profile),
            profile_facts
                .get("supports_streaming")
                .and_then(Value::as_bool),
            "case={id}: streaming fact tri-state"
        );
        assert_eq!(
            supports_streaming(&profile, external_process),
            expected["streaming"].as_bool().unwrap_or(false),
            "case={id}: supports_streaming"
        );
        assert_eq!(
            supports_vision(&profile),
            expected["supports_vision"].as_bool().unwrap_or(false),
            "case={id}: supports_vision"
        );
        assert_eq!(
            supports_model_listing(&profile),
            expected["supports_model_listing"]
                .as_bool()
                .unwrap_or(false),
            "case={id}: supports_model_listing"
        );
        assert_eq!(
            supports_prompt_cache_key(&profile),
            expected["supports_prompt_cache_key"]
                .as_bool()
                .unwrap_or(false),
            "case={id}: supports_prompt_cache_key"
        );
        assert_eq!(
            supports_health_check(&profile),
            expected["supports_health_check"].as_bool().unwrap_or(false),
            "case={id}: supports_health_check"
        );

        assert_eq!(
            reasoning_payload(&profile, config),
            expected
                .get("reasoning_payload")
                .filter(|v| !v.is_null())
                .cloned(),
            "case={id}: reasoning_payload"
        );
        assert_eq!(
            build_extra_body_for_session(&profile, session_id),
            expected["build_extra_body"].clone(),
            "case={id}: build_extra_body"
        );
        assert_eq!(
            request_headers(&profile),
            expected["request_headers"].clone(),
            "case={id}: request_headers"
        );
        assert_eq!(
            request_headers_for_turn(&profile, true),
            expected["request_headers_attributed"].clone(),
            "case={id}: request_headers (attributed)"
        );
    }
}

#[test]
fn crate_root_reexports_are_usable() {
    let profile = hermes_providers::ProfileFacts::named("openai");
    assert_eq!(
        hermes_providers::effective_api_mode(&profile, "gpt-5.4"),
        "chat_completions"
    );
}
