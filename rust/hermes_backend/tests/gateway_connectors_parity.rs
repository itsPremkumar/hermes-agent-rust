//! Byte-for-byte replay of the recorded CONNECTORS / live-tool-registry decisions
//! against `migration/fixtures/gateway_connectors.json`. Pure: no env, clock, fs,
//! config, store or socket read.

use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_connectors::{
    ACTORS, ALIAS_PATTERN, CONNECTION_STATUSES, CONNECTOR_ACTIONS, CONNECTOR_BATCH_SENTINEL,
    CONNECTOR_INITIATORS, CONNECTOR_KINDS, CONNECTOR_NAME_PATTERN, CONNECTOR_NAME_PREFIX,
    CONNECTOR_RETURN_TARGETS, ConnectorDiscoveryFacts, ConnectorFrameFacts, ConnectorNameFacts,
    ConnectorOwnershipFacts, ConnectorRedactionFacts, ConnectorTransitionFacts, DEFAULT_PROFILE,
    ENV_SHAPE_PATTERN, ERROR_CONNECTORS_UNAVAILABLE, ERROR_INVALID_ANSWER, ERROR_INVALID_PARAMS,
    ERROR_NOT_OWNER, ERROR_REQUEST_FAILED, ERROR_UNKNOWN_OPERATION, ERROR_UNSUPPORTED_RUNTIME,
    MAX_CALLS_PER_DISPATCH, MCP_ACTIONS, OPERATION_DEADLINE_SECONDS, REDACT_EXACT_KEYS,
    REISSUE_REASONS, RESOLVED_STATES, RPC_METHODS, SETTLE_REASONS, TARGET_STATES,
    WATCH_INTERVAL_SECONDS, connector_discovery, connector_frame, connector_name,
    connector_ownership, connector_redaction, connector_transition,
};
use serde_json::{Value, json};

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_connectors.json");
    serde_json::from_str(&fs::read_to_string(path).expect("fixture")).expect("json")
}

fn cases<'a>(doc: &'a Value, key: &str) -> &'a [Value] {
    doc[key].as_array().expect(key)
}

fn find_case<'a>(doc: &'a Value, family: &str, name: &str) -> &'a Value {
    cases(doc, family)
        .iter()
        .find(|case| case["name"] == name)
        .expect(name)
}

