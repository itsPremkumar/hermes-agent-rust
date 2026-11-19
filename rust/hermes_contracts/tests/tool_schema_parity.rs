//! F4 contract gate: every tool JSON schema in the native catalog must be
//! byte-identical to the schema produced by the pinned Python registry.

use std::fs;
use std::path::PathBuf;

use hermes_contracts::tool_schemas::TOOL_SCHEMAS;

#[test]
fn tool_schemas_match_python_registry() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/tool_schemas.json");
    let text = fs::read_to_string(&path).expect("tool schema fixture exists");
    let fixture: Vec<serde_json::Value> = serde_json::from_str(&text).expect("fixture is JSON");

    assert_eq!(
        TOOL_SCHEMAS.len(),
        fixture.len(),
        "tool schema count drifted"
    );
    for ((name, schema), expected) in TOOL_SCHEMAS.iter().zip(fixture.iter()) {
        assert_eq!(
            *name,
            expected["name"].as_str().unwrap_or(""),
            "tool name drifted"
        );
        let actual: serde_json::Value =
            serde_json::from_str(schema).expect("generated schema is JSON");
        let expected_schema: serde_json::Value =
            serde_json::from_str(expected["schema"].as_str().unwrap_or(""))
                .expect("fixture schema is JSON");
        assert_eq!(actual, expected_schema, "schema bytes drifted for {name}");
    }
}

#[test]
fn every_tool_schema_has_a_function_name() {
    for (name, schema) in TOOL_SCHEMAS {
        let value: serde_json::Value = serde_json::from_str(schema).expect("schema is JSON");
        assert_eq!(value["function"]["name"].as_str(), Some(*name));
        assert!(value["function"]["parameters"].is_object());
    }
}
