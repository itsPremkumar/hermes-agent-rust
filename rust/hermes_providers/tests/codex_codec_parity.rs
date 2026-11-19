//! F3-Codex — byte-parity replay of the Codex / OpenAI Responses API wire codec
//! against fixtures recorded from the pinned Python source of truth
//! (`migration/gen_codex_codec_fixtures.py`).

use std::fs;
use std::path::PathBuf;

use hermes_providers::codex::{
    build_request, convert_messages, convert_tools, map_finish_reason, normalize_response,
};
use serde_json::Value;

fn fixture() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../migration/fixtures/codex_codec.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "fixture missing at {}: {e}; regenerate with gen_codex_codec_fixtures.py",
            path.display()
        )
    });
    serde_json::from_str(&text).expect("fixture is JSON")
}

#[test]
fn tools_match_python() {
    for case in fixture()["tools"].as_array().expect("array") {
        let tools = case["tools"].as_array().expect("array");
        let actual = serde_json::to_value(convert_tools(tools)).expect("serializable");
        assert_eq!(actual, case["expected"], "case={case}");
    }
}

#[test]
fn messages_match_python() {
    for case in fixture()["messages"].as_array().expect("array") {
        let messages = case["messages"].as_array().expect("array");
        let actual = serde_json::to_value(convert_messages(messages)).expect("serializable");
        assert_eq!(
            actual, case["expected"],
            "case={} name={}",
            case, case["name"]
        );
    }
}

#[test]
fn responses_match_python() {
    for case in fixture()["responses"].as_array().expect("array") {
        let raw = &case["response"];
        let normalized = normalize_response(raw);
        let actual = serde_json::json!({
            "content": normalized.content,
            "tool_calls": normalized.tool_calls,
            "finish_reason": normalized.finish_reason,
            "reasoning": normalized.reasoning,
            "provider_data": normalized.provider_data,
        });
        assert_eq!(
            actual, case["expected"],
            "case={} name={}",
            case, case["name"]
        );
        assert_eq!(
            map_finish_reason(raw["status"].as_str()),
            case["finish"].as_str().unwrap_or(""),
            "case={} name={}",
            case,
            case["name"]
        );
    }
}

#[test]
fn finish_reasons_match_python() {
    for case in fixture()["finish_reasons"].as_array().expect("array") {
        let actual = map_finish_reason(case["status"].as_str());
        assert_eq!(actual, case["expected"], "case={case}");
    }
}

#[test]
fn requests_match_python() {
    for case in fixture()["requests"].as_array().expect("array") {
        let messages = case["messages"].as_array().expect("array");
        let tools = case["tools"].as_array();
        let actual = build_request(
            case["model"].as_str().unwrap_or(""),
            messages,
            tools.map(|v| v.as_slice()),
            case.get("reasoning_config").filter(|v| !v.is_null()),
        );
        assert_eq!(
            actual, case["expected"],
            "case={} name={}",
            case, case["name"]
        );
    }
}
