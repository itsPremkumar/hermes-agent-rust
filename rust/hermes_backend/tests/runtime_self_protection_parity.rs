//! F8 runtime self-protection — parity for the pure guard decisions.
//!
//! Replays `migration/fixtures/runtime_self_protection.json` (generated from
//! the real `agent.runtime_self_protection` helpers by
//! `gen_runtime_self_protection_fixtures.py`). Nothing here reads the
//! environment, process state, a clock, the filesystem or the network: every
//! input is an injected fact and every verdict is recorded Python text.

use std::fs;
use std::path::PathBuf;

use hermes_backend::runtime_self_protection::{
    ProtectedEntry, ProtectionFacts, ProtectionKind, ProtectionVerdict, cap, is_directory_change,
    is_protected_path, overlaps, segment_deletes_runtime, strip_prefixes, uv_uninstall_target,
    version_spec_matches,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/runtime_self_protection.json");
    let text = fs::read_to_string(&path).expect("runtime_self_protection fixture exists");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn cases(doc: &Value) -> &[Value] {
    doc["cases"].as_array().expect("cases array")
}

fn strings_from(raw: &Value) -> Vec<String> {
    raw.as_array()
        .map(|items| {
            items
                .iter()
                .map(|item| item.as_str().expect("string item").to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn protection_facts(raw: &Value) -> ProtectionFacts {
    let protected = raw["protected"]
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .map(|entry| ProtectedEntry {
                    path: entry["path"].as_str().expect("path").to_string(),
                    description: entry["description"]
                        .as_str()
                        .expect("description")
                        .to_string(),
                    version: entry["version"].as_str().unwrap_or("").to_string(),
                    root_name: entry["root_name"].as_str().unwrap_or("").to_string(),
                })
                .collect()
        })
        .unwrap_or_default();
    ProtectionFacts {
        sep: raw["sep"].as_str().unwrap_or("/").to_string(),
        altsep: raw["altsep"].as_str().unwrap_or("").to_string(),
        is_nt: raw["is_nt"].as_bool().unwrap_or(false),
        protected,
    }
}

fn assert_verdict(verdict: &ProtectionVerdict, expected: &Value, label: &str) {
    if expected.is_null() {
        assert!(!verdict.is_protected(), "{label}: expected unprotected");
        assert_eq!(verdict.kind(), ProtectionKind::Unprotected, "{label}");
        assert_eq!(verdict.as_str(), "unprotected", "{label}");
        return;
    }
    let description = expected.as_str().expect("description string");
    assert!(verdict.is_protected(), "{label}: expected a protected path");
    assert_eq!(verdict.description, description, "{label}");
    assert_ne!(verdict.as_str(), "unprotected", "{label}");
}

#[test]
fn replay_all_recorded_cases_byte_exact() {
    let doc = fixture();
    assert_eq!(
        doc["schema"].as_str(),
        Some("hermes-runtime-self-protection-v1")
    );
    let all = cases(&doc);
    assert_eq!(all.len(), 25);

    for case in all {
        let id = case["id"].as_str().expect("case id");
        let op = case["op"].as_str().expect("case op");
        let raw = &case["facts"];
        let expected = &case["expected"];

        match op {
            "version_spec_matches" => {
                let actual = version_spec_matches(
                    raw["spec"].as_str().expect("spec"),
                    raw["version"].as_str().expect("version"),
                    raw["uv_root_name"].as_str().expect("uv_root_name"),
                );
                assert_eq!(
                    actual,
                    expected["matches"].as_bool().expect("matches bool"),
                    "{id}"
                );
            }
            "overlaps" => {
                let actual = overlaps(
                    raw["a"].as_str().expect("a"),
                    raw["b"].as_str().expect("b"),
                    raw["sep"].as_str().expect("sep"),
                );
                assert_eq!(
                    actual,
                    expected["overlaps"].as_bool().expect("overlaps bool"),
                    "{id}"
                );
            }
            "strip_prefixes" => {
                let words = strings_from(&raw["words"]);
                assert_eq!(
                    strip_prefixes(&words),
                    strings_from(&expected["words"]),
                    "{id}"
                );
            }
            "cap" => {
                let cwds = strings_from(&raw["cwds"]);
                assert_eq!(cap(&cwds), strings_from(&expected["cwds"]), "{id}");
            }
            "is_directory_change" => {
                let words = strings_from(&raw["raw"]);
                let actual = is_directory_change(&words, raw["is_nt"].as_bool().expect("is_nt"));
                assert_eq!(
                    actual,
                    expected["is_change"].as_bool().expect("is_change bool"),
                    "{id}"
                );
            }
            "is_protected_path" => {
                let facts = protection_facts(raw);
                let verdict = is_protected_path(&facts, raw["path"].as_str().expect("path"));
                assert_verdict(&verdict, &expected["description"], id);
            }
            "uv_uninstall_target" => {
                let facts = protection_facts(raw);
                let words = strings_from(&raw["words"]);
                assert_verdict(
                    &uv_uninstall_target(&facts, &words),
                    &expected["description"],
                    id,
                );
            }
            "segment_deletes_runtime" => {
                let facts = protection_facts(raw);
                let words = strings_from(&raw["words"]);
                let resolved_targets: Vec<Vec<String>> = raw["resolved_targets"]
                    .as_array()
                    .expect("resolved_targets")
                    .iter()
                    .map(strings_from)
                    .collect();
                let verdict = segment_deletes_runtime(
                    &facts,
                    &words,
                    raw["name"].as_str().expect("name"),
                    raw["find_delete"].as_bool().expect("find_delete bool"),
                    &resolved_targets,
                );
                assert_verdict(&verdict, &expected["description"], id);
            }
            other => panic!("unknown op {other} in {id}"),
        }
    }
}

#[test]
fn verdict_kinds_match_the_frozen_python_descriptions() {
    let interpreter =
        ProtectionVerdict::protected("the Python interpreter this Hermes runtime is running from");
    assert_eq!(interpreter.kind(), ProtectionKind::Interpreter);
    assert_eq!(interpreter.as_str(), "interpreter");

    let virtualenv = ProtectionVerdict::protected("this Hermes runtime's own virtualenv");
    assert_eq!(virtualenv.kind(), ProtectionKind::Virtualenv);

    let base = ProtectionVerdict::protected("the base interpreter this Hermes venv depends on");
    assert_eq!(base.kind(), ProtectionKind::BaseInterpreter);

    let uv = ProtectionVerdict::protected(
        "the uv-managed Python install this Hermes venv depends on (3.14.7)",
    );
    assert_eq!(uv.kind(), ProtectionKind::UvManagedInstall);
    assert_eq!(uv.as_str(), "uv_managed_install");

    assert_eq!(
        ProtectionVerdict::unprotected().kind(),
        ProtectionKind::Unprotected
    );
    assert!(ProtectionVerdict::unprotected().description.is_empty());
    assert_eq!(ProtectionKind::Other.as_str(), "other");
}

#[test]
fn overlap_and_cwd_helpers_stay_component_exact() {
    let doc = fixture();
    let by_id = |wanted: &str| {
        cases(&doc)
            .iter()
            .find(|case| case["id"].as_str() == Some(wanted))
            .unwrap_or_else(|| panic!("case {wanted} exists"))
            .clone()
    };

    let ancestor = by_id("ov_ancestor");
    assert!(overlaps(
        ancestor["facts"]["a"].as_str().expect("a"),
        ancestor["facts"]["b"].as_str().expect("b"),
        ancestor["facts"]["sep"].as_str().expect("sep"),
    ));
    let sibling = by_id("ov_sibling_prefix");
    assert!(!overlaps(
        sibling["facts"]["a"].as_str().expect("a"),
        sibling["facts"]["b"].as_str().expect("b"),
        sibling["facts"]["sep"].as_str().expect("sep"),
    ));

    let overflow = by_id("cap_overflow");
    let cwds = strings_from(&overflow["facts"]["cwds"]);
    assert_eq!(cwds.len(), 10);
    assert_eq!(cap(&cwds), strings_from(&overflow["expected"]["cwds"]));

    let stripped = by_id("strip_env_and_shell_prefixes");
    let words = strings_from(&stripped["facts"]["words"]);
    assert_eq!(
        strip_prefixes(&words),
        vec!["rm".to_string(), "-rf".to_string(), "/x".to_string()]
    );
}

#[test]
fn segment_dispatch_and_uv_delegation_follow_the_real_helpers() {
    let doc = fixture();
    let find = cases(&doc)
        .iter()
        .find(|case| case["id"].as_str() == Some("seg_find_delete"))
        .expect("find case exists");
    let find_facts = protection_facts(&find["facts"]);
    let find_words = strings_from(&find["facts"]["words"]);
    let find_targets: Vec<Vec<String>> = find["facts"]["resolved_targets"]
        .as_array()
        .expect("resolved_targets")
        .iter()
        .map(strings_from)
        .collect();
    assert!(
        segment_deletes_runtime(&find_facts, &find_words, "find", true, &find_targets,)
            .is_protected()
    );
    assert!(
        !segment_deletes_runtime(&find_facts, &find_words, "find", false, &find_targets,)
            .is_protected()
    );

    let uv_case = cases(&doc)
        .iter()
        .find(|case| case["id"].as_str() == Some("uv_exact_version"))
        .expect("uv case exists");
    let uv_facts = protection_facts(&uv_case["facts"]);
    let uv_words = strings_from(&uv_case["facts"]["words"]);
    // `name == "uv"` delegates to the uv-uninstall decision even from a segment.
    assert_eq!(
        segment_deletes_runtime(&uv_facts, &uv_words, "uv", false, &[]),
        uv_uninstall_target(&uv_facts, &uv_words)
    );
}
