//! Byte-equal replay of recorded Python Bedrock adapter fixtures.
//!
//! Fixture source: `migration/gen_bedrock_adapter_fixtures.py` records the
//! pinned Python's pure adapter decisions into
//! `migration/fixtures/bedrock_adapter.json`; the Rust port is
//! `hermes_providers::bedrock_adapter`. The module is imported by path so the
//! crate-root wiring (reported to the parent agent) is not required here.

use std::fs;
use std::path::PathBuf;

use hermes_providers::bedrock_adapter::{
    BedrockAdapterFacts, BedrockAdapterVerdict, cache_point_allowed, cache_point_placement,
    cache_point_retry, evaluate, guardrail_config, guardrail_headers, is_anthropic_bedrock_model,
    is_bedrock_openai_base_url, mantle_url_parts, merge_openai_model_ids, model_entry,
    model_supports_prompt_cache, model_supports_tool_use, nova_reasoning,
    parse_bedrock_openai_model_id, provider_from_arn, redacted_retry, resolved_region,
    runtime_url_region, stale_connection_error, streaming_access_denied, strip_cache_points,
    strip_redacted_reasoning,
};
use serde_json::{Value, json};

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/bedrock_adapter.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "fixture missing at {}: {e}; regenerate with gen_bedrock_adapter_fixtures.py",
            path.display()
        )
    });
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn as_verdict(value: Value) -> BedrockAdapterVerdict {
    serde_json::from_value(value).expect("expected is a verdict")
}

#[test]
fn verdict_parity() {
    let cases = fixture();
    let cases = cases.as_array().expect("fixture is an array");
    assert!((15..=25).contains(&cases.len()), "unexpected fixture size");
    for case in cases {
        let facts = BedrockAdapterFacts::from_value(&case["facts"]);
        let verdict = evaluate(&facts);
        let wire = serde_json::to_value(&verdict).expect("verdict is serializable");
        assert_eq!(wire, case["expected"], "case={case}");
    }
}

#[test]
fn from_value_defaults_match_python_optional_facts() {
    // Empty/missing facts must equal the Python helper defaults so every case
    // that omits an optional fact is replayed with the same baseline.
    // Only a row that omits these keys must take the empty defaults; cases
    // such as `auth-bearer` deliberately inject a non-empty env map.
    let empty_row = BedrockAdapterFacts::from_value(&json!({}));
    assert_eq!(empty_row.env, json!({}));
    assert_eq!(empty_row.config, json!({}));
    assert_eq!(empty_row.kwargs, json!({}));
    assert_eq!(empty_row.reasoning_config, json!({}));
    assert!(!empty_row.iam_role_available);
    assert!(!empty_row.is_client_error);
    let empty = BedrockAdapterFacts::from_value(&Value::Null);
    assert_eq!(empty, BedrockAdapterFacts::default());
}

