//! F8 runtime scope — parity for the pure binding and guard decisions.
//!
//! Replays `migration/fixtures/runtime_scope.json` (generated from the real
//! `agent.runtime_scope` helpers by `gen_runtime_scope_fixtures.py`). Nothing
//! here reads the environment, process state, a clock, the filesystem or the
//! network: every input is an injected fact and every identity is opaque.

use std::fs;
use std::path::PathBuf;

use hermes_backend::runtime_scope::{
    Fence, Party, ScopeFacts, ScopeIdentity, ScopeVerdict, bind_scope_selection, claim_fence,
    identity, legacy_switch, owns_bound_scope, refuse_inside_hosted, same_home, scope_for_profile,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/runtime_scope.json");
    let text = fs::read_to_string(&path).expect("runtime_scope fixture exists");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn cases(doc: &Value) -> &[Value] {
    doc["cases"].as_array().expect("cases array")
}

fn find_case<'a>(doc: &'a Value, id: &str) -> &'a Value {
    cases(doc)
        .iter()
        .find(|case| case["id"].as_str() == Some(id))
        .unwrap_or_else(|| panic!("case {id} exists"))
}

fn party_from(raw: &Value) -> Party {
    Party {
        kind: raw["kind"].as_str().expect("party kind").to_string(),
        value: raw["value"].as_str().expect("party value").to_string(),
    }
}

fn scope_from(raw: &Value) -> Option<ScopeIdentity> {
    if raw.is_null() {
        return None;
    }
    Some(ScopeIdentity {
        tenant: raw["tenant"].as_str().expect("tenant").to_string(),
        agent: raw["agent"].as_str().expect("agent").to_string(),
        agent_key: raw["agent_key"].as_str().expect("agent key").to_string(),
        actor: party_from(&raw["actor"]),
        owner: party_from(&raw["owner"]),
        can_administer: raw["can_administer"].as_bool().expect("admin bool"),
        is_local: raw["is_local"].as_bool().expect("local bool"),
        is_turn: raw["is_turn"].as_bool().expect("turn bool"),
    })
}

fn facts_from(case: &Value) -> ScopeFacts {
    let raw = &case["facts"];
    ScopeFacts {
        current: scope_from(&raw["current"]),
        target_home_key: raw["target_home_key"]
            .as_str()
            .expect("target key")
            .to_string(),
        unless: scope_from(&raw["unless"]).expect("unless scope is always injected"),
        owner_epoch: raw["owner_epoch"].as_i64().expect("epoch"),
        generation: raw["generation"].as_i64().expect("generation"),
    }
}

fn verdict_from(name: &str) -> ScopeVerdict {
    [
        ScopeVerdict::Allowed,
        ScopeVerdict::RefusedHosted,
        ScopeVerdict::ReenterBound,
        ScopeVerdict::BindLocal,
        ScopeVerdict::BindHosted,
        ScopeVerdict::KeepHostedTurn,
        ScopeVerdict::PassThrough,
        ScopeVerdict::OwnsScope,
        ScopeVerdict::NotOwned,
    ]
    .into_iter()
    .find(|verdict| verdict.as_str() == name)
    .unwrap_or_else(|| panic!("unknown verdict: {name}"))
}

fn assert_verdict(actual: ScopeVerdict, expected: &Value, label: &str) {
    let name = expected.as_str().expect("verdict string");
    assert_eq!(actual.as_str(), name, "{label}");
    assert_eq!(actual, verdict_from(name), "{label} enum mapping");
}

#[test]
fn replay_all_recorded_cases_byte_exact() {
    let doc = fixture();
    let all = cases(&doc);
    assert_eq!(all.len(), 20);
    assert_eq!(doc["schema"].as_str(), Some("hermes-runtime-scope-v1"));
    assert!(doc["partial"].as_str().expect("partial").contains("no fs"));
    assert!(
        doc["source"]
            .as_str()
            .expect("source")
            .starts_with("agent.runtime_scope::")
    );

    for case in all {
        let id = case["id"].as_str().expect("case id");
        let facts = facts_from(case);
        let expected = &case["expected"];
        let raw = &case["facts"];

        assert_verdict(
            refuse_inside_hosted(&facts, None),
            &expected["refuse_no_unless"],
            &format!("refuse(no unless) for {id}"),
        );
        assert_verdict(
            refuse_inside_hosted(&facts, Some(&facts.unless)),
            &expected["refuse_with_unless"],
            &format!("refuse(with unless) for {id}"),
        );
        assert_verdict(
            scope_for_profile(&facts),
            &expected["scope_for_profile"],
            &format!("scope_for_profile for {id}"),
        );
        assert_verdict(
            legacy_switch(&facts),
            &expected["legacy_switch"],
            &format!("legacy_switch for {id}"),
        );
        assert_verdict(
            owns_bound_scope(&facts, raw["owns_home_key"].as_str()),
            &expected["owns_bound"],
            &format!("owns_bound_scope for {id}"),
        );
        assert_verdict(
            bind_scope_selection(&facts),
            &expected["bind_scope_selection"],
            &format!("bind_scope_selection for {id}"),
        );

        // `_same_home` and `_identity` are recorded only when a scope is bound.
        match &facts.current {
            Some(current) => {
                assert_eq!(
                    same_home(&current.agent_key, &facts.target_home_key),
                    expected["same_home"].as_bool().expect("same_home bool"),
                    "same_home for {id}"
                );
                assert_eq!(
                    identity(&facts.unless) == identity(current),
                    expected["identity_equal"].as_bool().expect("identity bool"),
                    "identity equality for {id}"
                );
            }
            None => {
                assert!(expected["same_home"].is_null(), "same_home for {id}");
                assert!(expected["identity_equal"].is_null(), "identity for {id}");
            }
        }

        // Python's Fence validates both ints; the pure port returns None.
        let fence_expected = &expected["claim_fence"];
        if let Some(error) = fence_expected["error"].as_str() {
            assert_eq!(error, "ValueError", "fence error for {id}");
            assert!(claim_fence(&facts).is_none(), "fence rejected for {id}");
        } else {
            let fence = claim_fence(&facts).unwrap_or_else(|| panic!("fence for {id}"));
            assert_eq!(
                fence,
                Fence {
                    epoch: fence_expected["epoch"].as_i64().expect("fence epoch"),
                    generation: fence_expected["generation"]
                        .as_i64()
                        .expect("fence generation"),
                },
                "claim_fence for {id}"
            );
        }
    }
}