#[test]
fn schema_is_pinned() {
    let doc = fixture();
    let schema = &doc["schema"];
    assert_eq!(schema["module"], "gateway_connectors");
    assert_eq!(schema["connector_name_prefix"], CONNECTOR_NAME_PREFIX);
    assert_eq!(schema["connector_batch_sentinel"], CONNECTOR_BATCH_SENTINEL);
    assert_eq!(schema["connector_name_pattern"], CONNECTOR_NAME_PATTERN);
    assert_eq!(schema["alias_pattern"], ALIAS_PATTERN);
    assert_eq!(schema["env_shape_pattern"], ENV_SHAPE_PATTERN);
    assert_eq!(schema["target_states"], json!(TARGET_STATES.to_vec()));
    assert_eq!(schema["resolved_states"], json!(RESOLVED_STATES.to_vec()));
    assert_eq!(schema["kinds"], json!(CONNECTOR_KINDS.to_vec()));
    assert_eq!(schema["actors"], json!(ACTORS.to_vec()));
    assert_eq!(schema["settle_reasons"], json!(SETTLE_REASONS.to_vec()));
    assert_eq!(
        schema["connector_actions"],
        json!(CONNECTOR_ACTIONS.to_vec())
    );
    assert_eq!(schema["mcp_actions"], json!(MCP_ACTIONS.to_vec()));
    assert_eq!(
        schema["connection_statuses"],
        json!(CONNECTION_STATUSES.to_vec())
    );
    assert_eq!(
        schema["connector_return_targets"],
        json!(CONNECTOR_RETURN_TARGETS.to_vec())
    );
    assert_eq!(
        schema["connector_initiators"],
        json!(CONNECTOR_INITIATORS.to_vec())
    );
    assert_eq!(
        schema["redact_exact_keys"],
        json!(REDACT_EXACT_KEYS.to_vec())
    );
    assert_eq!(schema["connector_rpc_methods"], json!(RPC_METHODS.to_vec()));
    assert_eq!(
        schema["account_creates_guest"],
        json!({"status": false, "connect": true})
    );
    assert_eq!(schema["reissue_reasons"], json!(REISSUE_REASONS.to_vec()));
    assert_eq!(schema["error_reasons"]["not_owner"], "NOT_OWNER");
    assert_eq!(
        schema["error_reasons"]["unsupported_runtime"],
        "UNSUPPORTED_RUNTIME"
    );
    assert_eq!(
        schema["execute_error_codes"]["CONNECTION_REQUIRED"],
        json!(["product", 409])
    );
    assert_eq!(
        schema["operation_deadline_seconds"],
        json!(OPERATION_DEADLINE_SECONDS)
    );
    assert_eq!(
        schema["watch_interval_seconds"],
        json!(WATCH_INTERVAL_SECONDS)
    );
    assert_eq!(
        schema["max_calls_per_dispatch"],
        json!(MAX_CALLS_PER_DISPATCH)
    );
    assert_eq!(
        schema["false_strings"],
        json!(["false", "0", "no", "off", ""])
    );
    assert_eq!(
        schema["error_codes"]["invalid_params"],
        json!(ERROR_INVALID_PARAMS)
    );
    assert_eq!(schema["error_codes"]["not_owner"], json!(ERROR_NOT_OWNER));
    assert_eq!(
        schema["error_codes"]["invalid_answer"],
        json!(ERROR_INVALID_ANSWER)
    );
    assert_eq!(
        schema["error_codes"]["unknown_operation"],
        json!(ERROR_UNKNOWN_OPERATION)
    );
    assert_eq!(
        schema["error_codes"]["connectors_unavailable"],
        json!(ERROR_CONNECTORS_UNAVAILABLE)
    );
    assert_eq!(
        schema["error_codes"]["unsupported_runtime"],
        json!(ERROR_UNSUPPORTED_RUNTIME)
    );
    assert_eq!(
        schema["error_codes"]["request_failed"],
        json!(ERROR_REQUEST_FAILED)
    );
    assert_eq!(
        schema["fact_keys"]["discovery"],
        json!(["available", "requested", "rows"])
    );
    assert_eq!(
        schema["fact_keys"]["transition"],
        json!(["kind", "from", "to", "actor", "deadline_reached", "targets"])
    );
    assert_eq!(
        schema["verdict_fields"]["discovery"],
        json!(["decision", "code", "connectors", "count"])
    );
    assert_eq!(
        schema["verdict_fields"]["ownership"],
        json!(["decision", "reason", "code", "bound_profile_key"])
    );
    assert_eq!(DEFAULT_PROFILE, "default");
}

#[test]
fn every_discovery_case_is_byte_equal() {
    let doc = fixture();
    let cases = cases(&doc, "discovery_cases");
    assert_eq!(cases.len(), 8);
    for case in cases {
        let name = case["name"].as_str().expect("name");
        let facts = ConnectorDiscoveryFacts::from_value(&case["input"]);
        let actual = serde_json::to_value(connector_discovery(&facts)).expect("serialize");
        assert_eq!(actual, case["expected"], "{name}");
    }
}

#[test]
fn every_transition_case_is_byte_equal() {
    let doc = fixture();
    let cases = cases(&doc, "transition_cases");
    assert_eq!(cases.len(), 9);
    for case in cases {
        let name = case["name"].as_str().expect("name");
        let facts = ConnectorTransitionFacts::from_value(&case["input"]);
        let actual = serde_json::to_value(connector_transition(&facts)).expect("serialize");
        assert_eq!(actual, case["expected"], "{name}");
    }
}

