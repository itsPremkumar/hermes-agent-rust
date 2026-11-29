// Byte-for-byte replay of the pure OpenAI-compatible API-server decision core
// against the fixture recorded by `migration/gen_gateway_api_server_fixtures.py`
// from the real Python sources (ast-pinned constants + a deterministic mirror).
//
// The test reads only the committed fixture. It never reads env, config, a
// catalog, auth.json, .env, the clock, a store, a socket or a secret value.
// Every credential in a fixture is opaque presence/match metadata and every
// verdict is checked to contain no secret carrier field.
//
// Wiring note: this test needs `pub mod gateway_api_server;` in
// `rust/hermes_backend/src/lib.rs` (added by the integrating parent).

use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_api_server::{ApiServerFacts, decide};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_api_server.json");
    let text = fs::read_to_string(&path).expect("gateway_api_server fixture exists");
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

fn expected<'a>(doc: &'a Value, id: &str) -> &'a Value {
    &find_case(doc, id)["expected"]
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
                            | "api_key_value"
                            | "password"
                            | "client_secret"
                            | "secret_value"
                            | "credential"
                            | "bearer"
                            | "authorization"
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
    assert_eq!(doc["schema"].as_str(), Some("hermes-gateway-api-server-v1"));
    assert_eq!(cases(&doc).len(), 74);
    assert!(
        doc["partial"]
            .as_str()
            .unwrap_or("")
            .contains("no env/fs/clock/catalog")
    );
    assert!(
        doc["source"]
            .as_array()
            .expect("source array")
            .iter()
            .any(|src| src
                .as_str()
                .unwrap_or("")
                .contains("reused, not duplicated"))
    );

    let constants = &doc["constants"];
    assert_eq!(constants["default_host"].as_str(), Some("127.0.0.1"));
    assert_eq!(constants["default_port"].as_i64(), Some(8642));
    assert_eq!(constants["max_request_bytes"].as_i64(), Some(10_000_000));
    assert_eq!(constants["sse_keepalive_seconds"].as_f64(), Some(10.0));
    assert_eq!(constants["route_count"].as_i64(), Some(31));
    assert_eq!(
        constants["usage_token_keys"].as_array().map(Vec::len),
        Some(3)
    );
    assert_eq!(constants["default_profile_handle"].as_str(), Some("hermes"));
    assert_eq!(
        constants["relay_unauthorized_close_code"].as_i64(),
        Some(4401)
    );

    for case in cases(&doc) {
        let id = case["id"].as_str().expect("case id");
        let facts: ApiServerFacts = serde_json::from_value(case["facts"].clone())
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
fn route_and_prefix_resolution_are_recorded() {
    let doc = fixture();
    let chat = expected(&doc, "route_chat_completions");
    assert_eq!(chat["route"]["name"].as_str(), Some("chat_completions"));
    assert_eq!(chat["route"]["auth_surface"].as_str(), Some("api_key"));
    assert!(chat["route"]["method_ok"].as_bool().unwrap_or(false));

    let public = expected(&doc, "route_health_public");
    assert_eq!(public["route"]["auth_surface"].as_str(), Some("public"));
    assert_eq!(public["gate"].as_str(), Some("admitted"));

    let verifier = expected(&doc, "route_platform_events_verifier");
    assert_eq!(
        verifier["route"]["auth_surface"].as_str(),
        Some("platform_verifier")
    );

    let unknown = expected(&doc, "route_unknown_404");
    assert_eq!(unknown["status"].as_i64(), Some(404));
    assert!(!unknown["route"]["path_exists"].as_bool().unwrap_or(true));

    let wrong_method = expected(&doc, "route_wrong_method_405");
    assert_eq!(wrong_method["status"].as_i64(), Some(405));
    assert!(
        wrong_method["route"]["path_exists"]
            .as_bool()
            .unwrap_or(false)
    );

    let prefixed = expected(&doc, "profile_prefixed_named_served");
    assert_eq!(prefixed["route"]["profile"].as_str(), Some("research"));
    assert_eq!(
        prefixed["route"]["profile_decision"].as_str(),
        Some("named")
    );
    assert_eq!(
        prefixed["route"]["tail"].as_str(),
        Some("/v1/chat/completions")
    );

    let rejected = expected(&doc, "profile_prefixed_unknown_rejected");
    assert_eq!(
        rejected["route"]["profile_decision"].as_str(),
        Some("rejected")
    );
    assert_eq!(rejected["error"]["code"].as_str(), Some("profile_unknown"));
    assert_eq!(rejected["error"]["shape"].as_str(), Some("profile_unknown"));

    let not_served = expected(&doc, "profile_alias_hermes_taken_not_served");
    assert_eq!(
        not_served["error"]["code"].as_str(),
        Some("profile_not_served")
    );

    let namespaced = expected(&doc, "profile_session_id_namespaced");
    assert!(
        namespaced["chat"]["namespaced_session"]
            .as_bool()
            .unwrap_or(false)
    );
    let launch = expected(&doc, "profile_launch_prefix_keeps_id");
    assert!(
        !launch["chat"]["namespaced_session"]
            .as_bool()
            .unwrap_or(true)
    );
}

#[test]
fn auth_gate_fails_closed_for_named_profiles() {
    let doc = fixture();
    let missing = expected(&doc, "auth_profile_key_missing_fail_closed");
    assert_eq!(missing["auth"]["gate"].as_str(), Some("refused"));
    assert_eq!(missing["auth"]["status"].as_i64(), Some(401));
    assert_eq!(
        missing["auth"]["code"].as_str(),
        Some("gateway_auth_failed")
    );
    assert_eq!(
        missing["error"]["type"].as_str(),
        Some("gateway_auth_error")
    );

    let no_key = expected(&doc, "auth_default_no_key_allowed");
    assert_eq!(no_key["auth"]["gate"].as_str(), Some("allowed"));

    let bad = expected(&doc, "auth_default_bad_bearer_refused");
    assert_eq!(bad["status"].as_i64(), Some(401));

    let verifier = expected(&doc, "auth_platform_event_verifier_bad");
    assert_eq!(verifier["auth"]["code"].as_str(), Some("bad_signature"));
}

#[test]
fn model_translation_and_conflicts_are_deterministic() {
    let doc = fixture();
    let alias = expected(&doc, "model_alias_route_wins");
    assert_eq!(
        alias["model"]["route_source"].as_str(),
        Some("model_routes")
    );
    assert_eq!(
        alias["model"]["route_provider"].as_str(),
        Some("openrouter")
    );
    assert_eq!(
        alias["model"]["wire_model"].as_str(),
        Some("gemini-3-flash")
    );

    let bare = expected(&doc, "model_bare_model_ignored_without_optin");
    assert_eq!(bare["model"]["wire_model"].as_str(), Some(""));
    assert_eq!(bare["model"]["route_source"].as_str(), Some("global"));
    let optin = expected(&doc, "model_bare_model_honored_with_optin");
    assert_eq!(optin["model"]["wire_model"].as_str(), Some("gpt-4o"));

    let conflict = expected(&doc, "model_route_provider_conflict_400");
    assert_eq!(conflict["status"].as_i64(), Some(400));
    assert!(
        conflict["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("pinned to provider 'openrouter'")
    );
    let credentials = expected(&doc, "model_route_credentials_conflict_400");
    assert!(
        credentials["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("pins route credentials/base_url")
    );
    let override_case = expected(&doc, "model_session_override_skips_conflict");
    assert_eq!(override_case["model"]["conflict"].as_str(), Some(""));

    let virtual_model_name = expected(&doc, "model_virtual_alias_never_upstream");
    assert_eq!(virtual_model_name["model"]["wire_model"].as_str(), Some(""));

    let split = expected(&doc, "model_provider_prefixed_split");
    assert_eq!(
        split["model"]["split_provider"].as_str(),
        Some("openrouter")
    );
    assert_eq!(
        split["model"]["split_model"].as_str(),
        Some("gemini-3-flash")
    );
}

#[test]
fn request_validation_and_stream_selection_are_recorded() {
    let doc = fixture();
    let missing = expected(&doc, "chat_missing_messages_400");
    assert_eq!(missing["chat"]["error_status"].as_i64(), Some(400));
    assert_eq!(missing["error"]["shape"].as_str(), Some("bare"));

    let file = expected(&doc, "chat_file_part_400_unsupported");
    assert_eq!(
        file["chat"]["error_code"].as_str(),
        Some("unsupported_content_type")
    );
    assert_eq!(
        file["chat"]["error_param"].as_str(),
        Some("messages[0].content")
    );

    let image = expected(&doc, "chat_image_part_canonicalized");
    assert_eq!(image["chat"]["error_status"].as_i64(), Some(0));
    assert!(
        image["chat"]["user_message"]
            .as_array()
            .map(|parts| parts
                .iter()
                .any(|part| part["type"].as_str() == Some("image_url")))
            .unwrap_or(false)
    );

    let false_stream = expected(&doc, "chat_stream_string_false");
    assert_eq!(false_stream["chat"]["transport"].as_str(), Some("json"));
    let true_stream = expected(&doc, "chat_stream_string_true");
    assert_eq!(true_stream["chat"]["transport"].as_str(), Some("sse"));

    let tools = expected(&doc, "chat_visible_tools_filtered");
    assert_eq!(
        tools["chat"]["visible_tools"].as_array().map(Vec::len),
        Some(2)
    );

    let responses = expected(&doc, "responses_stream_sse");
    assert_eq!(responses["responses"]["transport"].as_str(), Some("sse"));
    assert_eq!(responses["responses"]["store"].as_bool(), Some(true));
    let conflict = expected(&doc, "responses_conversation_and_previous_conflict_400");
    assert_eq!(conflict["status"].as_i64(), Some(400));
    let reasoning = expected(&doc, "responses_reasoning_input_item_skipped");
    assert_eq!(
        reasoning["responses"]["input_messages"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
}

#[test]
fn finish_reason_usage_and_error_status_match() {
    let doc = fixture();
    let stop = expected(&doc, "finish_stop");
    assert_eq!(stop["result"]["finish_reason"].as_str(), Some("stop"));
    let truncated = expected(&doc, "finish_length_truncated_partial");
    assert_eq!(
        truncated["result"]["finish_reason"].as_str(),
        Some("length")
    );
    assert_eq!(
        truncated["result"]["hermes"]["error_code"].as_str(),
        Some("output_truncated")
    );
    let budget = expected(&doc, "finish_length_budget");
    assert_eq!(budget["result"]["finish_reason"].as_str(), Some("length"));
    assert_eq!(
        budget["result"]["hermes"]["error_code"].as_str(),
        Some("iteration_budget_exhausted")
    );
    let failed = expected(&doc, "finish_error_failed");
    assert_eq!(failed["result"]["finish_reason"].as_str(), Some("error"));
    assert_eq!(failed["result"]["response_status"].as_str(), Some("failed"));
    let cancelled = expected(&doc, "finish_cancelled_interrupted");
    assert_eq!(
        cancelled["result"]["finish_reason"].as_str(),
        Some("cancelled")
    );
    assert_eq!(
        cancelled["result"]["response_status"].as_str(),
        Some("cancelled")
    );

    let usage = expected(&doc, "finish_stop");
    assert_eq!(
        usage["result"]["chat_usage"]["prompt_tokens"].as_i64(),
        Some(3)
    );
    assert_eq!(
        usage["result"]["chat_usage"]["completion_tokens"].as_i64(),
        Some(5)
    );
    assert_eq!(
        usage["result"]["responses_usage"]["total_tokens"].as_i64(),
        Some(8)
    );

    let hard = expected(&doc, "hard_fail_502_agent_incomplete");
    assert_eq!(hard["status"].as_i64(), Some(502));
    assert_eq!(hard["error"]["code"].as_str(), Some("agent_incomplete"));
    let muted = expected(&doc, "hard_fail_muted_502");
    assert_eq!(muted["error"]["message"].as_str(), Some(""));
}

#[test]
fn tool_call_round_trip_is_recorded() {
    let doc = fixture();
    let roundtrip = expected(&doc, "tool_started_completed_roundtrip");
    assert_eq!(
        roundtrip["tools"]["started"].as_array().map(Vec::len),
        Some(1)
    );
    let items = roundtrip["tools"]["output_items"]
        .as_array()
        .expect("output items");
    assert_eq!(items.len(), 3);
    assert_eq!(items[0]["kind"].as_str(), Some("function_call"));
    assert_eq!(items[1]["kind"].as_str(), Some("function_call_output"));
    assert_eq!(items[2]["kind"].as_str(), Some("message"));

    let underscore = expected(&doc, "tool_underscore_name_dropped");
    assert_eq!(
        underscore["tools"]["started"].as_array().map(Vec::len),
        Some(0)
    );
    let drops = underscore["tools"]["dropped"].as_array().expect("dropped");
    assert!(
        drops
            .iter()
            .any(|drop| drop["reason"].as_str() == Some("underscore_tool"))
    );

    let orphan = expected(&doc, "tool_orphan_completion_dropped");
    assert_eq!(orphan["tools"]["orphans_dropped"].as_i64(), Some(1));

    let gated = expected(&doc, "tool_progress_gate_off");
    assert_eq!(
        gated["tools"]["progress_frames"].as_array().map(Vec::len),
        Some(0)
    );
    let kept = expected(&doc, "tool_progress_completed_kept");
    assert_eq!(
        kept["tools"]["progress_frames"].as_array().map(Vec::len),
        Some(1)
    );

    let extracted = expected(&doc, "tool_extract_output_items");
    let items = extracted["tools"]["output_items"]
        .as_array()
        .expect("output items");
    assert!(
        items
            .iter()
            .any(|item| item["kind"].as_str() == Some("reasoning"))
    );
    assert!(
        items
            .iter()
            .any(|item| item["call_id"].as_str() == Some("call_7"))
    );
}
