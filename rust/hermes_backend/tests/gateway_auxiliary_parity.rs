// Byte-for-byte replay of the pure auxiliary-client / fallback-chain decision
// core against the fixture recorded by
// `migration/gen_gateway_auxiliary_fixtures.py` from the real Python sources
// (ast-pinned constants + a deterministic mirror).
//
// The test reads only the committed fixture. It never reads env, config, a
// catalog, auth.json, .env, the clock, a store, a socket or a secret value.
// Every credential in a fixture is opaque presence/auth-type metadata and every
// verdict is checked to contain no secret carrier field.
//
// Wiring note: this test needs `pub mod gateway_auxiliary;` in
// `rust/hermes_backend/src/lib.rs` (added by the integrating parent).

use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_auxiliary::{AuxiliaryFacts, decide};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_auxiliary.json");
    let text = fs::read_to_string(&path).expect("gateway_auxiliary fixture exists");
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

// Recursively assert no verdict field is named after a secret value carrier.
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
                            | "api_key_value"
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
    assert_eq!(doc["schema"].as_str(), Some("hermes-gateway-auxiliary-v1"));
    assert_eq!(cases(&doc).len(), 52);
    assert!(
        doc["partial"]
            .as_str()
            .unwrap_or("")
            .contains("no env/fs/clock/catalog")
    );
    assert_eq!(doc["constants"]["default_aux_timeout"].as_f64(), Some(30.0));
    assert_eq!(
        doc["constants"]["compression_timeout_floor"].as_f64(),
        Some(300.0)
    );
    assert_eq!(
        doc["constants"]["minimum_context_length"].as_i64(),
        Some(64000)
    );

    for case in cases(&doc) {
        let id = case["id"].as_str().expect("case id");
        let facts: AuxiliaryFacts = serde_json::from_value(case["facts"].clone())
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

    for id in [
        "fail_closed_unbound_profile",
        "fail_closed_unbound_profile_vision",
    ] {
        let case = find_case(&doc, id);
        let expected = &case["expected"];
        assert_eq!(expected["verdict"].as_str(), Some("refused"), "{id}");
        assert_eq!(expected["reason"].as_str(), Some("unbound_profile"), "{id}");
        assert_eq!(expected["fail_closed"].as_bool(), Some(true), "{id}");
        assert_eq!(
            expected["relay"]["decision"].as_str(),
            Some("unbound_context"),
            "{id}"
        );
        assert_eq!(expected["relay"]["call_role"].as_str(), Some(""), "{id}");
    }

    let missing = &find_case(&doc, "auth_missing_credential_refused")["expected"];
    assert_eq!(missing["reason"].as_str(), Some("missing_credentials"));
    assert_eq!(missing["auth_mode"].as_str(), Some("none"));
    assert_eq!(missing["provider"].as_str(), Some(""));
    let invalid = &find_case(&doc, "auth_invalid_credential_refused")["expected"];
    assert_eq!(invalid["reason"].as_str(), Some("missing_credentials"));
    let unsupported = &find_case(&doc, "auth_unsupported_type_refused")["expected"];
    assert_eq!(
        unsupported["reason"].as_str(),
        Some("unsupported_auth_type")
    );
    let gated = &find_case(&doc, "discovery_not_allowed_with_main_provider")["expected"];
    assert_eq!(gated["reason"].as_str(), Some("discovery_not_allowed"));
    let exhausted = &find_case(&doc, "discovery_exhausted_refused")["expected"];
    assert_eq!(exhausted["reason"].as_str(), Some("no_provider_available"));
}

#[test]
fn fallback_order_and_skip_reasons_are_deterministic() {
    let doc = fixture();
    let auth = &find_case(&doc, "fallback_auth_skips_same_provider")["expected"];
    assert_eq!(auth["verdict"].as_str(), Some("fallback"));
    let order = auth["fallback_order"].as_array().expect("fallback order");
    assert_eq!(order.len(), 1);
    assert_eq!(order[0].as_str(), Some("anthropic/claude-opus-5"));
    let skips = auth["skips"].as_array().expect("skips");
    assert!(skips.iter().any(|skip| {
        skip["reason"].as_str() == Some("same_provider_auth")
            && skip["label"].as_str() == Some("fallback_chain[0](openai)")
    }));

    let sorted = &find_case(&doc, "fallback_order_deterministic")["expected"];
    let order = sorted["fallback_order"].as_array().expect("fallback order");
    assert_eq!(
        order
            .iter()
            .map(|value| value.as_str().unwrap_or(""))
            .collect::<Vec<_>>(),
        vec![
            "anthropic/claude-opus-5",
            "openai/gpt-5.4",
            "gemini/gemini-3.6-flash",
        ]
    );

    let compression = &find_case(&doc, "fallback_compression_context_floor")["expected"];
    let skips = compression["skips"].as_array().expect("skips");
    assert!(
        skips
            .iter()
            .any(|skip| skip["reason"].as_str() == Some("context_too_small"))
    );

    let repeated = &find_case(&doc, "fallback_repeated_lane")["expected"];
    let skips = repeated["skips"].as_array().expect("skips");
    assert!(
        skips
            .iter()
            .any(|skip| skip["reason"].as_str() == Some("repeated_lane"))
    );

    let limited = &find_case(&doc, "fallback_limit_caps_order")["expected"];
    assert_eq!(limited["fallback_order"].as_array().map(Vec::len), Some(1));
}

