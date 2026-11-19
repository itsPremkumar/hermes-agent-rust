//! F7 contract gate: the Rust gateway-adapter catalog must match the shapes
//! recorded from the pinned Python source (field names / setup keys only).

use std::fs;
use std::path::PathBuf;

use hermes_contracts::gateway_adapters::{ADAPTERS, adapter, adapters, config_keys_for};

fn fixture() -> serde_json::Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_adapters.json");
    let text = fs::read_to_string(&path).expect("gateway adapter fixture exists");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn str_array(value: &serde_json::Value) -> Vec<&str> {
    value
        .as_array()
        .expect("field list is an array")
        .iter()
        .map(|v| v.as_str().unwrap_or(""))
        .collect()
}

#[test]
fn gateway_adapters_match_recorded_shapes() {
    let fixture = fixture();
    let records = fixture["adapters"].as_array().expect("adapters array");
    assert_eq!(ADAPTERS.len(), records.len(), "adapter count drifted");

    for (actual, expected) in ADAPTERS.iter().zip(records.iter()) {
        let name = expected["name"].as_str().unwrap_or("");
        assert_eq!(actual.0, name, "adapter name drifted");
        assert_eq!(
            actual.1,
            expected["transport"].as_str().unwrap_or(""),
            "transport drifted for {name}"
        );
        assert_eq!(
            actual.2,
            str_array(&expected["config_keys"]).as_slice(),
            "config keys drifted for {name}"
        );

        let inbound = &expected["inbound"];
        assert_eq!(
            actual.3,
            str_array(&inbound["event_fields"]).as_slice(),
            "inbound event fields drifted for {name}"
        );
        assert_eq!(
            actual.4,
            str_array(&inbound["message_fields"]).as_slice(),
            "normalized message fields drifted for {name}"
        );
        assert_eq!(
            actual.6,
            inbound["normalizer"].as_str().unwrap_or(""),
            "normalizer drifted for {name}"
        );

        let outbound = &expected["outbound"];
        assert_eq!(
            actual.5,
            str_array(&outbound["payload_fields"]).as_slice(),
            "outbound payload fields drifted for {name}"
        );

        let status = expected["status"].as_str().unwrap_or("");
        assert_eq!(actual.7, status, "status drifted for {name}");

        let mut missing: Vec<&str> = str_array(&inbound["missing"]);
        missing.extend(str_array(&outbound["missing"]));
        missing.sort_unstable();
        missing.dedup();
        assert_eq!(
            actual.8,
            missing.as_slice(),
            "missing pieces drifted for {name}"
        );
    }
}

#[test]
fn gateway_adapter_query_helpers() {
    assert_eq!(adapters().count(), ADAPTERS.len());

    let relay = adapter("relay").expect("relay adapter exists");
    assert_eq!(relay.1, "websocket");
    assert!(relay.2.contains(&"GATEWAY_RELAY_URL"));
    assert!(config_keys_for("relay").is_some_and(|keys| keys.contains(&"GATEWAY_RELAY_SECRET")));

    let telegram = adapter("telegram").expect("telegram adapter exists");
    assert_eq!(telegram.1, "http");
    assert!(config_keys_for("telegram").is_some_and(|keys| keys.contains(&"TELEGRAM_BOT_TOKEN")));

    assert!(adapter("no-such-adapter").is_none());
    assert!(config_keys_for("no-such-adapter").is_none());
}