#[test]
fn every_frame_case_is_byte_equal() {
    let doc = fixture();
    let cases = cases(&doc, "frame_cases");
    assert_eq!(cases.len(), 11);
    for case in cases {
        let name = case["name"].as_str().expect("name");
        let facts = ConnectorFrameFacts::from_value(&case["input"]);
        let actual = serde_json::to_value(connector_frame(&facts)).expect("serialize");
        assert_eq!(actual, case["expected"], "{name}");
    }
}

#[test]
fn every_ownership_case_is_byte_equal() {
    let doc = fixture();
    let cases = cases(&doc, "ownership_cases");
    assert_eq!(cases.len(), 8);
    for case in cases {
        let name = case["name"].as_str().expect("name");
        let facts = ConnectorOwnershipFacts::from_value(&case["input"]);
        let actual = serde_json::to_value(connector_ownership(&facts)).expect("serialize");
        assert_eq!(actual, case["expected"], "{name}");
    }
}

#[test]
fn every_name_case_is_byte_equal() {
    let doc = fixture();
    let cases = cases(&doc, "name_cases");
    assert_eq!(cases.len(), 8);
    for case in cases {
        let name = case["name"].as_str().expect("name");
        let facts = ConnectorNameFacts::from_value(&case["input"]);
        let actual = serde_json::to_value(connector_name(&facts)).expect("serialize");
        assert_eq!(actual, case["expected"], "{name}");
    }
}

#[test]
fn every_redaction_case_is_byte_equal() {
    let doc = fixture();
    let cases = cases(&doc, "redaction_cases");
    assert_eq!(cases.len(), 8);
    for case in cases {
        let name = case["name"].as_str().expect("name");
        let facts = ConnectorRedactionFacts::from_value(&case["input"]);
        let actual = serde_json::to_value(connector_redaction(&facts)).expect("serialize");
        assert_eq!(actual, case["expected"], "{name}");
    }
}

#[test]
fn fail_closed_cases_are_recorded() {
    let doc = fixture();
    let discovery = find_case(&doc, "discovery_cases", "surface_gate_closed");
    assert_eq!(discovery["expected"]["code"], json!(4031));
    let discovery = find_case(&doc, "discovery_cases", "unknown_status_refused");
    assert_eq!(discovery["expected"]["code"], json!(5034));
    let discovery = find_case(
        &doc,
        "discovery_cases",
        "connected_without_status_defaults_active",
    );
    assert_eq!(
        discovery["expected"]["connectors"][0]["credential_status"],
        "active"
    );

    let frame = find_case(&doc, "frame_cases", "respond_foreign_op_refused");
    assert_eq!(frame["expected"]["reason"], "foreign_operation");
    let frame = find_case(&doc, "frame_cases", "update_foreign_op_ignored");
    assert_eq!(frame["expected"]["reason"], "foreign_operation");
    let frame = find_case(&doc, "frame_cases", "update_after_settled_ignored");
    assert_eq!(frame["expected"]["reason"], "settled");

    let ownership = find_case(&doc, "ownership_cases", "unbound_profile_refused");
    assert_eq!(ownership["expected"]["code"], json!(4001));
    let ownership = find_case(&doc, "ownership_cases", "foreign_profile_refused");
    assert_eq!(ownership["expected"]["reason"], "foreign_profile");
    assert_eq!(ownership["expected"]["bound_profile_key"], "");

    // A redaction verdict never carries a field value, only a key and an action.
    let redaction = cases(&doc, "redaction_cases");
    for case in redaction {
        for decision in case["expected"]["decisions"].as_array().expect("decisions") {
            let keys: Vec<&str> = decision
                .as_object()
                .expect("object")
                .keys()
                .map(String::as_str)
                .collect();
            assert_eq!(keys, vec!["key", "action"]);
        }
    }
}
