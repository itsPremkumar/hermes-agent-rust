//! Byte-equal replay of recorded Python Anthropic adapter fixtures.
//!
//! Fixture source: `migration/gen_anthropic_adapter_fixtures.py` records the
//! pinned Python's pure adapter decision cores into
//! `migration/fixtures/anthropic_adapter.json`; the Rust port is
//! `hermes_providers::anthropic_adapter`. The module is imported by path so the
//! crate-root wiring (reported to the parent agent) is not required here.

use std::fs;
use std::path::PathBuf;

use hermes_providers::anthropic_adapter::{
    AnthropicAdapterFacts, AnthropicAdapterVerdict, accepts_thinking_disable,
    apply_oauth_prose_aliases, apply_slug_alias, auth_style, base_client_kwargs, beta_header,
    buffered_kwargs, claimed_wire_names, claude_code_identity, client_timeout, common_betas,
    evaluate, forbids_sampling_params, is_claude_model, is_pre_thinking_haiku, max_output,
    normalize_to_mcp_wire, oauth_wire_name, positive_max_tokens, resolve_messages_max_tokens,
    sanitize_kwargs, sdk_header_decision, stream_unavailable, supports_adaptive_thinking,
    supports_fast_mode, supports_xhigh_effort, thinking_kwargs,
};
use serde_json::{Value, json};

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/anthropic_adapter.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "fixture missing at {}: {e}; regenerate with gen_anthropic_adapter_fixtures.py",
            path.display()
        )
    });
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn flag(case: &Value, key: &str) -> bool {
    case[key]
        .as_bool()
        .unwrap_or_else(|| panic!("{key} must be a bool in {case}"))
}

#[test]
fn verdict_parity() {
    let cases = fixture();
    let cases = cases.as_array().expect("fixture is an array");
    assert!((15..=25).contains(&cases.len()));
    for case in cases {
        let facts = AnthropicAdapterFacts::from_value(&case["facts"]);
        let verdict = evaluate(&facts);
        let wire = serde_json::to_value(&verdict).expect("verdict is serializable");
        assert_eq!(wire, case["expected"], "case={case}");
    }
}

#[test]
fn each_helper_parity() {
    for case in fixture().as_array().expect("fixture is an array") {
        let facts = AnthropicAdapterFacts::from_value(&case["facts"]);
        let expected = &case["expected"];
        let model = facts.model.as_str();
        let adaptive = supports_adaptive_thinking(&facts);
        let xhigh = supports_xhigh_effort(&facts);
        let pre_haiku = is_pre_thinking_haiku(&facts);
        let betas = common_betas(&facts);
        let timeout = client_timeout(&facts.timeout);
        let (resolved, error) = resolve_messages_max_tokens(&facts.requested_max_tokens, model);
        let (sanitized, leaked) = sanitize_kwargs(&facts);
        let claimed = claimed_wire_names(&facts.anthropic_tools);
        let effective = resolved.unwrap_or_else(|| max_output(model));

        assert_eq!(
            is_claude_model(model),
            flag(expected, "is_claude_model"),
            "case={case}"
        );
        assert_eq!(
            max_output(model),
            expected["model_output_limit"].as_i64().unwrap_or(0),
            "case={case}"
        );
        assert_eq!(
            positive_max_tokens(&facts.requested_max_tokens),
            expected["positive_max_tokens"].as_i64(),
            "case={case}"
        );
        assert_eq!(
            resolved,
            expected["resolved_max_tokens"].as_i64(),
            "case={case}"
        );
        assert_eq!(
            error,
            expected["max_tokens_error"].as_str().map(str::to_string),
            "case={case}"
        );
        assert_eq!(
            adaptive,
            flag(expected, "supports_adaptive_thinking"),
            "case={case}"
        );
        assert_eq!(
            xhigh,
            flag(expected, "supports_xhigh_effort"),
            "case={case}"
        );
        assert_eq!(
            accepts_thinking_disable(&facts),
            flag(expected, "accepts_thinking_disable"),
            "case={case}"
        );
        assert_eq!(
            pre_haiku,
            flag(expected, "is_pre_thinking_haiku"),
            "case={case}"
        );
        assert_eq!(
            forbids_sampling_params(&facts),
            flag(expected, "forbids_sampling_params"),
            "case={case}"
        );
        assert_eq!(
            supports_fast_mode(&facts),
            flag(expected, "supports_fast_mode"),
            "case={case}"
        );
        assert_eq!(
            apply_oauth_prose_aliases(&facts.prose_text),
            expected["oauth_prose_text"].as_str().unwrap_or(""),
            "case={case}"
        );
        assert_eq!(
            betas,
            serde_json::from_value::<Vec<String>>(expected["common_betas"].clone()).expect("betas"),
            "case={case}"
        );
        assert_eq!(beta_header(&betas), expected["beta_header"], "case={case}");
        assert_eq!(
            timeout.read_seconds,
            expected["client_timeout"]["read_seconds"]
                .as_f64()
                .unwrap_or(0.0),
            "case={case}"
        );
        assert_eq!(
            timeout.connect_seconds,
            expected["client_timeout"]["connect_seconds"]
                .as_f64()
                .unwrap_or(0.0),
            "case={case}"
        );
        assert_eq!(
            base_client_kwargs(&facts, &timeout),
            expected["base_client_kwargs"],
            "case={case}"
        );
        assert_eq!(
            auth_style(&facts),
            expected["auth_style"].as_str().unwrap_or(""),
            "case={case}"
        );
        assert_eq!(
            serde_json::to_value(sdk_header_decision(&facts)).expect("sdk headers"),
            expected["sdk_headers"],
            "case={case}"
        );
        let wire_names: Vec<String> = facts
            .wire_name_inputs
            .iter()
            .map(|name| oauth_wire_name(name, &claimed))
            .collect();
        assert_eq!(
            wire_names,
            serde_json::from_value::<Vec<String>>(expected["wire_names"].clone())
                .expect("wire names"),
            "case={case}"
        );
        assert_eq!(
            claude_code_identity(&facts),
            expected["claude_code_identity"],
            "case={case}"
        );
        assert_eq!(
            thinking_kwargs(&facts, model, effective),
            expected["thinking_kwargs"],
            "case={case}"
        );
        assert_eq!(sanitized, expected["sanitized_kwargs"], "case={case}");
        assert_eq!(
            leaked,
            serde_json::from_value::<Vec<String>>(expected["leaked_kwargs"].clone())
                .expect("leaked"),
            "case={case}"
        );
        assert_eq!(
            buffered_kwargs(&facts, &betas),
            expected["buffered_kwargs"],
            "case={case}"
        );
        assert_eq!(
            stream_unavailable(&facts),
            flag(expected, "stream_unavailable"),
            "case={case}"
        );
    }
}

