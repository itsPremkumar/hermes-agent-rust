//! Byte-equal replay of recorded Python endpoint/base-url fixtures.
//!
//! Fixture source: `migration/gen_endpoint_resolve_fixtures.py` records the
//! pinned Python's results into `migration/fixtures/endpoint_resolve.json`.

use std::fs;
use std::path::PathBuf;

use hermes_providers::{
    EndpointFacts, base_url_host_matches, base_url_hostname, base_url_needs_context_1m_beta,
    is_azure_anthropic_endpoint, is_bedrock_runtime_endpoint, is_claude_platform_endpoint,
    is_deepseek_anthropic_endpoint, is_kimi_coding_endpoint, is_kimi_family_endpoint,
    is_minimax_anthropic_endpoint, is_nous_portal_endpoint, is_opencode_endpoint,
    is_third_party_anthropic_endpoint, is_vertex_ai_endpoint, model_name_is_deepseek_thinking,
    model_name_is_kimi_family, normalize_base_url_text, normalized_lower, requires_bearer_auth,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/endpoint_resolve.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "fixture missing at {}: {e}; regenerate with gen_endpoint_resolve_fixtures.py",
            path.display()
        )
    });
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn opt_str<'a>(case: &'a Value, key: &str) -> Option<&'a str> {
    case.get(key).and_then(Value::as_str)
}

fn facts_for(case: &Value) -> EndpointFacts {
    EndpointFacts {
        base_url: opt_str(case, "base_url").map(str::to_string),
        model: opt_str(case, "model").map(str::to_string),
        nous_inference_override: opt_str(case, "nous_override").map(str::to_string),
    }
}

fn call_predicate(func: &str, facts: &EndpointFacts) -> bool {
    match func {
        "_is_third_party_anthropic_endpoint" => is_third_party_anthropic_endpoint(facts),
        "_is_kimi_coding_endpoint" => is_kimi_coding_endpoint(facts),
        "_is_opencode_endpoint" => is_opencode_endpoint(facts),
        "_model_name_is_kimi_family" => model_name_is_kimi_family(facts.model.as_deref()),
        "_is_kimi_family_endpoint" => is_kimi_family_endpoint(facts),
        "_model_name_is_deepseek_thinking" => {
            model_name_is_deepseek_thinking(facts.model.as_deref())
        }
        "_is_deepseek_anthropic_endpoint" => is_deepseek_anthropic_endpoint(facts),
        "_is_nous_portal_endpoint" => is_nous_portal_endpoint(facts),
        "_requires_bearer_auth" => requires_bearer_auth(facts),
        "_base_url_needs_context_1m_beta" => base_url_needs_context_1m_beta(facts),
        "_is_minimax_anthropic_endpoint" => is_minimax_anthropic_endpoint(facts),
        "_is_azure_anthropic_endpoint" => is_azure_anthropic_endpoint(facts),
        "_is_bedrock_runtime_endpoint" => is_bedrock_runtime_endpoint(facts),
        "_is_vertex_ai_endpoint" => is_vertex_ai_endpoint(facts),
        "_is_claude_platform_endpoint" => is_claude_platform_endpoint(facts),
        other => panic!("unknown predicate func: {other}"),
    }
}

#[test]
fn normalizers_parity() {
    let data = fixture();
    for case in data["normalize_text"].as_array().expect("array") {
        assert_eq!(
            normalize_base_url_text(opt_str(case, "base_url")),
            case["expected"].as_str().expect("string"),
            "case={case}"
        );
    }
    for case in data["normalized_lower"].as_array().expect("array") {
        assert_eq!(
            normalized_lower(opt_str(case, "base_url")),
            case["expected"].as_str().expect("string"),
            "case={case}"
        );
    }
}

#[test]
fn host_parsing_parity() {
    let data = fixture();
    for case in data["hostnames"].as_array().expect("array") {
        assert_eq!(
            base_url_hostname(case["base_url"].as_str().unwrap_or("")),
            case["expected"].as_str().expect("string"),
            "case={case}"
        );
    }
    for case in data["host_matches"].as_array().expect("array") {
        assert_eq!(
            base_url_host_matches(
                case["base_url"].as_str().unwrap_or(""),
                case["domain"].as_str().unwrap_or("")
            ),
            case["expected"].as_bool().expect("bool"),
            "case={case}"
        );
    }
}

#[test]
fn predicates_parity() {
    for case in fixture()["predicates"].as_array().expect("array") {
        let func = case["func"].as_str().expect("func string");
        let expected = case["expected"].as_bool().expect("bool");
        assert_eq!(
            call_predicate(func, &facts_for(case)),
            expected,
            "case={case}"
        );
    }
}
