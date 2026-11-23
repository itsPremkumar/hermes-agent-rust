//! Byte-equal replay of the recorded auxiliary-health fixtures
//! (`migration/fixtures/auxiliary_health.json`, written by
//! `gen_auxiliary_health_fixtures.py`). Every impure fact is injected: no clock,
//! env, filesystem, config, network or credentials are touched.

use std::fs;
use std::path::PathBuf;

use hermes_providers::auxiliary_health::{
    HealthFacts, custom_health_base_url, fallback_candidate_quarantine_ttl, normalize_chain_label,
    unhealthy_cache_key,
};
use serde_json::Value;

fn fixtures() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/auxiliary_health.json");
    let text = fs::read_to_string(path)
        .expect("fixture exists; regenerate with gen_auxiliary_health_fixtures.py");
    serde_json::from_str(&text).expect("JSON")
}

fn health_facts(case: &Value) -> HealthFacts<'_> {
    let facts = &case["facts"];
    HealthFacts {
        provider: facts["provider"].as_str().unwrap_or(""),
        base_url: facts["base_url"].as_str(),
        home_key: facts["home_key"].as_str().unwrap_or(""),
        current_custom_base_url: facts["current_custom_base_url"].as_str().unwrap_or(""),
        resolves_to_custom: facts["resolves_to_custom"].as_bool().unwrap_or(false),
        named_custom_base_url: facts["named_custom_base_url"].as_str(),
        normalized_model: facts["normalized_model"].as_str(),
    }
}

fn string_array(value: &Value) -> Vec<String> {
    value
        .as_array()
        .expect("string array")
        .iter()
        .map(|entry| entry.as_str().expect("string").to_string())
        .collect()
}

#[test]
fn quarantine_ttl_parity() {
    for case in fixtures()["quarantine_ttl"].as_array().expect("array") {
        let reason = case["facts"]["reason"].as_str();
        let got = fallback_candidate_quarantine_ttl(reason);
        let expected = &case["expected"];
        let context = format!("case={case}");
        match expected["ttl"].as_f64() {
            Some(ttl) => assert_eq!(got, Some(ttl), "{context}"),
            None => assert!(got.is_none(), "{context}"),
        }
        let verdict = if got.is_some() {
            "transient"
        } else {
            "long_default"
        };
        assert_eq!(
            verdict,
            expected["verdict"].as_str().expect("str"),
            "{context}"
        );
    }
}

#[test]
fn chain_label_parity() {
    for case in fixtures()["chain_label"].as_array().expect("array") {
        let provider = case["facts"]["provider"].as_str().expect("str");
        assert_eq!(
            normalize_chain_label(provider),
            case["expected"]["label"].as_str().expect("str"),
            "case={case}"
        );
    }
}

#[test]
fn custom_base_url_parity() {
    for case in fixtures()["custom_base_url"].as_array().expect("array") {
        let facts = health_facts(case);
        assert_eq!(
            custom_health_base_url(&facts),
            case["expected"]["url"].as_str().expect("str"),
            "case={case}"
        );
    }
}

#[test]
fn unhealthy_cache_key_parity() {
    for case in fixtures()["unhealthy_cache_key"].as_array().expect("array") {
        let facts = health_facts(case);
        let key = unhealthy_cache_key(&facts);
        let expected = &case["expected"];
        let context = format!("case={case}");

        assert_eq!(key.to_parts(), string_array(&expected["key"]), "{context}");
        assert_eq!(
            key.verdict().as_str(),
            expected["verdict"].as_str().expect("str"),
            "{context}"
        );
        // The raw endpoint is classified by the same injected facts, and the
        // canonical endpoint is the one that lands in the key.
        assert_eq!(
            custom_health_base_url(&facts),
            expected["custom_base_url"].as_str().expect("str"),
            "{context}"
        );
        assert_eq!(
            key.endpoint.as_deref().unwrap_or(""),
            expected["endpoint"].as_str().expect("str"),
            "{context}"
        );
    }
}
