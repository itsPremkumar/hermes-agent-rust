//! F3.7 — byte-parity replay of the Anthropic Messages wire codec against
//! fixtures recorded from the pinned Python source of truth
//! (`migration/gen_anthropic_codec_fixtures.py`).

use std::fs;
use std::path::PathBuf;

use hermes_providers::anthropic::{
    BuildOptions, ThinkingRoute, build_kwargs, cache_stats, convert_messages, convert_tools,
    map_finish_reason, normalize_model_name, normalize_response, validate_response,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/anthropic_codec.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "fixture missing at {}: {e}; regenerate with gen_anthropic_codec_fixtures.py",
            path.display()
        )
    });
    serde_json::from_str(&text).expect("fixture is JSON")
}

#[test]
fn model_names_match_python() {
    for case in fixture()["model_names"].as_array().expect("array") {
        let model = case["model"].as_str().unwrap_or("");
        let keep = case["preserve_dots"].as_bool().unwrap_or(false);
        let expected = case["expected"].as_str().unwrap_or("");
        assert_eq!(normalize_model_name(model, keep), expected, "case={case}");
    }
}

#[test]
fn tool_schemas_match_python() {
    for case in fixture()["tools"].as_array().expect("array") {
        let tools = case["tools"].as_array().expect("array");
        let actual = serde_json::to_value(convert_tools(tools)).expect("serializable");
        assert_eq!(actual, case["expected"], "case={case}");
    }
}

#[test]
fn message_conversion_matches_python() {
    for case in fixture()["messages"].as_array().expect("array") {
        let messages = case["messages"].as_array().expect("array");
        let route = ThinkingRoute::from_label(case["route"].as_str().unwrap_or("third_party"));
        let preserve = case["preserve_prior"].as_bool().unwrap_or(false);
        let (system, converted) = convert_messages(messages, route, preserve);
        assert_eq!(
            system.unwrap_or(Value::Null),
            case["expected_system"],
            "case={case}"
        );
        assert_eq!(
            serde_json::to_value(converted).expect("serializable"),
            case["expected_messages"],
            "case={case}"
        );
    }
}

#[test]
fn response_normalization_matches_python() {
    for case in fixture()["responses"].as_array().expect("array") {
        let raw = &case["response"];
        let expected = &case["expected"];
        let normalized =
            normalize_response(raw, case["strip_tool_prefix"].as_bool().unwrap_or(false));
        let actual = serde_json::json!({
            "content": normalized.content,
            "tool_calls": normalized.tool_calls,
            "finish_reason": normalized.finish_reason,
            "reasoning": normalized.reasoning,
            "provider_data": normalized.provider_data,
        });
        assert_eq!(actual, *expected, "case={} name={}", case, case["name"]);
        assert_eq!(
            cache_stats(raw).unwrap_or(Value::Null),
            case["cache_stats"],
            "case={case}"
        );
        assert_eq!(
            validate_response(raw),
            case["valid"].as_bool().unwrap_or(false),
            "case={case}"
        );
        assert_eq!(
            map_finish_reason(raw["stop_reason"].as_str()),
            case["finish"].as_str().unwrap_or(""),
            "case={case}"
        );
    }
}

#[test]
fn request_kwargs_match_python() {
    for case in fixture()["kwargs"].as_array().expect("array") {
        let messages = case["messages"].as_array().expect("array");
        let tools = case["tools"].as_array();
        let max_tokens = case["max_tokens"].as_i64();
        let reasoning = case.get("reasoning_config").filter(|v| !v.is_null());
        let tool_choice = case["tool_choice"].as_str();
        // All recorded cases use the native Anthropic endpoint.
        let actual = build_kwargs(
            case["model"].as_str().unwrap_or(""),
            messages,
            tools.map(|v| v.as_slice()),
            max_tokens,
            reasoning,
            tool_choice,
            BuildOptions::default(),
        );
        assert_eq!(actual, case["expected"], "case={case}");
    }
}
