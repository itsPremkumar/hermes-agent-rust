//! Byte-equal replay of recorded Python auxiliary key-rotation fixtures (F3).

use std::fs;
use std::path::PathBuf;

use hermes_providers::aux_key_rotation::{
    AuxRotationFacts, normalize_api_key, rotate_runtime_main_api_key, rotation_eligible,
};
use serde_json::Value;

fn fixtures() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/aux_key_rotation.json");
    let text = fs::read_to_string(path)
        .expect("fixture exists; regenerate with gen_aux_key_rotation_fixtures.py");
    serde_json::from_str(&text).expect("JSON")
}

#[test]
fn normalize_parity() {
    for case in fixtures()["normalize"].as_array().expect("array") {
        assert_eq!(
            normalize_api_key(&case["raw"]),
            case["expected"].as_str().expect("string"),
            "case={case}"
        );
    }
}

#[test]
fn rotate_parity() {
    for case in fixtures()["rotate"].as_array().expect("array") {
        let facts = AuxRotationFacts::from_facts(case);
        let verdict = rotate_runtime_main_api_key(&facts);
        let eligible = case["expected_eligible"].as_bool().expect("bool");
        assert_eq!(
            rotation_eligible(&facts.runtime, &facts.old),
            eligible,
            "case={case}"
        );
        assert_eq!(verdict.eligible, eligible, "case={case}");
        assert_eq!(
            verdict.changed,
            case["expected_changed"].as_bool().expect("bool"),
            "case={case}"
        );
        assert_eq!(
            verdict.normalized_new,
            case["expected_normalized_new"].as_str().expect("string"),
            "case={case}"
        );
        assert_eq!(verdict.runtime, case["expected_runtime"], "case={case}");
    }
}
