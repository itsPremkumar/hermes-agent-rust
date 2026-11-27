//! Byte-for-byte replay of the recorded `session.events.since` decisions against
//! `migration/fixtures/gateway_replay.json`. Pure: no socket, clock, env, config or store.

use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_replay::{METHOD_EVENTS_SINCE, ReplayFacts, replay};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_replay.json");
    serde_json::from_str(&fs::read_to_string(path).expect("fixture")).expect("json")
}

#[test]
fn schema_is_pinned() {
    let doc = fixture();
    let schema = &doc["schema"];
    assert_eq!(schema["method"], METHOD_EVENTS_SINCE);
    assert_eq!(schema["method"], "session.events.since");
    assert_eq!(
        schema["result_fields"],
        serde_json::json!([
            "events",
            "latest_seq",
            "truncated",
            "count",
            "epoch",
            "open_requests"
        ])
    );
    assert_eq!(
        schema["fact_keys"],
        serde_json::json!([
            "events",
            "last_seen",
            "cap",
            "evicted_through",
            "epoch",
            "open_requests"
        ])
    );
    assert_eq!(schema["default_cap"], 512);
}

#[test]
fn every_recorded_replay_is_byte_equal() {
    let doc = fixture();
    let cases = doc["cases"].as_array().expect("cases");
    assert_eq!(cases.len(), 8);
    for case in cases {
        let name = case["name"].as_str().expect("name");
        let facts = ReplayFacts::from_value(&case["input"]);
        let verdict = replay(&facts).expect(name);
        let actual = serde_json::to_value(verdict).expect("serialize");
        assert_eq!(actual, case["expected"], "{name}");
    }
}
