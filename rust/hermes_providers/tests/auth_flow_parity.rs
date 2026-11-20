//! Byte-equal replay of the recorded auth-flow fixtures
//! (`migration/fixtures/auth_flow.json`, written by `gen_auth_flow_fixtures.py`)
//! plus fail-closed and state-transition checks for the pure state machines.

use std::fs;
use std::path::PathBuf;

use hermes_providers::auth_flow::{
    AuthMode, CredentialEntry, CredentialSource, DeviceCodeFlow, DeviceCodeState, NoTokenEndpoint,
    PkceFlow, PkceState, SinkTokenEndpoint, TokenEndpoint, TokenOutcome, TokenRequest,
    TokenResponse, build_authorize_url, credential_precedence, is_device_code_expired,
    parse_token_response, pkce_challenge, refresh_needed,
};
use serde_json::{Value, json};

fn fixtures() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../migration/fixtures/auth_flow.json");
    let text = fs::read_to_string(path)
        .expect("fixture exists; regenerate with gen_auth_flow_fixtures.py");
    serde_json::from_str(&text).expect("JSON")
}

#[test]
fn auth_mode_parity() {
    for case in fixtures()["auth_modes"].as_array().expect("array") {
        let value = case["value"].as_str().expect("string");
        let expected = case["expected"].as_str().expect("string");
        let parsed = AuthMode::parse(Some(value)).expect("known auth_type");
        assert_eq!(parsed.as_str(), expected, "case={case}");
    }
}

#[test]
fn pkce_challenge_parity() {
    for case in fixtures()["pkce_challenge"].as_array().expect("array") {
        assert_eq!(
            pkce_challenge(case["verifier"].as_str().expect("string")),
            case["expected"].as_str().expect("string"),
            "case={case}"
        );
    }
}

#[test]
fn authorize_url_parity() {
    for case in fixtures()["authorize_url"].as_array().expect("array") {
        let params: Vec<(&str, &str)> = case["params"]
            .as_array()
            .expect("array")
            .iter()
            .map(|pair| {
                (
                    pair[0].as_str().expect("string"),
                    pair[1].as_str().expect("string"),
                )
            })
            .collect();
        assert_eq!(
            build_authorize_url(case["base"].as_str().expect("string"), &params),
            case["expected"].as_str().expect("string"),
            "case={case}"
        );
    }
}

