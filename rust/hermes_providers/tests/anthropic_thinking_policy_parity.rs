//! Byte-equal replay of recorded Python Anthropic thinking-policy fixtures.
//!
//! Fixture source: `migration/gen_anthropic_thinking_policy_fixtures.py` records
//! the pinned Python's six real helpers into
//! `migration/fixtures/anthropic_thinking_policy.json`. The module is imported
//! by path (not yet re-exported from the crate root) so this suite does not
//! require a lib.rs change to be written.

use std::fs;
use std::path::PathBuf;

use hermes_providers::anthropic_thinking_policy::{
    ClaudeVersion, ThinkingPolicyFacts, ThinkingPolicyVerdict, anthropic_thinking_route,
    claude_family_version, evaluate, is_off_anthropic, model_preserves_prior_thinking,
    native_anthropic_preserves_prior_thinking, route_replays_prior_thinking,
};
use serde_json::{Value, json};

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/anthropic_thinking_policy.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "fixture missing at {}: {e}; regenerate with gen_anthropic_thinking_policy_fixtures.py",
            path.display()
        )
    });
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn expected_verdict(case: &Value) -> ThinkingPolicyVerdict {
    let exp = &case["expected"];
    let version = match exp.get("claude_family_version") {
        Some(v) if !v.is_null() => Some(ClaudeVersion {
            family: v["family"].as_str().expect("family string").to_string(),
            major: v["major"].as_i64().expect("major int"),
            minor: v["minor"].as_i64().expect("minor int"),
        }),
        _ => None,
    };
    ThinkingPolicyVerdict {
        claude_family_version: version,
        model_preserves_prior_thinking: exp["model_preserves_prior_thinking"]
            .as_bool()
            .expect("bool"),
        is_off_anthropic: exp["is_off_anthropic"].as_bool().expect("bool"),
        route: exp["route"].as_str().expect("route string").to_string(),
        route_replays_prior_thinking: exp["route_replays_prior_thinking"].as_bool().expect("bool"),
        native_preserves_prior_thinking: exp["native_preserves_prior_thinking"]
            .as_bool()
            .expect("bool"),
    }
}

#[test]
fn verdict_parity() {
    let cases = fixture();
    let cases = cases.as_array().expect("fixture is an array");
    assert!((15..=25).contains(&cases.len()));
    for case in cases {
        let facts = ThinkingPolicyFacts::from_value(&case["facts"]);
        assert_eq!(evaluate(&facts), expected_verdict(case), "case={case}");
    }
}

#[test]
fn each_helper_parity() {
    for case in fixture().as_array().expect("fixture is an array") {
        let facts = ThinkingPolicyFacts::from_value(&case["facts"]);
        let model = facts.model.as_deref();
        let expected = expected_verdict(case);
        assert_eq!(
            claude_family_version(model),
            expected.claude_family_version,
            "case={case}"
        );
        assert_eq!(
            model_preserves_prior_thinking(model),
            expected.model_preserves_prior_thinking,
            "case={case}"
        );
        assert_eq!(
            is_off_anthropic(&facts),
            expected.is_off_anthropic,
            "case={case}"
        );
        assert_eq!(
            anthropic_thinking_route(&facts),
            expected.route,
            "case={case}"
        );
        assert_eq!(
            route_replays_prior_thinking(&facts.route, model),
            expected.route_replays_prior_thinking,
            "case={case}"
        );
        assert_eq!(
            native_anthropic_preserves_prior_thinking(&facts),
            expected.native_preserves_prior_thinking,
            "case={case}"
        );
    }
}

#[test]
fn from_value_defaults_match_python_optional_arguments() {
    // Python: claude_family_version(None) is None; model_preserves_prior_thinking(None) is False;
    // a route string other than "minimax"/"native" never replays; with every endpoint predicate
    // false the route table falls through to "native".
    let facts = ThinkingPolicyFacts::from_value(&json!({}));
    assert!(facts.model.is_none());
    assert_eq!(facts.route, "");
    assert!(!facts.is_kimi_family_endpoint);
    assert!(!facts.is_deepseek_anthropic_endpoint);
    assert!(!facts.is_third_party_anthropic_endpoint);
    assert!(!facts.is_nous_portal_endpoint);
    assert!(!facts.is_claude_platform_endpoint);
    assert!(!facts.is_minimax_anthropic_endpoint);
    assert!(!facts.model_is_deepseek_thinking);
    assert_eq!(
        evaluate(&facts),
        ThinkingPolicyVerdict {
            claude_family_version: None,
            model_preserves_prior_thinking: false,
            is_off_anthropic: false,
            route: "native".to_string(),
            route_replays_prior_thinking: false,
            native_preserves_prior_thinking: false,
        }
    );

    // Explicit JSON null for optional facts behaves like absence.
    let facts = ThinkingPolicyFacts::from_value(&json!({"model": null, "route": null}));
    assert!(facts.model.is_none());
    assert_eq!(facts.route, "");
}

#[test]
fn verdict_serializes_for_consumers() {
    let data = fixture();
    let case = &data[0];
    let verdict = evaluate(&ThinkingPolicyFacts::from_value(&case["facts"]));
    let wire = serde_json::to_value(&verdict).expect("verdict is serializable");
    assert_eq!(wire["route"], "native");
    assert_eq!(wire["model_preserves_prior_thinking"], true);
    assert_eq!(wire["claude_family_version"]["family"], "opus");
}

#[test]
fn real_helper_rules_are_pinned() {
    // Snapshot dates keep minor 0; two-digit minors and separators parse.
    let version = claude_family_version(Some("claude-opus-4-20250514")).expect("version");
    assert_eq!(
        (version.family.as_str(), version.major, version.minor),
        ("opus", 4, 0)
    );
    let version = claude_family_version(Some("CLAUDE_OPUS_4_6")).expect("version");
    assert_eq!(
        (version.family.as_str(), version.major, version.minor),
        ("opus", 4, 6)
    );
    assert!(claude_family_version(Some("claude-opus-45")).is_some_and(|v| v.major == 45));
    assert!(claude_family_version(Some("claude-3-5-sonnet")).is_none());

    // Per-family floors and the unknown/future Claude default.
    assert!(!model_preserves_prior_thinking(Some("claude-sonnet-4-5")));
    assert!(model_preserves_prior_thinking(Some("claude-sonnet-4-6")));
    assert!(!model_preserves_prior_thinking(Some("claude-haiku-4-5")));
    assert!(model_preserves_prior_thinking(Some("claude-haiku-5-5")));
    assert!(model_preserves_prior_thinking(Some("claude-fable")));
    assert!(!model_preserves_prior_thinking(Some("claude3-sonnet")));
    assert!(!model_preserves_prior_thinking(None));

    // Replay vocabulary: minimax always, native only for keeping models.
    assert!(route_replays_prior_thinking("minimax", Some("gpt-4o")));
    assert!(route_replays_prior_thinking(
        "native",
        Some("claude-opus-4-6")
    ));
    assert!(!route_replays_prior_thinking("native", Some("gpt-4o")));
    assert!(!route_replays_prior_thinking(
        "deepseek",
        Some("claude-opus-4-6")
    ));
}