#[test]
fn each_helper_parity() {
    for case in fixture().as_array().expect("fixture is an array") {
        let facts = BedrockAdapterFacts::from_value(&case["facts"]);
        let expected = as_verdict(case["expected"].clone());
        let model = facts.model_id.as_str();

        let parsed = parse_bedrock_openai_model_id(model);
        let parsed_wire = match &parsed {
            Some((bare, prefix)) => json!({"bare_id": bare, "prefix": prefix}),
            None => Value::Null,
        };
        assert_eq!(parsed_wire, expected.parsed_openai_model, "case={case}");
        assert_eq!(
            parsed.is_some(),
            expected.is_openai_bedrock_model,
            "case={case}"
        );
        assert_eq!(
            parsed.as_ref().is_some_and(|(_, prefix)| prefix.is_empty()),
            expected.uses_mantle,
            "case={case}"
        );
        assert_eq!(
            merge_openai_model_ids(&facts.openai_model_ids),
            expected.merged_openai_model_ids,
            "case={case}"
        );
        assert_eq!(
            is_anthropic_bedrock_model(model),
            expected.is_anthropic_bedrock_model,
            "case={case}"
        );
        assert_eq!(
            json!({"region": mantle_url_parts(&facts.base_url).0, "path": mantle_url_parts(&facts.base_url).1}),
            json!({"region": expected.mantle_region, "path": expected.mantle_path}),
            "case={case}"
        );
        assert_eq!(
            is_bedrock_openai_base_url(&facts.base_url),
            expected.is_bedrock_openai_base_url,
            "case={case}"
        );
        assert_eq!(
            runtime_url_region(&facts.base_url),
            expected.runtime_url_region,
            "case={case}"
        );
        assert_eq!(
            resolved_region(&facts),
            expected.resolved_region,
            "case={case}"
        );
        assert_eq!(
            guardrail_config(&facts.config),
            expected.guardrail_config,
            "case={case}"
        );
        assert_eq!(
            guardrail_headers(&facts.config),
            expected.guardrail_headers,
            "case={case}"
        );
        assert_eq!(
            model_supports_tool_use(model),
            expected.supports_tool_use,
            "case={case}"
        );
        assert_eq!(
            model_supports_prompt_cache(&facts),
            expected.supports_prompt_cache,
            "case={case}"
        );
        assert_eq!(
            cache_point_allowed(&facts),
            expected.cache_point_allowed,
            "case={case}"
        );
        assert_eq!(
            cache_point_placement(&facts.error_text),
            expected.cache_point_placement,
            "case={case}"
        );
        let (strip_cache, cache_changed) = strip_cache_points(&facts.kwargs, &facts.placement);
        assert_eq!(
            strip_cache, expected.strip_cache_points_result,
            "case={case}"
        );
        assert_eq!(cache_changed, expected.cache_points_stripped, "case={case}");
        let (strip_redacted, redacted_changed) = strip_redacted_reasoning(&facts.kwargs);
        assert_eq!(
            strip_redacted, expected.strip_redacted_result,
            "case={case}"
        );
        assert_eq!(redacted_changed, expected.redacted_stripped, "case={case}");
        assert_eq!(
            cache_point_retry(&facts),
            expected.cache_point_retry,
            "case={case}"
        );
        assert_eq!(
            redacted_retry(&facts),
            expected.redacted_retry,
            "case={case}"
        );
        assert_eq!(
            streaming_access_denied(&facts),
            expected.streaming_access_denied,
            "case={case}"
        );
        assert_eq!(
            stale_connection_error(&facts),
            expected.stale_connection_error,
            "case={case}"
        );
        assert_eq!(
            provider_from_arn(&facts.arn),
            expected.provider_from_arn,
            "case={case}"
        );
        assert_eq!(model_entry(&facts), expected.model_entry, "case={case}");
        let (nova_fields, nova_inference) =
            nova_reasoning(&facts.reasoning_config, facts.max_tokens);
        assert_eq!(nova_fields, expected.nova_fields, "case={case}");
        assert_eq!(nova_inference, expected.nova_inference, "case={case}");
    }
}

#[test]
fn helper_edges_are_stable() {
    assert_eq!(
        parse_bedrock_openai_model_id("openai.gpt-5.4"),
        Some(("openai.gpt-5.4".to_string(), String::new()))
    );
    assert_eq!(parse_bedrock_openai_model_id("anthropic.claude-3"), None);
    assert!(is_anthropic_bedrock_model("us.anthropic.claude-3"));
    assert!(!is_anthropic_bedrock_model("openai.gpt-5.4"));
    assert_eq!(runtime_url_region("https://example.com"), "us-east-1");
    assert_eq!(
        cache_point_placement("#/system/1: cachePoint not permitted"),
        Some("system".to_string())
    );
    assert_eq!(cache_point_placement("unrelated error"), None);
    assert_eq!(
        provider_from_arn("arn:aws:bedrock:us-east-1:1:foundation-model/anthropic.claude-v2"),
        "anthropic"
    );
    let (fields, inference) = nova_reasoning(&json!({"enabled": false}), Some(100));
    assert_eq!(fields, json!({}));
    assert_eq!(inference, json!({}));
}
