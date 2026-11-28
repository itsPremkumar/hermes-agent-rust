//! Byte-for-byte replay of the pure provider-routing / failover / media decision
//! core against the fixture recorded by `migration/gen_gateway_provider_routes_fixtures.py`
//! from the real Python sources (ast-pinned constants + a deterministic mirror).
//!
//! The test reads only the committed fixture. It never reads env, config, a
//! catalog, auth.json, .env, the clock, a store, a socket or a secret value.
//! Every credential in a fixture is opaque presence/auth-type metadata and every
//! verdict is checked to contain no secret carrier field.

use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_provider_routes::{RouteFacts, decide};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_provider_routes.json");
    let text = fs::read_to_string(&path).expect("gateway_provider_routes fixture exists");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn cases(doc: &Value) -> &[Value] {
    doc["cases"].as_array().expect("cases array")
}

fn find_case<'a>(doc: &'a Value, id: &str) -> &'a Value {
    cases(doc)
        .iter()
        .find(|case| case["id"].as_str() == Some(id))
        .unwrap_or_else(|| panic!("case {id} exists"))
}

/// Recursively assert no verdict field is named after a secret value carrier.
fn assert_no_secret_carriers(value: &Value, id: &str) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                let key = key.as_str();
                assert!(
                    !matches!(
                        key,
                        "access_token"
                            | "refresh_token"
                            | "token"
                            | "api_key"
                            | "password"
                            | "client_secret"
                            | "secret_value"
                            | "credential"
                    ),
                    "verdict field {key} carries secret material in {id}"
                );
                assert_no_secret_carriers(child, id);
            }
        }
        Value::Array(items) => {
            for child in items {
                assert_no_secret_carriers(child, id);
            }
        }
        _ => {}
    }
}

#[test]
fn replay_every_recorded_case_byte_exact() {
    let doc = fixture();
    assert_eq!(
        doc["schema"].as_str(),
        Some("hermes-gateway-provider-routes-v1")
    );
    assert_eq!(cases(&doc).len(), 57);
    assert!(
        doc["partial"]
            .as_str()
            .unwrap_or("")
            .contains("no env/fs/clock/catalog")
    );
    assert_eq!(
        doc["constants"]["default_api_mode"].as_str(),
        Some("chat_completions")
    );
    assert_eq!(
        doc["constants"]["default_auth_type"].as_str(),
        Some("api_key")
    );
    assert_eq!(doc["constants"]["outbound_image_limit"].as_i64(), Some(20));
    assert_eq!(
        doc["constants"]["image_save_cap_bytes"].as_u64(),
        Some(25 * 1024 * 1024)
    );
    assert_eq!(
        doc["constants"]["video_save_cap_bytes"].as_u64(),
        Some(200 * 1024 * 1024)
    );

    for case in cases(&doc) {
        let id = case["id"].as_str().expect("case id");
        let facts: RouteFacts = serde_json::from_value(case["facts"].clone())
            .unwrap_or_else(|err| panic!("facts {id}: {err}"));
        let got = serde_json::to_value(decide(&facts)).expect("verdict serializes");
        assert_eq!(got, case["expected"], "verdict for {id}");
        // A pure core: replaying the same facts twice is identical.
        assert_eq!(
            serde_json::to_value(decide(&facts)).expect("verdict serializes"),
            got,
            "determinism for {id}"
        );
    }
}

#[test]
fn no_verdict_ever_contains_a_secret_carrier() {
    let doc = fixture();
    for case in cases(&doc) {
        let id = case["id"].as_str().expect("case id");
        assert_no_secret_carriers(&case["expected"], id);
    }
}

#[test]
fn fail_closed_decisions_are_recorded() {
    let doc = fixture();

    let empty = &find_case(&doc, "route_empty_model_refused")["expected"];
    assert_eq!(empty["verdict"].as_str(), Some("refused"));
    assert_eq!(empty["reason"].as_str(), Some("unknown_model"));
    assert_eq!(empty["auth_mode"].as_str(), Some("none"));

    let unknown = &find_case(&doc, "route_unknown_provider_refused")["expected"];
    assert_eq!(unknown["reason"].as_str(), Some("unknown_provider"));

    let missing = &find_case(&doc, "auth_missing_credentials_refused")["expected"];
    assert_eq!(missing["reason"].as_str(), Some("missing_credentials"));
    assert_eq!(missing["auth_mode"].as_str(), Some("none"));

    let media = &find_case(&doc, "media_image_over_save_cap")["expected"];
    assert_eq!(media["media"]["eligibility"].as_str(), Some("refused"));
    assert_eq!(media["media"]["reason"].as_str(), Some("over_cap"));
}

#[test]
fn host_mandate_uses_exact_hostname_not_substring() {
    let doc = fixture();
    let official = &find_case(&doc, "route_host_mandated_openai_responses")["expected"];
    assert_eq!(official["api_mode"].as_str(), Some("codex_responses"));
    let subdomain = &find_case(&doc, "route_host_mandated_openai_subdomain")["expected"];
    assert_eq!(subdomain["api_mode"].as_str(), Some("codex_responses"));
    let lookalike = &find_case(&doc, "route_lookalike_host_not_mandated")["expected"];
    assert_eq!(lookalike["api_mode"].as_str(), Some("chat_completions"));
}

#[test]
fn failover_and_fallback_ordering_are_deterministic() {
    let doc = fixture();
    let auth = &find_case(&doc, "failover_auth_skips_same_provider")["expected"];
    assert_eq!(auth["failover"]["class"].as_str(), Some("rotate"));
    let order = auth["fallback_order"].as_array().expect("fallback order");
    assert_eq!(order.len(), 1);
    assert_eq!(order[0].as_str(), Some("anthropic/claude-opus-5"));

    let sorted = &find_case(&doc, "failover_ordering_deterministic")["expected"];
    let order = sorted["fallback_order"].as_array().expect("fallback order");
    assert_eq!(
        order
            .iter()
            .map(|v| v.as_str().unwrap_or(""))
            .collect::<Vec<_>>(),
        vec![
            "anthropic/claude-opus-5",
            "openai/gpt-5.4",
            "gemini/gemini-2.5-pro",
        ]
    );
}

#[test]
fn relay_and_endpoint_policy_match_the_pinned_facts() {
    let doc = fixture();
    let relay = &find_case(&doc, "relay_owns_default_platform")["expected"];
    assert_eq!(
        relay["relay"]["decision"].as_str(),
        Some("relay_owns_platform")
    );
    assert_eq!(
        relay["relay"]["operation"].as_str(),
        Some("openai.chat_completions")
    );
    let optout = &find_case(&doc, "relay_optout_direct_allowed")["expected"];
    assert_eq!(optout["relay"]["decision"].as_str(), Some("direct_allowed"));
    let cross = &find_case(&doc, "endpoint_proxy_and_cross_origin")["expected"];
    assert_eq!(
        cross["endpoint"]["proxy"].as_str(),
        Some("preserve_installed")
    );
    assert_eq!(
        cross["endpoint"]["origin"].as_str(),
        Some("sanitize_cross_origin_headers")
    );
}
