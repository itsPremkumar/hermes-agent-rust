//! Byte-equal replay of recorded Python Entra-identity decision fixtures.
//!
//! Fixture source: `migration/gen_azure_identity_fixtures.py` records the
//! pinned Python's verdicts into `migration/fixtures/azure_identity.json`
//! with every impure seam injected. The Rust module must produce the same
//! verdict from the same facts.

use std::fs;
use std::path::PathBuf;

use hermes_providers::azure_identity::{IdentityFacts, evaluate};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/azure_identity.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "fixture missing at {}: {e}; regenerate with gen_azure_identity_fixtures.py",
            path.display()
        )
    });
    serde_json::from_str(&text).expect("fixture is JSON")
}

#[test]
fn azure_identity_verdict_parity() {
    let cases = fixture();
    let cases = cases.as_array().expect("fixture is an array");
    for case in cases {
        let name = case["name"].as_str().expect("case name");
        let facts = IdentityFacts::from_facts(&case["facts"]);
        let expected = case.get("expected").expect("case expected");
        assert_eq!(evaluate(&facts).as_json(), *expected, "case={name}");
    }
}

#[test]
fn fixture_contains_all_decision_areas() {
    let cases = fixture();
    let cases = cases.as_array().expect("fixture is an array");
    assert!((15..=25).contains(&cases.len()));
    let names: Vec<&str> = cases
        .iter()
        .map(|case| case["name"].as_str().expect("case name"))
        .collect();
    let expected = [
        "config_from_dict_custom_scope",
        "config_from_dict_default_scope",
        "config_from_dict_no_scope",
        "resolve_config_object_wins",
        "resolve_config_kwarg",
        "credential_client_secret",
        "credential_workload_identity",
        "credential_managed_identity",
        "credential_refused_under_multiplex",
        "credential_default_chain_with_browser_kept",
        "credential_tenant_without_secret_falls_through",
        "route_unscoped",
        "route_scoped",
        "install_missing_strict",
        "install_lazy_fails",
        "probe_timeout",
        "probe_error",
        "describe_env_sources",
        "describe_install_failure",
        "token_provider_callable",
        "token_provider_string_key",
        "bearer_empty_provider",
        "headers_strip_all",
        "headers_inject_bearer",
        "headers_inject_api_key",
    ];
    assert_eq!(names, expected);
}
