//! Byte-equal replay of recorded Python auth/credential fixtures
//! (`migration/fixtures/auth_pure.json`, written by `gen_auth_pure_fixtures.py`).

use std::fs;
use std::path::PathBuf;

use hermes_providers::auth::{
    AnthropicCredential, AnthropicRefreshError, AuthErrorShape, anthropic_route_is_oauth,
    claude_code_credentials_path, claude_code_token_valid, claude_oauth_record, fingerprint,
    has_usable_secret_with, is_actual_local_base_url, is_oauth_token, is_placeholder_shape,
    is_rate_limited_auth_error, is_terminal_anthropic_refresh_error, looks_like_openrouter_key,
    matches_key_prefix, model_level_key_env, normalize_actual_base_url, primary_failure_wording,
    spent_rotation_sidecar_path, spent_rotation_source_path,
};
use serde_json::Value;

fn fixtures() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../migration/fixtures/auth_pure.json");
    let text = fs::read_to_string(path)
        .expect("fixture exists; regenerate with gen_auth_pure_fixtures.py");
    serde_json::from_str(&text).expect("JSON")
}

fn expected_bool(case: &Value) -> Option<bool> {
    case["expected"].as_bool()
}

fn assert_bool(case: &Value, actual: bool) {
    assert_eq!(expected_bool(case), Some(actual), "case={case}");
}

fn assert_raises(case: &Value) {
    assert_eq!(
        case["expected"].as_str(),
        Some("raise"),
        "Python raised; Rust must error too: case={case}"
    );
}

#[test]
fn oauth_token_parity() {
    for case in fixtures()["is_oauth_token"].as_array().expect("array") {
        assert_bool(case, is_oauth_token(case["key"].as_str().expect("string")));
    }
}

#[test]
fn native_anthropic_host_parity() {
    for case in fixtures()["is_native_anthropic_host"]
        .as_array()
        .expect("array")
    {
        match hermes_providers::auth::is_native_anthropic_host(case["base_url"].as_str()) {
            Ok(actual) => assert_bool(case, actual),
            Err(_) => assert_raises(case),
        }
    }
}

#[test]
fn route_is_oauth_parity() {
    for case in fixtures()["route_is_oauth"].as_array().expect("array") {
        let credential = match case["credential_kind"].as_str().expect("string") {
            "text" => AnthropicCredential::Text(case["credential"].as_str()),
            "none" => AnthropicCredential::Text(None),
            "failing_callable" => AnthropicCredential::FailedSource,
            other => panic!("unknown credential_kind: {other}"),
        };
        match anthropic_route_is_oauth(
            case["base_url"].as_str(),
            credential,
            case["provider"].as_str(),
        ) {
            Ok(actual) => assert_bool(case, actual),
            Err(_) => assert_raises(case),
        }
    }
}

#[test]
fn fingerprint_parity() {
    for case in fixtures()["fingerprint"].as_array().expect("array") {
        // Non-string secrets (the 0 case) map to None like a non-str Python value.
        let secret = case["secret"].as_str();
        assert_eq!(
            fingerprint(secret),
            case["expected"].as_str().map(str::to_string),
            "case={case}"
        );
    }
}

#[test]
fn spent_rotation_sidecar_path_parity() {
    for case in fixtures()["spent_rotation_sidecar_path"]
        .as_array()
        .expect("array")
    {
        assert_eq!(
            spent_rotation_sidecar_path(case["source_path"].as_str().expect("string")),
            case["expected"].as_str().map(str::to_string),
            "case={case}"
        );
    }
}

#[test]
fn spent_rotation_source_path_parity() {
    for case in fixtures()["spent_rotation_source_path"]
        .as_array()
        .expect("array")
    {
        assert_eq!(
            spent_rotation_source_path(
                case["source"].as_str(),
                case["claude_code_path"].as_str().expect("string"),
                case["hermes_pkce_path"].as_str().expect("string"),
            ),
            case["expected"].as_str().map(str::to_string),
            "case={case}"
        );
    }
}

#[test]
fn claude_oauth_record_parity() {
    for case in fixtures()["claude_oauth_record"].as_array().expect("array") {
        let record = claude_oauth_record(&case["data"], case["source"].as_str().expect("string"));
        let expected = &case["expected"];
        match (&record, expected.is_null()) {
            (None, true) => {}
            (Some(record), false) => {
                assert_eq!(record.access_token, expected["accessToken"], "case={case}");
                assert_eq!(
                    record.refresh_token, expected["refreshToken"],
                    "case={case}"
                );
                assert_eq!(record.expires_at, expected["expiresAt"], "case={case}");
                assert_eq!(
                    record.source,
                    expected["source"].as_str().expect("string"),
                    "case={case}"
                );
            }
            _ => panic!("record presence mismatch: case={case}"),
        }
    }
}

