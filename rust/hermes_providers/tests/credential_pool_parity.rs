//! Byte-equal replay of recorded Python credential-pool fixtures.

use std::fs;
use std::path::PathBuf;

use hermes_providers::{
    endpoint_serves, exhausted_ttl, is_manual_source, next_priority, norm_url,
    normalize_custom_pool_name, normalize_pool_auth_type, pool_strategy, retain_sources,
};
use serde_json::Value;

fn fixtures() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/credential_pool.json");
    let text = fs::read_to_string(path)
        .expect("fixture exists; regenerate with gen_credential_pool_fixtures.py");
    serde_json::from_str(&text).expect("JSON")
}

fn strings(values: &[Value]) -> Vec<String> {
    values
        .iter()
        .map(|v| v.as_str().unwrap_or("").to_string())
        .collect()
}

#[test]
fn auth_type_parity() {
    for case in fixtures()["auth_type"].as_array().expect("array") {
        let provider = case["provider"].as_str().expect("string");
        let token = case["token"].as_str();
        let auth_type = case["auth_type"].as_str();
        let expected = case["expected"].as_str().expect("string");
        assert_eq!(
            normalize_pool_auth_type(provider, token, auth_type),
            expected,
            "case={case}"
        );
    }
}

#[test]
fn source_and_priority_parity() {
    for case in fixtures()["manual_source"].as_array().expect("array") {
        assert_eq!(
            is_manual_source(case["source"].as_str()),
            case["expected"].as_bool().expect("bool"),
            "case={case}"
        );
    }
    for case in fixtures()["next_priority"].as_array().expect("array") {
        let priorities: Vec<i64> = case["priorities"]
            .as_array()
            .expect("array")
            .iter()
            .map(|v| v.as_i64().expect("int"))
            .collect();
        let expected = case["expected"].as_i64().expect("int");
        assert_eq!(next_priority(&priorities), expected, "case={case}");
    }
}

#[test]
fn normalization_parity() {
    for case in fixtures()["custom_name"].as_array().expect("array") {
        assert_eq!(
            normalize_custom_pool_name(case["name"].as_str().expect("string")),
            case["expected"].as_str().expect("string"),
            "case={case}"
        );
    }
    for case in fixtures()["norm_url"].as_array().expect("array") {
        assert_eq!(
            norm_url(&case["url"]),
            case["expected"].as_str().expect("string"),
            "case={case}"
        );
    }
}

#[test]
fn exhausted_ttl_parity() {
    for case in fixtures()["exhausted_ttl"].as_array().expect("array") {
        let code = case["error_code"].as_i64();
        let sole = case["sole"].as_bool().expect("bool");
        let reason = case["reason"].as_str();
        let expected = case["expected"].as_i64().expect("int");
        assert_eq!(exhausted_ttl(code, sole, reason), expected, "case={case}");
    }
}

#[test]
fn strategy_parity() {
    for case in fixtures()["pool_strategy"].as_array().expect("array") {
        let config = if case["config"].is_null() {
            None
        } else {
            Some(&case["config"])
        };
        let provider = case["provider"].as_str().expect("string");
        let expected = case["expected"].as_str().expect("string");
        assert_eq!(pool_strategy(config, provider), expected, "case={case}");
    }
}

#[test]
fn endpoint_serves_parity() {
    for case in fixtures()["endpoint_serves"].as_array().expect("array") {
        let entry = case["entry_url"].as_str();
        let runtime = case["runtime_override"].as_str();
        let session = case["session_url"].as_str();
        let expected = case["expected"].as_bool().expect("bool");
        assert_eq!(
            endpoint_serves(entry, runtime, session),
            expected,
            "case={case}"
        );
    }
}

#[test]
fn retain_sources_parity() {
    for case in fixtures()["retain_sources"].as_array().expect("array") {
        let sources = strings(case["sources"].as_array().expect("array"));
        let drop = strings(case["drop"].as_array().expect("array"));
        let expected = strings(case["expected"].as_array().expect("array"));
        let changed = case["changed"].as_bool().expect("bool");
        assert_eq!(
            retain_sources(&sources, &drop),
            (expected, changed),
            "case={case}"
        );
    }
}
