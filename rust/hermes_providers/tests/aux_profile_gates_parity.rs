//! Byte-equal replay of the recorded auxiliary profile-gate fixtures
//! (`migration/fixtures/aux_profile_gates.json`, written by
//! `gen_aux_profile_gates_fixtures.py`). Every impure fact is injected: no
//! clock, env, filesystem (beyond reading this fixture), network, credentials
//! or provider-plugin discovery is touched.

use std::fs;
use std::path::PathBuf;

use hermes_providers::aux_profile_gates::{
    AuxProfileFacts, contains_profile_reasoning_fields, evaluate, is_profile_reasoning_key,
    profile_forwards_max_tokens,
};
use serde_json::Value;

fn fixtures() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/aux_profile_gates.json");
    let text = fs::read_to_string(path)
        .expect("fixture exists; regenerate with gen_aux_profile_gates_fixtures.py");
    serde_json::from_str(&text).expect("JSON")
}

#[test]
fn reasoning_key_rules_parity() {
    for case in fixtures()["reasoning_key_rules"].as_array().expect("array") {
        let key = case["facts"]["key"].as_str().expect("key string");
        let got = is_profile_reasoning_key(key);
        assert_eq!(
            got,
            case["expected"]["is_reasoning_key"]
                .as_bool()
                .expect("bool"),
            "case={case}"
        );
    }
}

#[test]
fn contains_reasoning_fields_parity() {
    for case in fixtures()["contains_reasoning_fields"]
        .as_array()
        .expect("array")
    {
        let value = &case["facts"]["value"];
        let got = contains_profile_reasoning_fields(value);
        assert_eq!(
            got,
            case["expected"]["contains"].as_bool().expect("bool"),
            "case={case}"
        );
    }
}

#[test]
fn forwards_max_tokens_gate_parity() {
    for case in fixtures()["forwards_max_tokens_gate"]
        .as_array()
        .expect("array")
    {
        let facts = &case["facts"];
        let got = profile_forwards_max_tokens(
            facts["profile_lookup_ok"].as_bool().expect("bool"),
            facts["profile_present"].as_bool().expect("bool"),
            facts["forwards_max_tokens"].as_bool().expect("bool"),
        );
        assert_eq!(
            got,
            case["expected"]["forwards"].as_bool().expect("bool"),
            "case={case}"
        );
    }
}

#[test]
fn combined_verdict_parity() {
    for case in fixtures()["combined_verdict"].as_array().expect("array") {
        let facts = &case["facts"];
        let input = AuxProfileFacts {
            payload: &facts["payload"],
            provider_norm: facts["provider_norm"].as_str().expect("str"),
            profile_lookup_ok: facts["profile_lookup_ok"].as_bool().expect("bool"),
            profile_present: facts["profile_present"].as_bool().expect("bool"),
            profile_forwards_max_tokens: facts["profile_forwards_max_tokens"]
                .as_bool()
                .expect("bool"),
        };
        let got = evaluate(&input);
        let expected = &case["expected"];
        let context = format!("case={case}");
        assert_eq!(
            got.as_str(),
            expected["verdict"].as_str().expect("str"),
            "{context}"
        );
        assert_eq!(
            got.contains_reasoning_fields,
            expected["contains_reasoning_fields"]
                .as_bool()
                .expect("bool"),
            "{context}"
        );
        assert_eq!(
            got.forwards_max_tokens,
            expected["forwards_max_tokens"].as_bool().expect("bool"),
            "{context}"
        );
    }
}
