//! F3/F5 contract gate: bundled provider profiles and toolsets must match the
//! pinned Python registries exactly.

use std::fs;
use std::path::PathBuf;

use hermes_contracts::backend_catalogs::{PROVIDERS, TOOLSETS};

#[test]
fn backend_catalogs_match_python_registries() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/backend_catalogs.json");
    let text = fs::read_to_string(&path).expect("catalog fixture exists");
    let fixture: serde_json::Value = serde_json::from_str(&text).expect("fixture is JSON");

    let providers = fixture["providers"].as_array().expect("providers array");
    assert_eq!(PROVIDERS.len(), providers.len(), "provider count drifted");
    for (actual, expected) in PROVIDERS.iter().zip(providers.iter()) {
        assert_eq!(
            actual.0,
            expected["name"].as_str().unwrap_or(""),
            "provider name drifted"
        );
        assert_eq!(
            actual.1,
            expected["api_mode"].as_str().unwrap_or(""),
            "api_mode drifted for {}",
            actual.0
        );
        assert_eq!(
            actual.2,
            expected["auth_type"].as_str().unwrap_or(""),
            "auth_type drifted for {}",
            actual.0
        );
        assert_eq!(
            actual.3,
            expected["base_url"].as_str().unwrap_or(""),
            "base_url drifted for {}",
            actual.0
        );
        for (kind, values) in [("aliases", actual.4), ("hostnames", actual.5)] {
            let expected_values: Vec<&str> = expected[kind]
                .as_array()
                .expect("array")
                .iter()
                .map(|v| v.as_str().unwrap_or(""))
                .collect();
            assert_eq!(
                values,
                expected_values.as_slice(),
                "{kind} drifted for {}",
                actual.0
            );
        }
        assert_eq!(
            actual.6,
            expected["hidden"].as_bool().unwrap_or(false),
            "hidden drifted for {}",
            actual.0
        );
    }

    let toolsets = fixture["toolsets"].as_array().expect("toolsets array");
    assert_eq!(TOOLSETS.len(), toolsets.len(), "toolset count drifted");
    for (actual, expected) in TOOLSETS.iter().zip(toolsets.iter()) {
        assert_eq!(
            actual.0,
            expected["name"].as_str().unwrap_or(""),
            "toolset name drifted"
        );
        let expected_tools: Vec<&str> = expected["tools"]
            .as_array()
            .expect("array")
            .iter()
            .map(|v| v.as_str().unwrap_or(""))
            .collect();
        assert_eq!(
            actual.1,
            expected_tools.as_slice(),
            "tools drifted for {}",
            actual.0
        );
    }
}
