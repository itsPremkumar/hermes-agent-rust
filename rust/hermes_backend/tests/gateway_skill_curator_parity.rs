//! F8-Ops — parity for the skill-curator / bundles / hub decision core.
//!
//! Replays `migration/fixtures/gateway_skill_curator.json` (generated from the pinned Python
//! sources by `gen_gateway_skill_curator_fixtures.py`). No filesystem, env, clock, network or
//! process state is read: every input is an injected fact and every result is a plain value.

use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_skill_curator::{CuratorFacts, SEED_SUMMARY, decide};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_skill_curator.json");
    let text = fs::read_to_string(&path).expect("gateway skill curator fixture exists");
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
        Some("hermes-gateway-skill-curator-v1")
    );
    assert_eq!(doc["seed_summary"].as_str(), Some(SEED_SUMMARY));
    assert!(
        doc["partial"]
            .as_str()
            .expect("partial")
            .contains("injected facts")
    );
    assert_eq!(doc["fact_keys"].as_array().expect("fact keys").len(), 13);
    assert_eq!(
        doc["verdict_keys"].as_array().expect("verdict keys").len(),
        16
    );
    assert_eq!(cases(&doc).len(), 41);

    for case in cases(&doc) {
        let name = case["name"].as_str().expect("case name");
        let facts = CuratorFacts::from_value(&case["input"]);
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
        // Catalog churn refetches maps/catalogs only — never the cached prompt prefix.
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
        assert_eq!(expected["injection_role"].as_str(), Some("user"), "{name}");
        let cache = &expected["cache"];
        assert_eq!(cache["prefix_stable"].as_bool(), Some(true), "{name}");
        assert_eq!(
            cache["system_prompt_cache_invalidated"].as_bool(),
            Some(false),
            "{name}"
        );
        assert_eq!(cache["toolsets_changed"].as_bool(), Some(false), "{name}");
        assert_eq!(cache["injection_role"].as_str(), Some("user"), "{name}");
        assert_eq!(
            cache["catalog_refetched"].as_bool(),
            cache["command_map_refreshed"].as_bool(),
            "{name}: refetch decisions move together"
        );
    }
}

#[test]
fn hub_install_trust_is_fail_closed() {
    let doc = fixture();
    let blocked = find_case(&doc, "hub_install_community_dangerous_blocked");
    let verdict = decide(&CuratorFacts::from_value(&blocked["input"]));
    let install = &verdict.hub.installs[0];
    assert_eq!(install.trust, "community");
    assert_eq!(install.decision, "block");
    assert!(install.reason.contains("--force does not override"));

    let trusted = find_case(&doc, "hub_install_trusted_allowed");
    let verdict = decide(&CuratorFacts::from_value(&trusted["input"]));
    assert_eq!(verdict.hub.installs[0].trust, "trusted");
    assert_eq!(verdict.hub.installs[0].decision, "allow");

    let builtin = find_case(&doc, "hub_install_official_builtin");
    let verdict = decide(&CuratorFacts::from_value(&builtin["input"]));
    assert_eq!(verdict.hub.installs[0].trust, "builtin");
    assert_eq!(verdict.hub.installs[0].decision, "allow");

    let forced = find_case(&doc, "hub_install_force_caution");
    let verdict = decide(&CuratorFacts::from_value(&forced["input"]));
    assert_eq!(verdict.hub.installs[0].decision, "allow");
    assert!(
        verdict.hub.installs[0]
            .reason
            .starts_with("Force-installed")
    );
}

#[test]
fn interval_first_sight_seeds_and_defers() {
    let doc = fixture();
    let case = find_case(&doc, "interval_first_sight_seeded");
    let verdict = decide(&CuratorFacts::from_value(&case["input"]));
    assert!(verdict.interval.seeded);
    assert!(!verdict.interval.eligible);
    assert_eq!(verdict.interval.reason, "first_sight_seeded");

    let due = find_case(&doc, "interval_enabled_due");
    let verdict = decide(&CuratorFacts::from_value(&due["input"]));
    assert!(verdict.interval.eligible);
    assert_eq!(verdict.interval.reason, "due");
}

#[test]
fn digest_ordering_and_bundle_shadowing() {
    let doc = fixture();
    let reorder = find_case(&doc, "digest_reorder_is_stable");
    let verdict = decide(&CuratorFacts::from_value(&reorder["input"]));
    assert!(!verdict.digest.changed);
    assert_eq!(verdict.digest.signature, "a.yaml\x1f1\x1eb.yaml\x1f2");

    let bundle = find_case(&doc, "bundle_wins_over_skill");
    let verdict = decide(&CuratorFacts::from_value(&bundle["input"]));
    assert_eq!(verdict.bundles.resolutions[0].source, "bundle");
    assert_eq!(verdict.bundles.resolutions[0].loaded, ["deploy-skill"]);

    let duplicate = find_case(&doc, "bundle_duplicate_slug_first_wins");
    let verdict = decide(&CuratorFacts::from_value(&duplicate["input"]));
    assert_eq!(verdict.bundles.duplicate_slugs, ["alpha"]);
    assert_eq!(verdict.bundles.resolutions[0].loaded, ["one"]);

    let shadowed = find_case(&doc, "catalog_shadowed_by_higher_tier");
    let verdict = decide(&CuratorFacts::from_value(&shadowed["input"]));
    assert_eq!(
        verdict
            .catalog
            .rows
            .iter()
            .filter(|row| row.status == "shadowed")
            .count(),
        1
    );
}

#[test]
fn dedupe_keeps_highest_trust_and_stable_rank_order() {
    let doc = fixture();
    let case = find_case(&doc, "hub_dedupe_stable_rank_sort");
    let verdict = decide(&CuratorFacts::from_value(&case["input"]));
    assert_eq!(verdict.hub_dedupe.rows[0].trust, "builtin");
    assert_eq!(verdict.hub_dedupe.rows[1].source, "github");
    assert_eq!(verdict.hub_dedupe.rows[3].trust, "community");
    let community: Vec<&str> = verdict
        .hub_dedupe
        .rows
        .iter()
        .filter(|row| row.trust == "community")
        .map(|row| row.identifier.as_str())
        .collect();
    assert_eq!(community, ["c/1", "c/2"], "stable inside a rank");
}
