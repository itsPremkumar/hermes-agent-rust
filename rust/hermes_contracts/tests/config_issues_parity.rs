//! F1 config-issues gate: the pure Rust validators must replay, byte-for-byte,
//! every case recorded from the pinned Python source in
//! `migration/fixtures/config_issues.json`.

use std::fs;
use std::path::PathBuf;

use hermes_contracts::config_issues::{
    IssueFacts, IssueVerdict, format_auth_hint, format_config_warnings, require_fields,
    validate_custom_providers, validate_entry_list, validate_fallback_model, validate_structure,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/config_issues.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "fixture missing at {}: {error}; regenerate with gen_config_issues_fixtures.py",
            path.display()
        )
    });
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn issues(case: &Value, key: &str) -> Vec<IssueVerdict> {
    serde_json::from_value(case[key].clone()).expect("expected issue records")
}

fn fields(value: &Value) -> Vec<(String, String)> {
    serde_json::from_value(value.clone()).expect("field/hint pairs")
}

fn facts(data: &Value, case: &Value) -> IssueFacts {
    let mut facts: IssueFacts =
        serde_json::from_value(case["facts"].clone()).expect("case facts are IssueFacts");
    facts.known_root_keys =
        serde_json::from_value(data["tables"]["known_root_keys"].clone()).expect("known root keys");
    facts.custom_provider_like_fields =
        serde_json::from_value(data["tables"]["custom_provider_like_fields"].clone())
            .expect("custom-provider-like fields");
    facts
}

#[test]
fn require_fields_matches_python() {
    let data = fixture();
    for case in data["require_cases"].as_array().expect("cases") {
        let mut actual = Vec::<IssueVerdict>::new();
        let entry: Value = case["entry"].clone();
        require_fields(
            &mut actual,
            &entry,
            case["label"].as_str().expect("label"),
            &fields(&case["fields"]),
            case["suffix"].as_str().expect("suffix"),
        );
        assert_eq!(actual, issues(case, "expected"), "case={}", case["name"]);
    }
}

#[test]
fn entry_list_templates_match_python() {
    let data = fixture();
    for case in data["entry_list_cases"].as_array().expect("cases") {
        let mut actual = Vec::<IssueVerdict>::new();
        let entries: Vec<Value> = serde_json::from_value(case["entries"].clone()).expect("entries");
        let non_dict = case["non_dict"].clone();
        validate_entry_list(
            &mut actual,
            &entries,
            case["label"].as_str().expect("label"),
            &fields(&case["fields"]),
            (
                non_dict["severity"].as_str().expect("severity"),
                non_dict["message"].as_str().expect("message"),
                non_dict["hint"].as_str().expect("hint"),
            ),
        );
        assert_eq!(actual, issues(case, "expected"), "case={}", case["name"]);
    }
}

#[test]
fn custom_provider_classification_matches_python() {
    let data = fixture();
    for case in data["custom_providers_cases"].as_array().expect("cases") {
        let mut actual = Vec::<IssueVerdict>::new();
        let value: Value = case["value"].clone();
        validate_custom_providers(&mut actual, &value, &facts(&data, case));
        assert_eq!(actual, issues(case, "expected"), "case={}", case["name"]);
    }
}

#[test]
fn fallback_model_classification_matches_python() {
    let data = fixture();
    for case in data["fallback_model_cases"].as_array().expect("cases") {
        let mut actual = Vec::<IssueVerdict>::new();
        let value: Value = case["value"].clone();
        validate_fallback_model(&mut actual, &value);
        assert_eq!(actual, issues(case, "expected"), "case={}", case["name"]);
    }
}

#[test]
fn structure_subset_matches_python() {
    let data = fixture();
    for case in data["structure_cases"].as_array().expect("cases") {
        let actual = validate_structure(&facts(&data, case));
        assert_eq!(actual, issues(case, "expected"), "case={}", case["name"]);
    }
}

#[test]
fn severity_renderings_match_python() {
    for case in fixture()["rendering_cases"].as_array().expect("cases") {
        let recorded = issues(case, "issues");
        assert_eq!(
            format_config_warnings(&recorded),
            case["warning_text"].as_str().expect("warning text"),
            "case={}",
            case["name"]
        );
        assert_eq!(
            format_auth_hint(&recorded),
            case["auth_hint_text"].as_str().expect("auth hint text"),
            "case={}",
            case["name"]
        );
    }
}

#[test]
fn fixture_case_counts() {
    let data = fixture();
    let counts = [
        ("require_cases", 4),
        ("entry_list_cases", 4),
        ("custom_providers_cases", 4),
        ("fallback_model_cases", 4),
        ("structure_cases", 5),
        ("rendering_cases", 4),
    ];
    let mut total = 0usize;
    for (section, expected) in counts {
        let actual = data[section].as_array().map_or(0, Vec::len);
        assert_eq!(actual, expected, "section={section}");
        total += actual;
    }
    assert_eq!(total, 25);
}
