//! F6 contract gate: the Rust method catalog must match the Python registry
//! fixture exactly (names, order and count).

use std::fs;
use std::path::PathBuf;

use hermes_contracts::rpc_methods::METHODS;

#[test]
fn rpc_method_catalog_matches_python_registry() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/contracts/method_names.json");
    let text = fs::read_to_string(&path).expect("method fixture exists");
    let fixture: Vec<String> = serde_json::from_str(&text).expect("fixture is a JSON array");

    assert_eq!(METHODS.len(), fixture.len(), "method count drifted");
    for (actual, expected) in METHODS.iter().zip(fixture.iter()) {
        assert_eq!(*actual, expected.as_str(), "method catalog drifted");
    }
}
