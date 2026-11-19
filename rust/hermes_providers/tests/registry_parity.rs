//! Byte-equal replay of recorded Python provider-registry fixtures.

use std::fs;
use std::path::PathBuf;

use hermes_providers::{ProviderProfile, Registry};
use serde_json::Value;

fn fixtures() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/provider_registry.json");
    let text = fs::read_to_string(path)
        .expect("fixture exists; regenerate with gen_provider_registry_fixtures.py");
    serde_json::from_str(&text).expect("JSON")
}

fn registry() -> Registry {
    let mut r = Registry::new();
    let mut openai = ProviderProfile::new("openai");
    openai.aliases = vec!["oai".to_string(), "openai-completions".to_string()];
    openai.hostnames = vec!["api.openai.com".to_string()];
    r.register(openai, "bundled", false);

    let mut anthropic = ProviderProfile::new("anthropic");
    anthropic.aliases = vec!["anthropic-messages".to_string()];
    anthropic.hostnames = vec!["api.anthropic.com".to_string()];
    r.register(anthropic, "bundled", false);

    r.register(ProviderProfile::new("custom"), "bundled", false);

    let mut nvidia = ProviderProfile::new("nvidia");
    nvidia.aliases = vec!["nvidia-nim".to_string()];
    nvidia.hostnames = vec!["api.nvidia.com".to_string(), "build.nvidia.com".to_string()];
    r.register(nvidia, "bundled", false);

    let mut user_openai = ProviderProfile::new("openai");
    user_openai.aliases = vec!["oai".to_string()];
    user_openai.hostnames = vec!["my.openai.local".to_string()];
    r.register(user_openai, "user", true);
    r
}

#[test]
fn lookup_parity() {
    let r = registry();
    for case in fixtures()["lookup"].as_array().expect("array") {
        let name = case["name"].as_str().expect("string");
        let named_custom = name == "my-custom";
        let expected = case["expected"].as_str();
        assert_eq!(r.lookup(name, named_custom), expected, "case={case}");
    }
}

#[test]
fn source_parity() {
    let r = registry();
    for case in fixtures()["sources"].as_array().expect("array") {
        let name = case["name"].as_str().expect("string");
        let expected = case["expected"].as_str();
        assert_eq!(r.provider_source(name), expected, "case={case}");
    }
}

#[test]
fn list_order_parity() {
    let data = fixtures();
    let expected: Vec<String> = data["list_order"]
        .as_array()
        .expect("array")
        .iter()
        .map(|v| v.as_str().expect("string").to_string())
        .collect();
    let actual: Vec<String> = registry()
        .list_providers()
        .into_iter()
        .map(str::to_string)
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn host_match_parity() {
    let r = registry();
    for case in fixtures()["host_match"].as_array().expect("array") {
        let url = case["url"].as_str().expect("string");
        let metadata = case["metadata"].as_bool().expect("bool");
        let expected = case["expected"].as_str();
        assert_eq!(r.profile_for_host(url, metadata), expected, "case={case}");
    }
}

#[test]
fn host_claim_parity() {
    for case in fixtures()["host_claims"].as_array().expect("array") {
        let host = case["host"].as_str().expect("string");
        let claimed = case["claimed"].as_str().expect("string");
        let expected = case["expected"].as_bool().expect("bool");
        assert_eq!(
            Registry::host_claims(host, claimed),
            expected,
            "case={case}"
        );
    }
}
