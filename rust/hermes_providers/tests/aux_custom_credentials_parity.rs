//! Byte-equal replay of the recorded auxiliary custom-credential fixtures
//! (`migration/fixtures/aux_custom_credentials.json`, written by
//! `gen_aux_custom_credentials_fixtures.py`). Every impure fact is injected:
//! no config, env, secret scope, credential pool, command, clock, filesystem
//! (beyond reading this fixture), network or real credential is touched.

use std::fs;
use std::path::PathBuf;

use hermes_providers::aux_custom_credentials::{
    CustomCredFacts, declared_custom_credential_identity, declared_custom_key_for_base_url,
    evaluate, fast_catalog_provider,
};
use serde_json::Value;

fn fixtures() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/aux_custom_credentials.json");
    let text = fs::read_to_string(path)
        .expect("fixture exists; regenerate with gen_aux_custom_credentials_fixtures.py");
    serde_json::from_str(&text).expect("JSON")
}

#[test]
fn declared_key_parity() {
    for case in fixtures()["declared_key"].as_array().expect("array") {
        let facts = CustomCredFacts::from_facts(&case["facts"]);
        assert_eq!(
            declared_custom_key_for_base_url(&facts),
            case["expected"],
            "case={case}"
        );
    }
}

#[test]
fn identity_parity() {
    for case in fixtures()["identity"].as_array().expect("array") {
        let facts = CustomCredFacts::from_facts(&case["facts"]);
        assert_eq!(
            declared_custom_credential_identity(&facts),
            case["expected"].as_str().expect("string"),
            "case={case}"
        );
    }
}

#[test]
fn fast_provider_parity() {
    for case in fixtures()["fast_provider"].as_array().expect("array") {
        let facts = CustomCredFacts::from_facts(&case["facts"]);
        assert_eq!(
            fast_catalog_provider(&facts),
            case["expected"].as_str().expect("string"),
            "case={case}"
        );
    }
}

#[test]
fn combined_verdict_parity() {
    for case in fixtures()["combined"].as_array().expect("array") {
        let facts = CustomCredFacts::from_facts(&case["facts"]);
        let verdict = evaluate(&facts);
        let expected = &case["expected"];
        let context = format!("case={case}");
        assert_eq!(verdict.declared_key, expected["declared_key"], "{context}");
        assert_eq!(
            verdict.credential_identity,
            expected["identity"].as_str().expect("string"),
            "{context}"
        );
        assert_eq!(
            verdict.fast_catalog_provider,
            expected["fast_provider"].as_str().expect("string"),
            "{context}"
        );
    }
}
