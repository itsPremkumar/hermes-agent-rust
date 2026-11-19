//! F4.3 — deterministic dispatch-contract parity against pinned Python.

use std::fs;
use std::path::PathBuf;

use hermes_backend::{coerce_args, resolve_alias, tool_error};
use hermes_contracts::tool_schemas::TOOL_SCHEMAS;
use serde_json::Value;

fn fixture() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../migration/fixtures/dispatch.json");
    let text = fs::read_to_string(&path).expect("dispatch fixture exists");
    serde_json::from_str(&text).expect("fixture is JSON")
}

#[test]
fn legacy_aliases_match_python() {
    for (legacy, canonical) in fixture()["aliases"].as_object().expect("object") {
        assert_eq!(
            resolve_alias(legacy),
            canonical.as_str().unwrap_or(""),
            "alias={legacy}"
        );
    }
}

#[test]
fn coercion_matches_python_for_recorded_cases() {
    for case in fixture()["coercions"].as_array().expect("array") {
        let name = case["name"].as_str().unwrap_or("");
        let schema_text = TOOL_SCHEMAS
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, s)| *s);
        let Some(schema_text) = schema_text else {
            continue;
        }; // tool not in the mirrored native subset
        let schema: Value = serde_json::from_str(schema_text).expect("schema is JSON");
        let actual = coerce_args(&case["args"], &schema["function"]["parameters"]);
        assert_eq!(actual, case["expected"], "case={case}");
    }
}

#[test]
fn tool_error_shape_matches_python() {
    let data = fixture();
    let expected = data["tool_error"].as_str().unwrap_or("");
    assert_eq!(
        tool_error("boom", &[("code", Value::String("E".to_string()))]),
        expected
    );
}