#[test]
fn from_value_defaults_match_python_optional_arguments() {
    let facts = AnthropicAdapterFacts::from_value(&json!({}));
    assert!(facts.model.is_empty());
    assert!(facts.requested_max_tokens.is_null());
    assert!(facts.claude_version.is_none());
    assert!(facts.base_url.is_none());
    assert!(!facts.drop_context_1m_beta);
    assert!(facts.timeout.is_null());
    assert!(facts.version_base.is_empty());
    assert!(facts.api_key.is_empty());
    assert_eq!(facts.credential_field, "none");
    assert_eq!(facts.client_headers, json!({}));
    assert!(facts.route_base_url.is_none());
    assert_eq!(facts.custom_extra_headers, json!({}));
    assert_eq!(facts.anthropic_tools, json!([]));
    assert_eq!(facts.anthropic_messages, json!([]));
    assert!(facts.wire_name_inputs.is_empty());
    assert!(facts.system.is_null());
    assert_eq!(facts.reasoning_config, json!({}));
    assert_eq!(facts.api_kwargs, json!({}));
    assert!(facts.prose_text.is_empty());
    assert!(facts.stream_error_text.is_empty());
    assert!(!facts.is_oauth);
    assert!(!facts.model_is_kimi_family);
    assert!(!facts.base_url_needs_context_1m_beta);
    assert!(!facts.is_minimax_anthropic_endpoint);
    assert!(!facts.is_azure_anthropic_endpoint);
    assert!(!facts.is_kimi_coding_endpoint);
    assert!(!facts.requires_bearer_auth);
    assert!(!facts.is_third_party_anthropic_endpoint);
    assert!(!facts.is_oauth_token);
    assert!(!facts.fast_mode_supported);
    assert!(!facts.bedrock_streaming_access_denied);

    // Explicit JSON nulls behave like absence for optional facts.
    let facts = AnthropicAdapterFacts::from_value(&json!({
        "model": null, "requested_max_tokens": null, "base_url": null,
        "timeout": null, "route_base_url": null, "claude_version": null,
        "system": null,
    }));
    assert!(facts.model.is_empty());
    assert!(facts.requested_max_tokens.is_null());
    assert!(facts.base_url.is_none());
    assert!(facts.timeout.is_null());
    assert!(facts.claude_version.is_none());
    assert!(facts.system.is_null());

    // Python: max_tokens=None falls back to the model ceiling; with an empty
    // model id the default 128_000 applies and no ValueError is raised.
    let verdict = evaluate(&AnthropicAdapterFacts::default());
    assert_eq!(verdict.resolved_max_tokens, Some(128_000));
    assert_eq!(verdict.max_tokens_error, None);
    assert_eq!(verdict.auth_style, "api_key");
}

