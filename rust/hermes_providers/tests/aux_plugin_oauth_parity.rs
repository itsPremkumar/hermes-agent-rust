//! Byte-equal replay of the recorded auxiliary plugin-oauth fixtures
//! (`migration/fixtures/aux_plugin_oauth.json`, written by
//! `gen_aux_plugin_oauth_fixtures.py`). Every impure fact is injected: no clock,
//! env, filesystem (beyond reading this fixture), network, config, credential
//! store or provider-plugin discovery is touched. Keys in the fixture are fake.

use std::fs;
use std::path::PathBuf;

use hermes_providers::aux_plugin_oauth::{
    ApiKeySource, OAuthFacts, client_resolved, configured_endpoint, effective_api_key_source,
    evaluate, normalize_api_key, resolve_base_url, selected_model,
};
use serde_json::Value;

fn fixtures() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/aux_plugin_oauth.json");
    let text = fs::read_to_string(path)
        .expect("fixture exists; regenerate with gen_aux_plugin_oauth_fixtures.py");
    serde_json::from_str(&text).expect("JSON")
}

fn facts_of<'a>(case: &'a Value) -> OAuthFacts<'a> {
    let facts = &case["facts"];
    OAuthFacts {
        provider: facts["provider"].as_str().expect("provider str"),
        explicit_api_key: &facts["explicit_api_key"],
        pool_runtime_api_key: facts["pool_runtime_api_key"].as_str(),
        explicit_base_url: facts["explicit_base_url"].as_str(),
        entry_runtime_base_url: facts["entry_runtime_base_url"].as_str(),
        configured_endpoint: facts["configured_endpoint"].as_str().unwrap_or(""),
        client_creation_ok: facts["client_creation_ok"].as_bool().expect("bool"),
        req_model: facts["req_model"].as_str(),
        aux_default_model: facts["aux_default_model"].as_str(),
        normalized_model: facts["normalized_model"].as_str(),
        route_ok: facts["route_ok"].as_bool().expect("bool"),
    }
}

#[test]
fn configured_endpoint_parity() {
    for case in fixtures()["configured_endpoint"].as_array().expect("array") {
        let facts = &case["facts"];
        let got = configured_endpoint(
            facts["configured_base_url"].as_str(),
            facts["profile_present"].as_bool().expect("bool"),
            facts["profile_inference_base_url"].as_str(),
        );
        assert_eq!(
            got,
            case["expected"]["endpoint"].as_str().expect("str"),
            "case={case}"
        );
    }
}

#[test]
fn api_key_source_parity() {
    for case in fixtures()["api_key_source"].as_array().expect("array") {
        let facts = &case["facts"];
        let got = effective_api_key_source(
            &facts["explicit_api_key"],
            facts["pool_runtime_api_key"].as_str(),
        );
        let context = format!("case={case}");
        assert_eq!(
            got.as_str(),
            case["expected"]["api_key_source"].as_str().expect("str"),
            "{context}"
        );
        // The normalizer is the building block of the source decision; assert
        // its port explicitly against the injected raw value too.
        let normalized = normalize_api_key(&facts["explicit_api_key"]);
        let expected_source = case["expected"]["api_key_source"].as_str().expect("str");
        if expected_source == "explicit" {
            assert!(!normalized.is_empty(), "{context}");
        }
    }
}

#[test]
fn base_url_parity() {
    for case in fixtures()["base_url"].as_array().expect("array") {
        let facts = &case["facts"];
        let got = resolve_base_url(
            facts["explicit_base_url"].as_str(),
            facts["entry_runtime_base_url"].as_str(),
            facts["configured_endpoint"].as_str().unwrap_or(""),
        );
        assert_eq!(
            got,
            case["expected"]["base_url"].as_str().expect("str"),
            "case={case}"
        );
    }
}

#[test]
fn selected_model_parity() {
    for case in fixtures()["selected_model"].as_array().expect("array") {
        let facts = &case["facts"];
        let got = selected_model(
            facts["req_model"].as_str(),
            facts["aux_default_model"].as_str(),
        );
        assert_eq!(
            got.as_deref(),
            case["expected"]["selected_model"].as_str(),
            "case={case}"
        );
    }
}

#[test]
fn client_resolved_parity() {
    for case in fixtures()["client_resolved"].as_array().expect("array") {
        let facts = &case["facts"];
        let source = effective_api_key_source(
            &facts["explicit_api_key"],
            facts["pool_runtime_api_key"].as_str(),
        );
        let got = client_resolved(source, facts["client_creation_ok"].as_bool().expect("bool"));
        assert_eq!(
            got,
            case["expected"]["client_resolved"].as_bool().expect("bool"),
            "case={case}"
        );
    }
}

#[test]
fn combined_verdict_parity() {
    for case in fixtures()["combined_verdict"].as_array().expect("array") {
        let input = facts_of(case);
        let got = evaluate(&input);
        let expected = &case["expected"];
        let context = format!("case={case}");
        assert_eq!(
            got.as_str(),
            expected["verdict"].as_str().expect("str"),
            "{context}"
        );
        assert_eq!(
            got.api_key_source,
            match expected["api_key_source"].as_str().expect("str") {
                "explicit" => ApiKeySource::Explicit,
                "pool" => ApiKeySource::Pool,
                _ => ApiKeySource::None,
            },
            "{context}"
        );
        assert_eq!(
            got.base_url,
            expected["base_url"].as_str().expect("str"),
            "{context}"
        );
        assert_eq!(
            got.client_resolved,
            expected["client_resolved"].as_bool().expect("bool"),
            "{context}"
        );
        assert_eq!(
            got.routed,
            expected["routed"].as_bool().expect("bool"),
            "{context}"
        );
        assert_eq!(
            got.model.as_deref(),
            expected["model"].as_str(),
            "{context}"
        );
    }
}
