//! F1 config-value-checks gate: the pure Rust validators must replay,
//! byte-for-byte, every case recorded from the pinned Python source in
//! `migration/fixtures/config_value_checks.json`.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

use hermes_contracts::config_value_checks::{
    ValueCheckFacts, ValueCheckVerdict, container_slots, validate_quoted_containers,
    validate_timezone,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/config_value_checks.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "fixture missing at {}: {error}; regenerate with gen_config_value_checks_fixtures.py",
            path.display()
        )
    });
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn verdicts(case: &Value, key: &str) -> Vec<ValueCheckVerdict> {
    serde_json::from_value(case[key].clone()).expect("expected verdict records")
}

fn facts(case: &Value) -> ValueCheckFacts {
    serde_json::from_value(case["facts"].clone()).expect("case facts are ValueCheckFacts")
}

#[test]
fn timezone_classification_matches_python() {
    let data = fixture();
    for case in data["timezone_cases"].as_array().expect("cases") {
        let facts = facts(case);
        let mut actual = Vec::<ValueCheckVerdict>::new();
        validate_timezone(&facts.config, &facts, &mut actual);
        assert_eq!(actual, verdicts(case, "expected"), "case={}", case["name"]);
    }
}

#[test]
fn container_slot_walk_matches_python() {
    let data = fixture();
    for case in data["container_slots_cases"].as_array().expect("cases") {
        let defaults: Value = case["default_config"].clone();
        let known: BTreeMap<String, String> =
            serde_json::from_value(case["known_container_types"].clone()).expect("known table");
        let actual = container_slots(&defaults, &known);
        assert_eq!(
            serde_json::to_value(actual).expect("slots are JSON"),
            case["expected"],
            "case={}",
            case["name"]
        );
    }
}

#[test]
fn quoted_container_warnings_match_python() {
    let data = fixture();
    for case in data["quoted_containers_cases"].as_array().expect("cases") {
        let facts = facts(case);
        let mut actual = Vec::<ValueCheckVerdict>::new();
        validate_quoted_containers(&facts.config, &facts, &mut actual);
        assert_eq!(actual, verdicts(case, "expected"), "case={}", case["name"]);
    }
}

#[test]
fn verdict_copy_matches_python() {
    let data = fixture();
    for case in data["verdict_cases"].as_array().expect("cases") {
        let recorded = case["verdict"].clone();
        let actual = ValueCheckVerdict::new(
            recorded["severity"].as_str().expect("severity"),
            recorded["message"].as_str().expect("message"),
            recorded["hint"].as_str().expect("hint"),
        );
        assert_eq!(
            serde_json::to_value(actual).expect("verdict is JSON"),
            recorded,
            "case={}",
            case["name"]
        );
    }
}

#[test]
fn fixture_case_counts() {
    let data = fixture();
    let counts = [
        ("timezone_cases", 8),
        ("container_slots_cases", 3),
        ("quoted_containers_cases", 6),
        ("verdict_cases", 3),
    ];
    let mut total = 0usize;
    for (section, expected) in counts {
        let actual = data[section].as_array().map_or(0, Vec::len);
        assert_eq!(actual, expected, "section={section}");
        total += actual;
    }
    assert_eq!(total, 20);
}
