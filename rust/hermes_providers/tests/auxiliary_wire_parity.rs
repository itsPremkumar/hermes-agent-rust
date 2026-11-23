//! Byte-equal replay of the recorded auxiliary-wire fixtures
//! (`migration/fixtures/auxiliary_wire.json`, written by
//! `gen_auxiliary_wire_fixtures.py`). Every fact is injected: no SDK client,
//! network, clock, env, filesystem or credentials are touched.

use std::fs;
use std::path::PathBuf;

use hermes_providers::auxiliary_wire::{
    ClientKind, WireFacts, coerce_base_url, has_messages, is_chat_completions_client,
    prepare_chat_messages, relay_chat_metadata,
};
use serde_json::Value;

fn fixtures() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/auxiliary_wire.json");
    let text = fs::read_to_string(path)
        .expect("fixture exists; regenerate with gen_auxiliary_wire_fixtures.py");
    serde_json::from_str(&text).expect("JSON")
}

fn client_kind(value: &Value) -> ClientKind {
    match value.as_str() {
        Some("sync") => ClientKind::ChatCompletionsSync,
        Some("async") => ClientKind::ChatCompletionsAsync,
        _ => ClientKind::Other,
    }
}

fn base_url_of(facts: &Value) -> Option<&Value> {
    if facts["base_url_present"].as_bool() == Some(true) {
        Some(&facts["base_url"])
    } else {
        None
    }
}

#[test]
fn client_gate_parity() {
    for case in fixtures()["client_gate"].as_array().expect("array") {
        let kind = client_kind(&case["facts"]["client_kind"]);
        assert_eq!(
            is_chat_completions_client(kind),
            case["expected"]["is_sdk_client"].as_bool().expect("bool"),
            "case={case}"
        );
    }
}

#[test]
fn messages_gate_parity() {
    for case in fixtures()["messages_gate"].as_array().expect("array") {
        assert_eq!(
            has_messages(&case["facts"]["kwargs"]),
            case["expected"]["has_messages"].as_bool().expect("bool"),
            "case={case}"
        );
    }
}

#[test]
fn base_url_coercion_parity() {
    for case in fixtures()["base_url_coercion"].as_array().expect("array") {
        assert_eq!(
            coerce_base_url(base_url_of(&case["facts"])),
            case["expected"]["value"].as_str().expect("str"),
            "case={case}"
        );
    }
}

#[test]
fn prepare_chat_messages_parity() {
    for case in fixtures()["prepare_chat_messages"]
        .as_array()
        .expect("array")
    {
        let facts = &case["facts"];
        let wire_facts = WireFacts {
            client_kind: client_kind(&facts["client_kind"]),
            base_url: base_url_of(facts),
            kwargs: &facts["kwargs"],
            shaped_messages: &facts["shaped_messages"],
        };
        let got = prepare_chat_messages(&wire_facts);
        let expected = &case["expected"];
        let context = format!("case={case}");
        assert_eq!(
            got.verdict.as_str(),
            expected["verdict"].as_str().expect("str"),
            "{context}"
        );
        assert_eq!(got.kwargs, expected["kwargs"], "{context}");
        assert_eq!(
            got.base_url,
            expected["base_url"].as_str().expect("str"),
            "{context}"
        );
        assert_eq!(
            got.shaping_called,
            expected["shaping_called"].as_bool().expect("bool"),
            "{context}"
        );
        let expected_model = &expected["requested_model"];
        if expected_model.is_null() {
            assert!(got.requested_model.is_none(), "{context}");
        } else {
            assert_eq!(
                got.requested_model.as_ref(),
                Some(expected_model),
                "{context}"
            );
        }
    }
}

#[test]
fn relay_chat_metadata_parity() {
    for case in fixtures()["relay_chat_metadata"].as_array().expect("array") {
        let got = relay_chat_metadata(&case["facts"]["metadata"]);
        let expected = &case["expected"];
        let context = format!("case={case}");
        assert_eq!(
            got.verdict.as_str(),
            expected["verdict"].as_str().expect("str"),
            "{context}"
        );
        assert_eq!(got.metadata, expected["metadata"], "{context}");
        assert_eq!(
            got.metadata["api_mode"].as_str(),
            Some("chat_completions"),
            "{context}"
        );
    }
}