#[test]
fn claude_code_credentials_path_parity() {
    for case in fixtures()["claude_code_credentials_path"]
        .as_array()
        .expect("array")
    {
        assert_eq!(
            claude_code_credentials_path(
                case["claude_config_dir"].as_str(),
                case["home"].as_str().expect("string"),
            ),
            case["expected"].as_str().expect("string"),
            "case={case}"
        );
    }
}

#[test]
fn claude_code_token_valid_parity() {
    for case in fixtures()["claude_code_token_valid"]
        .as_array()
        .expect("array")
    {
        let now = case["now_ms"].as_i64().expect("int");
        match claude_code_token_valid(&case["creds"], now) {
            Ok(actual) => assert_bool(case, actual),
            Err(_) => assert_raises(case),
        }
    }
}

#[test]
fn terminal_refresh_error_parity() {
    for case in fixtures()["is_terminal_anthropic_refresh_error"]
        .as_array()
        .expect("array")
    {
        let error = if case["kind"] == "oauth" {
            AnthropicRefreshError::Oauth {
                status: case["status"].as_i64().expect("int"),
                code: case["code"].as_str().expect("string"),
            }
        } else {
            AnthropicRefreshError::Other
        };
        assert_bool(case, is_terminal_anthropic_refresh_error(&error));
    }
}

#[test]
fn actual_local_base_url_parity() {
    for case in fixtures()["is_actual_local_base_url"]
        .as_array()
        .expect("array")
    {
        assert_bool(case, is_actual_local_base_url(case["base_url"].as_str()));
    }
}

#[test]
fn normalize_actual_base_url_parity() {
    for case in fixtures()["normalize_actual_base_url"]
        .as_array()
        .expect("array")
    {
        assert_eq!(
            normalize_actual_base_url(case["base_url"].as_str()),
            case["expected"].as_str().expect("string"),
            "case={case}"
        );
    }
}

#[test]
fn secret_shape_parity() {
    for case in fixtures()["is_placeholder_shape"]
        .as_array()
        .expect("array")
    {
        assert_bool(
            case,
            is_placeholder_shape(case["value"].as_str().expect("string")),
        );
    }
    for case in fixtures()["has_usable_secret"].as_array().expect("array") {
        // Non-string values (the 12345 case) map to None like a non-str Python value.
        let value = case["value"].as_str();
        let min_length = case["min_length"].as_u64().expect("int") as usize;
        assert_bool(case, has_usable_secret_with(value, min_length));
    }
}

#[test]
fn key_prefix_parity() {
    for case in fixtures()["matches_key_prefix"].as_array().expect("array") {
        assert_bool(
            case,
            matches_key_prefix(
                case["provider_id"].as_str().expect("string"),
                case["val"].as_str().expect("string"),
            ),
        );
    }
    for case in fixtures()["looks_like_openrouter_key"]
        .as_array()
        .expect("array")
    {
        assert_bool(case, looks_like_openrouter_key(case["value"].as_str()));
    }
}

#[test]
fn model_level_key_env_parity() {
    for case in fixtures()["model_level_key_env"].as_array().expect("array") {
        // Only the "ok" load path hands a model config over; "none"/"raise" mean no config.
        let model_cfg = if case["load_result"] == "ok" {
            Some(&case["model_cfg"])
        } else {
            None
        };
        assert_eq!(
            model_level_key_env(case["provider_id"].as_str().expect("string"), model_cfg),
            case["expected"].as_str().expect("string"),
            "case={case}"
        );
    }
}

fn auth_error_shape(value: &Value) -> AuthErrorShape<'_> {
    AuthErrorShape {
        is_auth_error: value["kind"] == "auth",
        relogin_required: value["relogin_required"].as_bool().unwrap_or(false),
        code: value["code"].as_str(),
    }
}

#[test]
fn auth_error_wording_parity() {
    for case in fixtures()["is_rate_limited_auth_error"]
        .as_array()
        .expect("array")
    {
        let shape = auth_error_shape(&case["shape"]);
        assert_bool(case, is_rate_limited_auth_error(&shape));
    }
    for case in fixtures()["primary_failure_wording"]
        .as_array()
        .expect("array")
    {
        let (log, user) = primary_failure_wording(&auth_error_shape(&case["shape"]));
        assert_eq!(log, case["log"].as_str().expect("string"), "case={case}");
        assert_eq!(user, case["user"].as_str().expect("string"), "case={case}");
    }
}
