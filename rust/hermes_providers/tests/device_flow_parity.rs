//! Byte-equal replay of the recorded device-flow fixtures
//! (`migration/fixtures/device_flow.json`, written by `gen_device_flow_fixtures.py`)
//! plus fail-closed / replay-sink checks for the pure decisions.

use std::fs;
use std::path::PathBuf;

use hermes_providers::device_flow::{
    DeviceCodeFacts, DeviceCodeState, DeviceTokenEndpoint, DeviceTokenRequest, DeviceTokenResponse,
    NoDeviceTokenEndpoint, PollDecision, SinkDeviceTokenEndpoint, build_exchange_request,
    classify_poll, device_code_state_from_facts, refresh_decision, slow_down_interval,
};
use serde_json::{Value, json};

fn fixtures() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../migration/fixtures/device_flow.json");
    let text = fs::read_to_string(path)
        .expect("fixture exists; regenerate with gen_device_flow_fixtures.py");
    serde_json::from_str(&text).expect("JSON")
}

fn state_from_value(value: &Value) -> DeviceCodeState {
    DeviceCodeState {
        device_code: value["device_code"].as_str().expect("string").to_string(),
        user_code: value["user_code"].as_str().expect("string").to_string(),
        verification_uri: value["verification_uri"]
            .as_str()
            .expect("string")
            .to_string(),
        expires_at_ms: value["expires_at_ms"].as_i64().expect("int"),
        interval_ms: value["interval_ms"].as_i64().expect("int"),
        token_url: value["token_url"].as_str().expect("string").to_string(),
        client_id: value["client_id"].as_str().expect("string").to_string(),
    }
}

fn state_json(state: &DeviceCodeState) -> Value {
    json!({
        "device_code": state.device_code,
        "user_code": state.user_code,
        "verification_uri": state.verification_uri,
        "expires_at_ms": state.expires_at_ms,
        "interval_ms": state.interval_ms,
        "token_url": state.token_url,
        "client_id": state.client_id,
    })
}

fn decision_json(decision: &PollDecision) -> Value {
    match decision {
        PollDecision::Pending => json!({"kind": "pending"}),
        PollDecision::Expired => json!({"kind": "expired"}),
        PollDecision::Denied { error } => json!({"kind": "denied", "error": error}),
        PollDecision::Success {
            access_token,
            refresh_token,
            expires_at_ms,
        } => json!({
            "kind": "success",
            "access_token": access_token,
            "refresh_token": refresh_token,
            "expires_at_ms": expires_at_ms,
        }),
    }
}

#[test]
fn device_code_state_parity() {
    for case in fixtures()["device_code_state"].as_array().expect("array") {
        let state = device_code_state_from_facts(&DeviceCodeFacts {
            started_at_ms: case["started_at_ms"].as_i64().expect("int"),
            device_code: case["device_code"].as_str().expect("string"),
            user_code: case["user_code"].as_str().expect("string"),
            verification_uri: case["verification_uri"].as_str().expect("string"),
            token_url: case["token_url"].as_str().expect("string"),
            client_id: case["client_id"].as_str().expect("string"),
            expires_in_secs: case["expires_in"].as_i64().expect("int"),
            interval_secs: case["interval"].as_i64().expect("int"),
        });
        assert_eq!(state_json(&state), case["expected"], "case={case}");
    }
}

#[test]
fn classify_poll_parity() {
    for case in fixtures()["classify_poll"].as_array().expect("array") {
        let state = state_from_value(&case["state"]);
        let decision = classify_poll(
            &case["response"],
            case["now_ms"].as_i64().expect("int"),
            &state,
        );
        assert_eq!(decision_json(&decision), case["expected"], "case={case}");
    }
}

#[test]
fn slow_down_interval_parity() {
    for case in fixtures()["slow_down_interval"].as_array().expect("array") {
        assert_eq!(
            slow_down_interval(case["current_ms"].as_i64().expect("int")),
            case["expected"].as_i64().expect("int"),
            "case={case}"
        );
    }
}

#[test]
fn build_exchange_request_parity() {
    for case in fixtures()["build_exchange_request"]
        .as_array()
        .expect("array")
    {
        let state = state_from_value(&case["state"]);
        let request =
            build_exchange_request(&state, case["injected_code"].as_str().expect("string"));
        assert_eq!(
            request.url,
            case["expected_url"].as_str().expect("string"),
            "case={case}"
        );
        assert_eq!(
            serde_json::to_string(&request.body).expect("serializable"),
            case["expected_body"].as_str().expect("string"),
            "case={case}"
        );
    }
}

#[test]
fn refresh_decision_parity() {
    for case in fixtures()["refresh_decision"].as_array().expect("array") {
        let scopes: Vec<&str> = case["scopes"]
            .as_array()
            .expect("array")
            .iter()
            .map(|scope| scope.as_str().expect("string"))
            .collect();
        assert_eq!(
            refresh_decision(
                case["expires_at_ms"].as_i64(),
                case["now_ms"].as_i64().expect("int"),
                case["skew_ms"].as_i64().expect("int"),
                &scopes,
            ),
            case["expected"].as_bool().expect("bool"),
            "case={case}"
        );
    }
}

#[test]
fn fail_closed_defaults_and_replay_sink() {
    // NoDeviceTokenEndpoint never answers; the sentinel carries no token.
    let response = NoDeviceTokenEndpoint.post(&DeviceTokenRequest {
        url: "https://example.test/token".to_string(),
        body: json!({"grant_type": "device_code"}),
    });
    assert_eq!(
        response,
        DeviceTokenResponse {
            status: 0,
            body: Value::Null
        }
    );

    // An exhausted sink also fails closed, and terminal states consume one response each.
    let sink = SinkDeviceTokenEndpoint::once(DeviceTokenResponse {
        status: 200,
        body: json!({"access_token": "tok"}),
    });
    let request = DeviceTokenRequest {
        url: "https://example.test/token".to_string(),
        body: json!({}),
    };
    assert_eq!(sink.post(&request).status, 200);
    assert_eq!(sink.post(&request).status, 0);

    // The +5s step saturates at the 30s ceiling; an unknown error fails closed.
    assert_eq!(slow_down_interval(i64::MAX), 30_000);
    let state = state_from_value(&fixtures()["classify_poll"][0]["state"]);
    assert_eq!(
        classify_poll(&json!({"error": "server_error"}), 1_000, &state),
        PollDecision::Denied {
            error: "server_error".to_string()
        }
    );
}
