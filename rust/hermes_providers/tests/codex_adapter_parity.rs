//! F3 — Codex Responses adapter pure decisions, replayed byte-for-byte against
//! fixtures recorded from the pinned Python (`migration/gen_codex_adapter_fixtures.py`).
//! Complements `codex_codec_parity.rs` (the generic wire codec).

use std::fs;
use std::path::PathBuf;

use hermes_providers::codex_adapter::{
    AdapterFacts, canonical_issuer_kind, classify_responses_issuer, classify_responses_route,
    coerce_arguments, coerce_tool_name, drops_replay_item_ids, format_responses_error,
    is_openai_api_issuer, model_can_read_blob, neutralize_harmony_structure,
    neutralize_harmony_tokens, openai_reasoning_family, preflight_function_call,
    preflight_function_call_output, preflight_tool, strip_unverified_reasoning_items,
    summarize_user_message_for_log, wire_model_identity,
};
use serde_json::{Value, json};

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/codex_adapter.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "fixture missing at {}: {e}; regenerate with gen_codex_adapter_fixtures.py",
            path.display()
        )
    });
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn opt_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn facts_for(case: &Value) -> AdapterFacts {
    AdapterFacts {
        provider: opt_str(case, "provider").map(str::to_string),
        base_url: opt_str(case, "base_url").unwrap_or("").to_string(),
        replay_item_ids: case
            .get("replay_item_ids")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        ..AdapterFacts::default()
    }
}

fn replay_case(case: &Value) {
    let args = &case["args"];
    let expected = &case["expected"];
    let op = opt_str(case, "op").expect("case.op");
    match op {
        "classify_responses_issuer" => {
            let verdict = classify_responses_issuer(
                args["is_xai_responses"].as_bool().unwrap_or(false),
                args["is_codex_backend"].as_bool().unwrap_or(false),
                opt_str(args, "base_url"),
                opt_str(args, "endpoint_issuer_kind").unwrap_or(""),
            );
            assert_eq!(
                verdict.wire(),
                expected.as_str().unwrap_or(""),
                "case={case}"
            );
        }
        "canonical_issuer_kind" => {
            let wire = canonical_issuer_kind(opt_str(args, "kind")).map(|v| v.wire());
            assert_eq!(wire.as_deref(), expected.as_str(), "case={case}");
        }
        "openai_reasoning_family" => {
            assert_eq!(
                openai_reasoning_family(opt_str(args, "model")),
                expected.as_str(),
                "case={case}"
            );
        }
        "is_openai_api_issuer" => {
            assert_eq!(
                is_openai_api_issuer(opt_str(args, "issuer_kind")),
                expected.as_bool().unwrap_or(false),
                "case={case}"
            );
        }
        "model_can_read_blob" => {
            assert_eq!(
                model_can_read_blob(
                    opt_str(args, "issuer_kind"),
                    opt_str(args, "item_model"),
                    opt_str(args, "current_model"),
                ),
                expected.as_bool().unwrap_or(false),
                "case={case}"
            );
        }
        "wire_model_identity" => {
            assert_eq!(
                wire_model_identity(opt_str(args, "model")).as_deref(),
                expected.as_str(),
                "case={case}"
            );
        }
        "classify_responses_route" => {
            let route = classify_responses_route(&facts_for(args));
            assert_eq!(
                json!({
                    "is_codex_backend": route.is_codex_backend,
                    "is_xai_responses": route.is_xai_responses,
                }),
                *expected,
                "case={case}"
            );
        }
        "drops_replay_item_ids" => {
            assert_eq!(
                drops_replay_item_ids(&facts_for(args)),
                expected.as_bool().unwrap_or(false),
                "case={case}"
            );
        }
        "neutralize_harmony_tokens" => {
            assert_eq!(
                neutralize_harmony_tokens(opt_str(args, "text").unwrap_or("")),
                expected.as_str().unwrap_or(""),
                "case={case}"
            );
        }
        "neutralize_harmony_structure" => {
            assert_eq!(
                neutralize_harmony_structure(&args["value"]).expect("structure"),
                *expected,
                "case={case}"
            );
        }
        "summarize_user_message_for_log" => {
            assert_eq!(
                summarize_user_message_for_log(
                    args.get("content"),
                    opt_str(args, "sep").unwrap_or(" "),
                ),
                expected.as_str().unwrap_or(""),
                "case={case}"
            );
        }
        "format_responses_error" => {
            assert_eq!(
                format_responses_error(
                    args.get("error"),
                    opt_str(args, "response_status").unwrap_or(""),
                ),
                expected.as_str().unwrap_or(""),
                "case={case}"
            );
        }
        "strip_unverified_reasoning_items" => {
            let mut messages = args["messages"].clone();
            let removed = strip_unverified_reasoning_items(
                &mut messages,
                opt_str(args, "issuer_kind"),
                opt_str(args, "issuer_model"),
            );
            assert_eq!(
                json!({"removed": removed, "messages": messages}),
                *expected,
                "case={case}"
            );
        }
        "preflight_tool" => {
            assert_eq!(
                preflight_tool(&args["tool"], args["idx"].as_u64().unwrap_or(0) as usize)
                    .expect("valid tool"),
                *expected,
                "case={case}"
            );
        }
        "preflight_function_call" => {
            assert_eq!(
                preflight_function_call(
                    &args["item"],
                    args["idx"].as_u64().unwrap_or(0) as usize,
                    args["sanitize_harmony_tokens"].as_bool().unwrap_or(false),
                )
                .expect("valid function_call"),
                *expected,
                "case={case}"
            );
        }
        "preflight_function_call_output" => {
            assert_eq!(
                preflight_function_call_output(
                    &args["item"],
                    args["idx"].as_u64().unwrap_or(0) as usize,
                    args["sanitize_harmony_tokens"].as_bool().unwrap_or(false),
                )
                .expect("valid function_call_output"),
                *expected,
                "case={case}"
            );
        }
        other => panic!("unknown op {other}: case={case}"),
    }
}

#[test]
fn adapter_decisions_match_python() {
    let data = fixture();
    let cases = data["cases"].as_array().expect("cases array");
    assert!(
        cases.len() >= 15 && cases.len() <= 25,
        "unexpected fixture size"
    );
    for case in cases {
        replay_case(case);
    }
}

#[test]
fn adapter_helpers_have_stable_edge_behaviour() {
    // Invariant checks for the pure vocabulary, independent of the fixture file.
    assert_eq!(
        coerce_tool_name(Some(&json!("bad name!")), "fn"),
        "bad_name"
    );
    assert_eq!(coerce_tool_name(Some(&json!(123)), "fn"), "fn");
    assert_eq!(coerce_arguments(Some(&json!({}))), "{}");
    assert_eq!(openai_reasoning_family(Some("gpt-7")), None);
    assert_eq!(
        format_responses_error(None, "500"),
        "Responses API returned status '500'"
    );
    assert_eq!(
        neutralize_harmony_structure(&json!({"bad<|call|>key": 1})).unwrap_err(),
        "Reserved Harmony tokens in a JSON object key cannot be neutralized without changing its contract."
    );
}
