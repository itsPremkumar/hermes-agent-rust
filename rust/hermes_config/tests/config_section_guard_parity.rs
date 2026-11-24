//! F1 config-section-guard gate: the pure Rust guard decisions must replay,
//! byte-for-byte, every case recorded from the pinned Python source in
//! `migration/fixtures/config_section_guard.json`.
//!
//! Every input (`key`, `value`, raw `user_config`, `force`) is injected from the
//! fixture. The Python helper's stdout/stderr writes and `SystemExit` are recorded
//! as `GuardVerdict` data; no filesystem, process env, clock or network is read.

use std::fs;
use std::path::PathBuf;

use hermes_config::config_section_guard::{
    GuardFacts, GuardVerdict, guard_section_overwrite, string_subkeys, value_kind,
};
use serde_json::{Value, json};

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/config_section_guard.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "fixture missing at {}: {error}; regenerate with gen_config_section_guard_fixtures.py",
            path.display()
        )
    });
    serde_json::from_str(&text).expect("fixture is JSON")
}

#[test]
fn guard_decisions_match_python() {
    let data = fixture();
    let cases = data["cases"].as_array().expect("cases array");
    for case in cases {
        let facts: GuardFacts = serde_json::from_value(case["facts"].clone()).expect("case facts");
        let expected: GuardVerdict =
            serde_json::from_value(case["expected"].clone()).expect("expected verdict");
        let actual = guard_section_overwrite(&facts);
        assert_eq!(actual, expected, "case={}", case["name"]);
    }
}

#[test]
fn fixture_case_counts() {
    let data = fixture();
    assert_eq!(data["cases"].as_array().map_or(0, Vec::len), 25);
}

#[test]
fn pure_helpers_match_python_semantics() {
    // The real helper calls every non-mapping (including scalars) "list".
    assert_eq!(value_kind(&json!({"a": 1})), "mapping");
    assert_eq!(value_kind(&json!(["a"])), "list");
    assert_eq!(value_kind(&json!("scalar")), "list");
    assert_eq!(value_kind(&Value::Null), "list");

    assert_eq!(
        string_subkeys(&json!({"first": 1, "second": 2})),
        vec!["first".to_string(), "second".to_string()]
    );
    assert!(string_subkeys(&Value::Null).is_empty());
    assert!(string_subkeys(&json!({})).is_empty());
}
