//! F1 config-diagnostics gate: the pure Rust helpers must replay, byte-for-byte,
//! every case recorded from the pinned Python sources in
//! `migration/fixtures/config_diagnostics.json`.

use std::fs;
use std::path::PathBuf;

use hermes_contracts::config_check_diagnostics;
use hermes_contracts::config_diagnostics::{
    DiagnosticVerdict, DiagnosticsFacts, validate_platform_toolsets, validate_voice,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/config_diagnostics.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "fixture missing at {}: {error}; regenerate with gen_config_diagnostics_fixtures.py",
            path.display()
        )
    });
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn facts(case: &Value) -> DiagnosticsFacts {
    serde_json::from_value(case["facts"].clone()).expect("facts are DiagnosticsFacts")
}

fn lines(case: &Value, key: &str) -> Vec<String> {
    serde_json::from_value(case[key].clone()).expect("expected lines")
}

#[test]
fn voice_issue_classification_matches_python() {
    for case in fixture()["voice_cases"].as_array().expect("cases") {
        let facts = facts(case);
        let mut issues = Vec::<DiagnosticVerdict>::new();
        validate_voice(&facts.config, &mut issues);
        let expected: Vec<DiagnosticVerdict> =
            serde_json::from_value(case["issues"].clone()).expect("issue records");
        assert_eq!(issues, expected, "case={}", case["name"]);
    }
}

#[test]
fn voice_rendered_lines_match_python() {
    for case in fixture()["voice_cases"].as_array().expect("cases") {
        let facts = facts(case);
        let mut issues = Vec::<DiagnosticVerdict>::new();
        validate_voice(&facts.config, &mut issues);
        let rendered: Vec<String> = issues.iter().map(DiagnosticVerdict::render).collect();
        assert_eq!(rendered, lines(case, "lines"), "case={}", case["name"]);
    }
}

#[test]
fn toolset_warnings_match_python() {
    for case in fixture()["toolset_cases"].as_array().expect("cases") {
        let actual = validate_platform_toolsets(&facts(case));
        assert_eq!(actual, lines(case, "expected"), "case={}", case["name"]);
    }
}

#[test]
fn disabled_platform_diagnostics_match_python() {
    for case in fixture()["platform_cases"].as_array().expect("cases") {
        let actual = config_check_diagnostics(&facts(case));
        assert_eq!(actual, lines(case, "expected"), "case={}", case["name"]);
    }
}

#[test]
fn full_diagnostics_match_python() {
    for case in fixture()["full_cases"].as_array().expect("cases") {
        let actual = config_check_diagnostics(&facts(case));
        assert_eq!(actual, lines(case, "expected"), "case={}", case["name"]);
    }
}

#[test]
fn fixture_case_counts() {
    let data = fixture();
    assert_eq!(data["voice_cases"].as_array().map_or(0, Vec::len), 8);
    assert_eq!(data["toolset_cases"].as_array().map_or(0, Vec::len), 9);
    assert_eq!(data["platform_cases"].as_array().map_or(0, Vec::len), 4);
    assert_eq!(data["full_cases"].as_array().map_or(0, Vec::len), 4);
}