#[test]
fn hosted_guard_uses_five_field_identity_only() {
    let doc = fixture();

    let refused = facts_from(find_case(&doc, "hosted_refuses_local_bind"));
    assert!(refuse_inside_hosted(&refused, None).is_refused());
    assert!(refuse_inside_hosted(&refused, Some(&refused.unless)).is_refused());
    assert_eq!(scope_for_profile(&refused), ScopeVerdict::RefusedHosted);
    assert_eq!(legacy_switch(&refused), ScopeVerdict::RefusedHosted);
    assert_eq!(bind_scope_selection(&refused), ScopeVerdict::RefusedHosted);

    let matching = facts_from(find_case(&doc, "hosted_allows_matching_unless"));
    assert_eq!(
        refuse_inside_hosted(&matching, None),
        ScopeVerdict::RefusedHosted
    );
    assert_eq!(
        refuse_inside_hosted(&matching, Some(&matching.unless)),
        ScopeVerdict::Allowed
    );
    assert_eq!(bind_scope_selection(&matching), ScopeVerdict::BindHosted);

    // A hosted turn and a hosted non-turn of the same scope are identity-equal
    // (session/turn/fence are excluded), so the guard lets the bind through.
    let turn = facts_from(find_case(&doc, "hosted_turn_replaced_by_new_turn"));
    assert_eq!(
        identity(&turn.unless),
        identity(turn.current.as_ref().expect("current"))
    );
    assert_eq!(
        refuse_inside_hosted(&turn, Some(&turn.unless)),
        ScopeVerdict::Allowed
    );
    assert_eq!(bind_scope_selection(&turn), ScopeVerdict::BindHosted);

    let kept = facts_from(find_case(&doc, "hosted_turn_kept_for_non_turn_bind"));
    assert_eq!(bind_scope_selection(&kept), ScopeVerdict::KeepHostedTurn);

    let diff = facts_from(find_case(&doc, "identity_same_kind_diff_value"));
    assert!(identity(&diff.unless) != identity(diff.current.as_ref().expect("current")));
    assert!(refuse_inside_hosted(&diff, Some(&diff.unless)).is_refused());
}

#[test]
fn local_bind_and_ownership_follow_normalized_home_keys() {
    let doc = fixture();

    let reenter = facts_from(find_case(&doc, "local_same_home_reenter"));
    assert_eq!(scope_for_profile(&reenter), ScopeVerdict::ReenterBound);
    assert_eq!(legacy_switch(&reenter), ScopeVerdict::PassThrough);
    assert_eq!(
        owns_bound_scope(&reenter, Some(&reenter.target_home_key)),
        ScopeVerdict::OwnsScope
    );
    assert!(same_home(
        reenter
            .current
            .as_ref()
            .expect("current")
            .agent_key
            .as_str(),
        &reenter.target_home_key
    ));

    let normcase = facts_from(find_case(&doc, "local_normcase_keys_same_home"));
    assert_eq!(scope_for_profile(&normcase), ScopeVerdict::ReenterBound);
    assert_eq!(legacy_switch(&normcase), ScopeVerdict::PassThrough);

    let other = facts_from(find_case(&doc, "local_diff_home_bind_new"));
    assert_eq!(scope_for_profile(&other), ScopeVerdict::BindLocal);
    assert_eq!(legacy_switch(&other), ScopeVerdict::BindLocal);
    assert_eq!(
        owns_bound_scope(&other, Some(&other.target_home_key)),
        ScopeVerdict::NotOwned
    );

    let unbound = facts_from(find_case(&doc, "unbound_no_scope"));
    assert_eq!(legacy_switch(&unbound), ScopeVerdict::PassThrough);
    assert_eq!(bind_scope_selection(&unbound), ScopeVerdict::BindLocal);
    assert!(!same_home("/profiles/a", "/profiles/b"));
    assert!(same_home("/profiles/a", "/profiles/a"));
}

#[test]
fn verdict_vocabulary_and_helpers_are_stable() {
    let ordered = [
        ScopeVerdict::Allowed,
        ScopeVerdict::RefusedHosted,
        ScopeVerdict::ReenterBound,
        ScopeVerdict::BindLocal,
        ScopeVerdict::BindHosted,
        ScopeVerdict::KeepHostedTurn,
        ScopeVerdict::PassThrough,
        ScopeVerdict::OwnsScope,
        ScopeVerdict::NotOwned,
    ];
    for verdict in ordered {
        assert_eq!(verdict_from(verdict.as_str()), verdict);
    }
    assert!(ScopeVerdict::RefusedHosted.is_refused());
    for verdict in [
        ScopeVerdict::Allowed,
        ScopeVerdict::ReenterBound,
        ScopeVerdict::BindLocal,
        ScopeVerdict::BindHosted,
        ScopeVerdict::KeepHostedTurn,
        ScopeVerdict::PassThrough,
        ScopeVerdict::OwnsScope,
        ScopeVerdict::NotOwned,
    ] {
        assert!(!verdict.is_refused());
    }
}