#[test]
fn relay_funnel_matches_the_pinned_facts() {
    let doc = fixture();
    let owned = &find_case(&doc, "relay_owns_default_platform")["expected"]["relay"];
    assert_eq!(owned["decision"].as_str(), Some("relay_owns_platform"));
    assert_eq!(owned["operation"].as_str(), Some("openai.chat_completions"));
    assert_eq!(owned["call_role"].as_str(), Some("auxiliary:compression"));

    let optout = &find_case(&doc, "relay_direct_optout")["expected"]["relay"];
    assert_eq!(optout["decision"].as_str(), Some("direct_allowed"));
    let local = &find_case(&doc, "relay_local_never_fronted")["expected"]["relay"];
    assert_eq!(local["decision"].as_str(), Some("direct_allowed"));
    let fronted = &find_case(&doc, "relay_fronted_platform")["expected"]["relay"];
    assert_eq!(fronted["decision"].as_str(), Some("relay_owns_platform"));
    let unavailable = &find_case(&doc, "relay_operation_unavailable")["expected"]["relay"];
    assert_eq!(
        unavailable["decision"].as_str(),
        Some("relay_operation_unavailable")
    );
    let unbound = &find_case(&doc, "relay_unbound_context")["expected"]["relay"];
    assert_eq!(unbound["decision"].as_str(), Some("unbound_context"));
    assert_eq!(unbound["call_role"].as_str(), Some(""));
}

#[test]
fn timeout_budget_and_retry_caps_match() {
    let doc = fixture();
    let caps = &find_case(&doc, "caps_compression_floor")["expected"]["sequence"];
    assert_eq!(caps["effective_timeout"].as_f64(), Some(300.0));
    assert_eq!(caps["no_progress_timeout"].as_f64(), Some(120.0));
    assert_eq!(caps["max_concurrency"].as_i64(), Some(4));
    assert_eq!(caps["transient_retries"].as_i64(), Some(6));
    assert_eq!(caps["stream_ceiling"].as_f64(), Some(1200.0));

    let explicit = &find_case(&doc, "caps_explicit_timeout_wins")["expected"]["sequence"];
    assert_eq!(explicit["effective_timeout"].as_f64(), Some(45.0));
    assert_eq!(explicit["transient_retries"].as_i64(), Some(0));
    let bools = &find_case(&doc, "caps_bool_timeout_rejected")["expected"]["sequence"];
    assert_eq!(bools["effective_timeout"].as_f64(), Some(30.0));
    assert_eq!(bools["no_progress_timeout"].as_f64(), Some(60.0));
    assert!(bools["max_concurrency"].is_null());
    let vision = &find_case(&doc, "caps_vision_no_concurrency")["expected"]["sequence"];
    assert!(vision["max_concurrency"].is_null());

    let skipped = &find_case(&doc, "retry_critical_timeout_skipped")["expected"];
    assert_eq!(skipped["same_provider_retry"].as_bool(), Some(false));
    let kept = &find_case(&doc, "retry_no_progress_carveout")["expected"];
    assert_eq!(kept["same_provider_retry"].as_bool(), Some(true));
}

#[test]
fn task_classification_and_route_selection_are_stable() {
    let doc = fixture();
    let by_id = |id: &str| &find_case(&doc, id)["expected"];
    assert_eq!(
        by_id("class_compression")["task_class"].as_str(),
        Some("compression")
    );
    assert_eq!(by_id("class_vision")["task_class"].as_str(), Some("vision"));
    assert_eq!(
        by_id("class_fast_title_opt_in")["task_class"].as_str(),
        Some("fast")
    );
    assert_eq!(
        by_id("class_fast_title_opt_in")["model"].as_str(),
        Some("gpt-5.5")
    );
    assert_eq!(
        by_id("class_fast_title_opt_out")["task_class"].as_str(),
        Some("critical")
    );
    assert_eq!(by_id("class_moa")["task_class"].as_str(), Some("moa"));
    assert_eq!(
        by_id("class_general")["task_class"].as_str(),
        Some("general")
    );

    assert_eq!(
        by_id("route_explicit_wins")["provider"].as_str(),
        Some("anthropic")
    );
    assert_eq!(
        by_id("route_base_url_becomes_custom")["provider"].as_str(),
        Some("custom")
    );
    assert_eq!(
        by_id("route_anthropic_endpoint_mode")["api_mode"].as_str(),
        Some("anthropic_messages")
    );
    assert_eq!(
        by_id("route_api_mode_alias_responses")["api_mode"].as_str(),
        Some("codex_responses")
    );
    assert_eq!(
        by_id("discovery_first_available")["selected_label"].as_str(),
        Some("discovery(openrouter)")
    );
    assert_eq!(
        by_id("discovery_first_available")["auth_mode"].as_str(),
        Some("api_key")
    );
}