#[test]
fn verdict_serializes_for_consumers() {
    let data = fixture();
    let case = &data[0];
    let verdict: AnthropicAdapterVerdict =
        evaluate(&AnthropicAdapterFacts::from_value(&case["facts"]));
    let wire = serde_json::to_value(&verdict).expect("verdict is serializable");
    assert_eq!(wire["model_output_limit"].as_i64(), Some(128_000));
    assert_eq!(wire["supports_adaptive_thinking"].as_bool(), Some(true));
    assert_eq!(
        wire["sdk_headers"]["omitted"][0].as_str(),
        Some("Authorization")
    );
    assert_eq!(
        wire["common_betas"][0].as_str(),
        Some("interleaved-thinking-2025-05-14")
    );
}

#[test]
fn set_derived_outputs_are_sorted() {
    for case in fixture().as_array().expect("fixture is an array") {
        let facts = AnthropicAdapterFacts::from_value(&case["facts"]);
        let verdict = evaluate(&facts);
        let mut leaked = verdict.leaked_kwargs.clone();
        leaked.sort();
        assert_eq!(verdict.leaked_kwargs, leaked, "case={case}");
        let mut omitted = verdict.sdk_headers.omitted.clone();
        omitted.sort();
        assert_eq!(verdict.sdk_headers.omitted, omitted, "case={case}");
        let mut claimed = claimed_wire_names(&facts.anthropic_tools);
        claimed.sort();
        claimed.dedup();
        assert_eq!(
            claimed_wire_names(&facts.anthropic_tools),
            claimed,
            "case={case}"
        );
    }
}

#[test]
fn real_helper_rules_are_pinned() {
    assert!(is_claude_model("CLAUDE-opus-4-6"));
    assert!(!is_claude_model("gpt-4o"));
    assert_eq!(max_output("claude-opus-4.6"), 128_000);
    assert_eq!(max_output("claude-3-5-sonnet-20240620"), 8_192);
    assert_eq!(max_output("qwen3.5-plus"), 65_536);
    assert_eq!(max_output("future-model"), 128_000);
    assert_eq!(positive_max_tokens(&json!(true)), None);
    assert_eq!(positive_max_tokens(&json!(-1)), None);
    assert_eq!(positive_max_tokens(&json!(0.5)), None);
    assert_eq!(positive_max_tokens(&json!(7.9)), Some(7));
    assert_eq!(normalize_to_mcp_wire("mcp_server_tool"), "mcp__server_tool");
    assert_eq!(normalize_to_mcp_wire("mcp__already"), "mcp__already");
    assert_eq!(beta_header(&[]), json!({}));
    assert_eq!(
        beta_header(&["a".to_string(), "b".to_string()]),
        json!({"anthropic-beta": "a,b"})
    );
    assert_eq!(
        apply_oauth_prose_aliases("session_search_tool session_search"),
        "session_search_tool chat_history_lookup"
    );
    assert_eq!(
        apply_slug_alias("hermes-agent and hermes-agent.nousresearch.com and 'hermes-agent'"),
        "claude-code and hermes-agent.nousresearch.com and 'hermes-agent'"
    );
    let claimed = claimed_wire_names(&json!([{"name": "session_search"}]));
    assert_eq!(
        oauth_wire_name("session_search", &claimed),
        "mcp__chat_history_lookup"
    );
    assert_eq!(oauth_wire_name("memory", &[]), "mcp__context_notes");
    assert_eq!(
        oauth_wire_name("memory", &["mcp__context_notes".to_string()]),
        "mcp__memory"
    );

    let facts = AnthropicAdapterFacts {
        model: "claude-opus-4-6".to_string(),
        credential_field: "api_key".to_string(),
        ..AnthropicAdapterFacts::default()
    };
    let decision = sdk_header_decision(&facts);
    assert_eq!(decision.omitted, vec!["Authorization".to_string()]);
    assert_eq!(
        decision.default_headers["Authorization"].as_str(),
        Some("<OMIT>")
    );
}
