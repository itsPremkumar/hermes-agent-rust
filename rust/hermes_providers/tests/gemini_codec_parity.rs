//! F3-Gemini — byte-parity replay of the native Gemini (`generateContent`) wire
//! codec against fixtures recorded from the pinned Python source of truth
//! (`migration/gen_gemini_codec_fixtures.py`).

use std::fs;
use std::path::PathBuf;

use hermes_providers::gemini::{
    GeminiStreamState, build_request, convert_messages, convert_tools, map_finish_reason,
    normalize_response, prompt_feedback_blocked, translate_stream_event,
};
use serde_json::{Value, json};

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gemini_codec.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "fixture missing at {}: {e}; regenerate with gen_gemini_codec_fixtures.py",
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
        let (contents, system) = convert_messages(
            messages,
            case["include_ids"].as_bool().unwrap_or(false),
            case["is_gemini3"].as_bool().unwrap_or(false),
        );
        let actual = json!({"contents": contents, "system_instruction": system});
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
        assert_eq!(
            normalized.as_json(),
            case["expected"],
            "case={} name={}",
            case,
            case["name"]
        );
        let finish = raw["candidates"]
            .as_array()
            .and_then(|items| items.first())
            .and_then(|c| c["finishReason"].as_str());
        assert_eq!(
            map_finish_reason(finish),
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
fn stream_matches_python() {
    for case in fixture()["stream"].as_array().expect("array") {
        let mut state = GeminiStreamState::from_indices(&case["indices_before"]);
        let deltas = translate_stream_event(&case["event"], &mut state);
        let actual = Value::Array(deltas.iter().map(|d| d.as_json()).collect());
        assert_eq!(
            actual, case["expected"],
            "case={} name={}",
            case, case["name"]
        );
        assert_eq!(
            state.indices_as_json(),
            case["indices_after"],
            "slot state case={} name={}",
            case,
            case["name"]
        );
    }
}

#[test]
fn prompt_feedback_matches_python() {
    for case in fixture()["prompt_feedback"].as_array().expect("array") {
        let actual = prompt_feedback_blocked(&case["raw"]);
        assert_eq!(
            actual,
            case["blocked"].as_bool().unwrap_or(false),
            "case={} name={}",
            case,
            case["name"]
        );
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
