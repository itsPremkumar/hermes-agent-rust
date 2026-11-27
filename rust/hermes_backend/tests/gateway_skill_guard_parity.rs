//! F8-Skill — parity for the untrusted-skill / JIT-projection decision core.
//!
//! Replays `migration/fixtures/gateway_skill_guard.json` (generated from the pinned Python
//! sources by `gen_gateway_skill_guard_fixtures.py`). No filesystem, env, clock, network or
//! process state is read: every input is an injected fact and every result is a plain value.

use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_skill_guard::{
    InstallDecision, PathVerdict, SCANNER_VERSION, SkillGuardFacts, TrustLevel, decide,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_skill_guard.json");
    let text = fs::read_to_string(&path).expect("gateway skill guard fixture exists");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn cases(doc: &Value) -> &[Value] {
    doc["cases"].as_array().expect("cases array")
}

fn find_case<'a>(doc: &'a Value, id: &str) -> &'a Value {
    cases(doc)
        .iter()
        .find(|case| case["name"].as_str() == Some(id))
        .unwrap_or_else(|| panic!("case {id} exists"))
}

#[test]
fn replay_all_recorded_cases_byte_exact() {
    let doc = fixture();
    assert_eq!(
        doc["schema"].as_str(),
        Some("hermes-gateway-skill-guard-v1")
    );
    assert_eq!(doc["scanner_version"].as_str(), Some(SCANNER_VERSION));
    assert!(
        doc["partial"]
            .as_str()
            .expect("partial")
            .contains("injected facts")
    );
    assert_eq!(cases(&doc).len(), 27);

    for case in cases(&doc) {
        let name = case["name"].as_str().expect("case name");
        let facts = SkillGuardFacts::from_value(&case["input"]);
        let actual = serde_json::to_value(decide(&facts)).expect("verdict serializes");
        assert_eq!(&actual, &case["expected"], "verdict for {name}");
    }
}

#[test]
fn cache_boundary_invariants_hold_for_every_case() {
    let doc = fixture();
    for case in cases(&doc) {
        let name = case["name"].as_str().expect("case name");
        let expected = &case["expected"];
        // Skill scope changes refetch command maps/catalogs only — never the cached prefix.
        assert_eq!(expected["prefix_stable"].as_bool(), Some(true), "{name}");
        assert_eq!(
            expected["system_prompt_cache_invalidated"].as_bool(),
            Some(false),
            "{name}"
        );
        assert_eq!(
            expected["toolsets_changed"].as_bool(),
            Some(false),
            "{name}"
        );
        assert_eq!(
            expected["projection"]["role"].as_str(),
            Some("user"),
            "{name}"
        );
        assert_eq!(
            expected["reload"]["prefix_invalidated"].as_bool(),
            Some(false),
            "{name}"
        );

        let facts = SkillGuardFacts::from_value(&case["input"]);
        let verdict = decide(&facts);
        if verdict.projection.boundary_registered {
            assert!(
                verdict
                    .projection
                    .message
                    .starts_with(&verdict.projection.stable_prefix),
                "{name}: stable prefix must be a byte-prefix"
            );
            assert!(
                verdict.projection.message.len() > verdict.projection.stable_prefix.len(),
                "{name}: boundary must be strict"
            );
            assert!(
                verdict
                    .projection
                    .stable_prefix
                    .ends_with(hermes_backend::gateway_skill_guard::INSTRUCTION_MARKER),
                "{name}: boundary ends at the instruction marker"
            );
        } else {
            assert!(verdict.projection.stable_prefix.is_empty(), "{name}");
        }
    }
}

#[test]
fn unsafe_inputs_fail_closed() {
    let doc = fixture();
    for name in [
        "community_critical_blocked",
        "trusted_dangerous_force_still_blocked",
        "agent_created_dangerous_ask",
        "symlink_escape_blocks",
        "absolute_symlink_escape",
        "broken_symlink_blocks",
        "traversal_escape",
        "absolute_candidate_escape",
        "malformed_frontmatter_no_fence",
        "description_too_long",
        "marketing_description",
    ] {
        let case = find_case(&doc, name);
        let verdict = decide(&SkillGuardFacts::from_value(&case["input"]));
        assert!(verdict.fail_closed, "{name} must fail closed");
        assert!(!verdict.activated, "{name} must not activate");
    }

    let critical = find_case(&doc, "community_critical_blocked");
    let verdict = decide(&SkillGuardFacts::from_value(&critical["input"]));
    assert_eq!(verdict.trust, TrustLevel::Community);
    assert_eq!(verdict.install, InstallDecision::Block);

    let symlink = find_case(&doc, "symlink_escape_blocks");
    let verdict = decide(&SkillGuardFacts::from_value(&symlink["input"]));
    assert_eq!(verdict.path, PathVerdict::SymlinkEscape);

    let ascii = find_case(&doc, "alias_prefix_trusted");
    let verdict = decide(&SkillGuardFacts::from_value(&ascii["input"]));
    assert_eq!(verdict.trust, TrustLevel::Trusted);

    let sibling = find_case(&doc, "sibling_prefix_not_trusted");
    let verdict = decide(&SkillGuardFacts::from_value(&sibling["input"]));
    assert_eq!(verdict.trust, TrustLevel::Community);

    let platform = find_case(&doc, "platform_mismatch_no_activation");
    let verdict = decide(&SkillGuardFacts::from_value(&platform["input"]));
    assert!(!verdict.activation_gates_pass);
    assert!(!verdict.fail_closed, "a gate miss is not a safety trip");
    assert!(!verdict.activated);
}

#[test]
fn reload_necessity_and_scope_cap() {
    let doc = fixture();
    let change = find_case(&doc, "scope_signature_change_rescans");
    let verdict = decide(&SkillGuardFacts::from_value(&change["input"]));
    assert!(verdict.reload.needed);
    assert_eq!(verdict.reload.scopes_to_rescan.len(), 1);
    assert!(!verdict.reload.prefix_invalidated);

    let none = find_case(&doc, "scope_signature_none_keeps_map");
    let verdict = decide(&SkillGuardFacts::from_value(&none["input"]));
    assert!(
        !verdict.reload.needed,
        "an unstat-able root keeps the published map"
    );

    let explicit = find_case(&doc, "explicit_reload_no_prefix_invalidation");
    let verdict = decide(&SkillGuardFacts::from_value(&explicit["input"]));
    assert!(verdict.reload.explicit);
    assert!(verdict.reload.needed);
    assert!(!verdict.system_prompt_cache_invalidated);

    let capped = find_case(&doc, "scope_cap_32");
    let verdict = decide(&SkillGuardFacts::from_value(&capped["input"]));
    assert_eq!(
        verdict.signature_rows.len(),
        hermes_backend::gateway_skill_guard::MAX_WATCHED_SCOPES + 1
    );
}