#[test]
fn token_request_parity() {
    for case in fixtures()["token_request"].as_array().expect("array") {
        let request = match case["flow"].as_str().expect("string") {
            "device_code" => DeviceCodeFlow {
                client_id: case["client_id"].as_str().expect("string").to_string(),
                device_code: case["device_code"].as_str().expect("string").to_string(),
                user_code: "USER".to_string(),
                verification_uri: "https://example.test/device".to_string(),
                verification_uri_complete: String::new(),
                token_url: case["token_url"].as_str().expect("string").to_string(),
                started_at_ms: 0,
                now_ms: 0,
                expires_in_secs: 60,
            }
            .build_token_request(),
            "pkce" => {
                // The fixture stores the post-`#` portion as the exchange `code`.
                let code = case["authorization_code"].as_str().expect("string");
                let code = code.split_once('#').map_or(code, |(code, _)| code);
                PkceFlow {
                    client_id: case["client_id"].as_str().expect("string").to_string(),
                    authorize_base_url: "https://example.test/authorize".to_string(),
                    token_url: case["token_url"].as_str().expect("string").to_string(),
                    redirect_uri: case["redirect_uri"].as_str().expect("string").to_string(),
                    scope: "openid profile".to_string(),
                    state: "state".to_string(),
                    code_challenge: "challenge".to_string(),
                    code_verifier: case["code_verifier"].as_str().expect("string").to_string(),
                    authorization_code: code.to_string(),
                    received_state: case["received_state"]
                        .as_str()
                        .unwrap_or("state")
                        .to_string(),
                    received_at_ms: 0,
                    include_state: case["include_state"].as_bool().expect("bool"),
                }
                .build_token_request()
            }
            other => panic!("unknown flow: {other}"),
        };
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
fn refresh_predicate_parity() {
    for case in fixtures()["refresh_needed"].as_array().expect("array") {
        let expires = case["expires_at_ms"].as_i64();
        let now = case["now_ms"].as_i64().expect("int");
        let skew = case["skew_ms"].as_i64().expect("int");
        assert_eq!(
            refresh_needed(expires, now, skew),
            case["expected"].as_bool().expect("bool"),
            "case={case}"
        );
    }
}

#[test]
fn device_code_expired_parity() {
    for case in fixtures()["is_device_code_expired"]
        .as_array()
        .expect("array")
    {
        assert_eq!(
            is_device_code_expired(
                case["code"].as_str(),
                case["oauth_error_code"]
                    .as_str()
                    .filter(|code| !code.is_empty()),
            ),
            case["expected"].as_bool().expect("bool"),
            "case={case}"
        );
    }
}

#[test]
fn credential_precedence_parity() {
    for case in fixtures()["credential_precedence"]
        .as_array()
        .expect("array")
    {
        let entries: Vec<CredentialEntry<'_>> = case["entries"]
            .as_array()
            .expect("array")
            .iter()
            .map(|entry| CredentialEntry {
                source: CredentialSource::parse(entry["source"].as_str().expect("string"))
                    .expect("known source"),
                value: entry["value"].as_str().expect("string"),
            })
            .collect();
        assert_eq!(
            credential_precedence(&entries).map(|entry| entry.value),
            case["expected"].as_str(),
            "case={case}"
        );
    }
}

#[test]
fn fail_closed_defaults() {
    // NoTokenEndpoint never answers; the shared interpreter rejects the sentinel.
    let response = NoTokenEndpoint.post(&TokenRequest {
        url: "https://example.test/token".to_string(),
        body: json!({"grant_type": "device_code"}),
    });
    assert_eq!(
        response,
        TokenResponse {
            status: 0,
            body: Value::Null
        }
    );
    assert_eq!(parse_token_response(&response), TokenOutcome::Invalid);
    assert_eq!(AuthMode::parse(None), None);
    assert_eq!(AuthMode::parse(Some("external_process")), None);
    assert_eq!(CredentialSource::parse("unknown"), None);
    assert!(!is_device_code_expired(None, None));
    assert_eq!(
        credential_precedence(&[
            CredentialEntry {
                source: CredentialSource::Env,
                value: "  "
            },
            CredentialEntry {
                source: CredentialSource::Runtime,
                value: ""
            },
        ]),
        None
    );

    // An exhausted sink also fails closed.
    let sink = SinkTokenEndpoint::once(TokenResponse {
        status: 200,
        body: json!({"access_token": "tok"}),
    });
    let request = TokenRequest {
        url: "https://example.test/token".to_string(),
        body: json!({}),
    };
    assert_eq!(sink.post(&request).status, 200);
    assert_eq!(sink.post(&request).status, 0);
}

#[test]
fn device_flow_state_transitions() {
    let flow = DeviceCodeFlow {
        client_id: "cid".to_string(),
        device_code: "dev".to_string(),
        user_code: "USER".to_string(),
        verification_uri: "https://example.test/device".to_string(),
        verification_uri_complete: "https://example.test/device?user_code=USER".to_string(),
        token_url: "https://example.test/token".to_string(),
        started_at_ms: 0,
        now_ms: 1_000,
        expires_in_secs: 60,
    };
    assert_eq!(
        flow.build_authorize_url(),
        "https://example.test/device?user_code=USER"
    );

    let responses = vec![
        TokenResponse {
            status: 400,
            body: json!({"error": "authorization_pending"}),
        },
        TokenResponse {
            status: 400,
            body: json!({"error": "slow_down"}),
        },
        TokenResponse {
            status: 200,
            body: json!({"access_token": "tok", "refresh_token": "rt", "expires_in": 60}),
        },
    ];
    let sink = SinkTokenEndpoint::new(responses);
    let mut state = DeviceCodeState::Polling { polls: 0 };
    state = flow.next_step(&state, &sink);
    assert_eq!(state, DeviceCodeState::Polling { polls: 1 });
    state = flow.next_step(&state, &sink);
    assert_eq!(state, DeviceCodeState::Polling { polls: 2 });
    state = flow.next_step(&state, &sink);
    assert_eq!(
        state,
        DeviceCodeState::Approved {
            access_token: "tok".to_string(),
            refresh_token: Some("rt".to_string()),
            expires_at_ms: Some(61_000),
        }
    );
    // Terminal states are stable and never consume another response.
    assert_eq!(flow.next_step(&state, &sink), state);

    let expired = SinkTokenEndpoint::once(TokenResponse {
        status: 400,
        body: json!({"error": "expired_token"}),
    });
    assert_eq!(
        flow.next_step(&DeviceCodeState::Polling { polls: 0 }, &expired),
        DeviceCodeState::Expired
    );
    let denied = SinkTokenEndpoint::once(TokenResponse {
        status: 400,
        body: json!({"error": "access_denied"}),
    });
    assert_eq!(
        flow.next_step(&DeviceCodeState::Polling { polls: 0 }, &denied),
        DeviceCodeState::Denied {
            message: "access_denied".to_string()
        }
    );

    // A closed deadline fails closed without calling the endpoint at all.
    let late = DeviceCodeFlow {
        now_ms: 60_000,
        ..flow.clone()
    };
    assert_eq!(
        late.next_step(
            &DeviceCodeState::Polling { polls: 0 },
            &SinkTokenEndpoint::new(vec![])
        ),
        DeviceCodeState::Expired
    );
}

#[test]
fn pkce_state_transitions() {
    let mut flow = PkceFlow {
        client_id: "cid".to_string(),
        authorize_base_url: "https://example.test/authorize".to_string(),
        token_url: "https://example.test/token".to_string(),
        redirect_uri: "http://127.0.0.1:1455/callback".to_string(),
        scope: "openid profile".to_string(),
        state: "expected".to_string(),
        code_challenge: "challenge".to_string(),
        code_verifier: "verifier".to_string(),
        authorization_code: "code".to_string(),
        received_state: "wrong".to_string(),
        received_at_ms: 1_000,
        include_state: false,
    };
    let success = TokenResponse {
        status: 200,
        body: json!({"access_token": "tok", "expires_in": 30}),
    };

    // CSRF mismatch fails before any HTTP result is used.
    assert_eq!(
        flow.next_step(
            &PkceState::AwaitingCode,
            &SinkTokenEndpoint::once(success.clone())
        ),
        PkceState::Failed
    );
    flow.received_state = "expected".to_string();
    assert!(flow.csrf_valid());
    let exchanged = flow.next_step(
        &PkceState::AwaitingCode,
        &SinkTokenEndpoint::once(success.clone()),
    );
    assert_eq!(
        exchanged,
        PkceState::Exchanged {
            access_token: "tok".to_string(),
            refresh_token: None,
            expires_at_ms: Some(31_000),
        }
    );
    assert_eq!(
        flow.next_step(&exchanged, &SinkTokenEndpoint::once(success)),
        exchanged
    );

    // Non-success responses fail closed for the one-shot PKCE exchange.
    let mut rejected = flow.clone();
    rejected.authorization_code.clear();
    assert_eq!(
        rejected.next_step(
            &PkceState::AwaitingCode,
            &SinkTokenEndpoint::once(TokenResponse {
                status: 200,
                body: json!({"access_token": "tok"}),
            }),
        ),
        PkceState::Failed
    );
}
