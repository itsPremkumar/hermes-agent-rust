//! F3-Bedrock — byte-parity replay of the AWS Bedrock Converse wire codec
//! against fixtures recorded from the pinned Python source of truth
//! (`migration/gen_bedrock_codec_fixtures.py`).

use std::fs;
use std::path::PathBuf;

use hermes_providers::bedrock::{
    build_request, convert_messages, convert_tools, guardrail_intervened, map_finish_reason,
    normalize_model_id, normalize_response, region_prefix_for,
};
use serde_json::{Value, json};

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/bedrock_codec.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "fixture missing at {}: {e}; regenerate with gen_bedrock_codec_fixtures.py",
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
        let (system, converse) = convert_messages(case["model"].as_str().unwrap_or(""), messages);
        let actual = json!({"system": system, "messages": converse});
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
        assert_eq!(
            map_finish_reason(raw["stopReason"].as_str()),
            case["finish"].as_str().unwrap_or(""),
            "finish case={} name={}",
            case,
            case["name"]
        );
    }
}

#[test]
fn finish_reasons_match_python() {
    for case in fixture()["finish_reasons"].as_array().expect("array") {
        let actual = map_finish_reason(case["stop_reason"].as_str());
        assert_eq!(actual, case["expected"], "case={case}");
    }
}

#[test]
fn model_region_match_python() {
    for case in fixture()["model_region"].as_array().expect("array") {
        let model = case["model_id"].as_str().unwrap_or("");
        assert_eq!(
            region_prefix_for(model),
            case["region_prefix"].as_str().unwrap_or(""),
            "region prefix case={case}"
        );
        assert_eq!(
            normalize_model_id(model),
            case["normalized"].as_str().unwrap_or(""),
            "normalized case={case}"
        );
    }
}

#[test]
fn guardrail_match_python() {
    for case in fixture()["guardrail"].as_array().expect("array") {
        let actual = guardrail_intervened(&case["raw"]);
        assert_eq!(
            actual,
            case["intervened"].as_bool().unwrap_or(false),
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
            &case["inference_config"],
        );
        assert_eq!(
            actual, case["expected"],
            "case={} name={}",
            case, case["name"]
        );
    }
}
