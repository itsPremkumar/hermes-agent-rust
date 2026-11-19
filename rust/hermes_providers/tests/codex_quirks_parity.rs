//! F3-Codex — endpoint/backend-quirk predicates and effort clamping, replayed
//! byte-for-byte against fixtures recorded from the pinned Python
//! (`migration/gen_codex_quirks_fixtures.py`).

use std::fs;
use std::path::PathBuf;

use hermes_providers::codex::{
    base_url_hostname, clamp_effort_levels, is_astra_model, is_grok_46_family,
    is_official_codex_base_url, is_official_openai_responses_route, is_openai_api_origin,
    is_opencode_responses_backend, is_perplexity_responses_backend, opencode_provider_family,
    reserves_tool_search, sanitize_astra_request_kwargs, xai_prefers_native_web_search,
    xai_supported_efforts,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/codex_quirks.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "fixture missing at {}: {e}; regenerate with gen_codex_quirks_fixtures.py",
            path.display()
        )
    });
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn opt_str<'a>(case: &'a Value, key: &str) -> Option<&'a str> {
    case.get(key).and_then(Value::as_str)
}

fn assert_bool(actual: bool, case: &Value, context: &str) {
    assert_eq!(
        actual,
        case["expected"].as_bool().unwrap_or(false),
        "{context}: case={case}"
    );
}

#[test]
fn hostnames_match_python() {
    for case in fixture()["hostnames"].as_array().expect("array") {
        assert_eq!(
            base_url_hostname(case["input"].as_str().unwrap_or("")),
            case["expected"].as_str().unwrap_or(""),
            "case={case}"
        );
    }
}

#[test]
fn official_codex_base_urls_match_python() {
    for case in fixture()["official_codex_base_urls"]
        .as_array()
        .expect("array")
    {
        assert_bool(
            is_official_codex_base_url(case["input"].as_str().unwrap_or("")),
            case,
            "official codex base url",
        );
    }
}

#[test]
fn opencode_families_match_python() {
    for case in fixture()["opencode_families"].as_array().expect("array") {
        assert_eq!(
            opencode_provider_family(opt_str(case, "provider")),
            case["expected"].as_str(),
            "case={case}"
        );
    }
}

#[test]
fn opencode_backends_match_python() {
    for case in fixture()["opencode_backends"].as_array().expect("array") {
        assert_bool(
            is_opencode_responses_backend(opt_str(case, "provider"), opt_str(case, "base_url")),
            case,
            "opencode backend",
        );
    }
}

#[test]
fn perplexity_backends_match_python() {
    for case in fixture()["perplexity_backends"].as_array().expect("array") {
        assert_bool(
            is_perplexity_responses_backend(opt_str(case, "base_url")),
            case,
            "perplexity backend",
        );
    }
}

#[test]
fn xai_native_web_search_matches_python() {
    for case in fixture()["xai_native_web_search"]
        .as_array()
        .expect("array")
    {
        assert_bool(
            xai_prefers_native_web_search(
                opt_str(case, "active_provider"),
                opt_str(case, "legacy_backend"),
            ),
            case,
            "xai native web search",
        );
    }
}

#[test]
fn reserves_tool_search_matches_python() {
    for case in fixture()["reserves_tool_search"].as_array().expect("array") {
        assert_bool(
            reserves_tool_search(
                opt_str(case, "base_url"),
                case["is_xai_responses"].as_bool().unwrap_or(false),
                case["is_codex_backend"].as_bool().unwrap_or(false),
            ),
            case,
            "reserves tool_search",
        );
    }
}

#[test]
fn openai_api_origin_matches_python() {
    for case in fixture()["openai_api_origin"].as_array().expect("array") {
        assert_bool(
            is_openai_api_origin(opt_str(case, "base_url")),
            case,
            "openai api origin",
        );
    }
}

#[test]
fn official_openai_routes_match_python() {
    for case in fixture()["official_openai_route"]
        .as_array()
        .expect("array")
    {
        assert_bool(
            is_official_openai_responses_route(
                case["model"].as_str().unwrap_or(""),
                opt_str(case, "base_url"),
            ),
            case,
            "official openai route",
        );
    }
}

#[test]
fn astra_models_match_python() {
    for case in fixture()["astra_models"].as_array().expect("array") {
        assert_bool(
            is_astra_model(case["model"].as_str().unwrap_or("")),
            case,
            "astra model",
        );
    }
}

#[test]
fn grok_46_family_matches_python() {
    for case in fixture()["grok_46_family"].as_array().expect("array") {
        assert_bool(
            is_grok_46_family(case["model"].as_str().unwrap_or("")),
            case,
            "grok 4.6 family",
        );
    }
}

#[test]
fn xai_supported_efforts_match_python() {
    for case in fixture()["xai_supported_efforts"]
        .as_array()
        .expect("array")
    {
        let actual = xai_supported_efforts(case["model"].as_str().unwrap_or(""));
        let expected: Vec<&str> = case["expected"]
            .as_array()
            .expect("array")
            .iter()
            .map(|v| v.as_str().unwrap_or(""))
            .collect();
        assert_eq!(actual, expected.as_slice(), "case={case}");
    }
}

#[test]
fn astra_sanitize_matches_python() {
    for case in fixture()["astra_sanitize"].as_array().expect("array") {
        let actual = sanitize_astra_request_kwargs(
            &case["kwargs"],
            case["model"].as_str().unwrap_or(""),
            opt_str(case, "base_url"),
        );
        assert_eq!(actual, case["expected"]["kwargs"], "case={case}");
    }
}

#[test]
fn effort_clamps_match_python() {
    for case in fixture()["effort_clamps"].as_array().expect("array") {
        let overrides: Vec<(String, String)> = case["overrides"]
            .as_object()
            .map(|m| {
                m.iter()
                    .map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let supported: Vec<&str> = case["supported"]
            .as_array()
            .expect("array")
            .iter()
            .map(|v| v.as_str().unwrap_or(""))
            .collect();
        let override_refs: Vec<(&str, &str)> = overrides
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let actual = clamp_effort_levels(opt_str(case, "effort"), &supported, &override_refs);
        assert_eq!(
            actual,
            case["expected"].as_str().map(str::to_string),
            "case={case}"
        );
    }
}
