//! F1/F5 contract gate: the native config-key catalog must match the pinned
//! Python `DEFAULT_CONFIG` literally (paths and default value types).

use std::fs;
use std::path::PathBuf;

use hermes_contracts::config_keys::CONFIG_KEYS;

#[test]
fn config_key_catalog_matches_python_defaults() {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../migration/fixtures/config_keys.json");
    let text = fs::read_to_string(&path).expect("config key fixture exists");
    let fixture: Vec<serde_json::Value> = serde_json::from_str(&text).expect("fixture is JSON");

    assert_eq!(CONFIG_KEYS.len(), fixture.len(), "config key count drifted");
    for ((actual_path, actual_type), expected) in CONFIG_KEYS.iter().zip(fixture.iter()) {
        assert_eq!(
            *actual_path,
            expected["path"].as_str().unwrap_or(""),
            "key path drifted"
        );
        assert_eq!(
            *actual_type,
            expected["type"].as_str().unwrap_or(""),
            "type drifted for {actual_path}"
        );
    }
}
