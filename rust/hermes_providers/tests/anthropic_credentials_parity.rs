//! Byte-equal replay of recorded Python Anthropic credential-decision fixtures.
//!
//! Fixture source: `migration/gen_anthropic_credentials_fixtures.py` records the
//! pinned Python helpers (all impure facts injected) into
//! `migration/fixtures/anthropic_credentials.json`. The module is imported by
//! path (not re-exported from the crate root) so this suite does not require a
//! lib.rs change to be written.

use std::fs;
use std::path::PathBuf;

use hermes_providers::anthropic_credentials::{
    AnthropicCredFacts, AnthropicCredVerdict, OAuthErrorState, OAuthTokenState, available_token,
    decode_keychain_attr, evaluate, merge_credentials_payload, merge_keychain_credential_payload,
    native_fallback_token, oauth_http_error, oauth_token_state, prefer_refreshable_token,
    resolve_claude_code_token_decision, select_claude_code_credentials,
};
use serde_json::{Value, json};

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/anthropic_credentials.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "fixture missing at {}: {e}; regenerate with gen_anthropic_credentials_fixtures.py",
            path.display()
        )
    });
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn expected_verdict(case: &Value) -> AnthropicCredVerdict {
    let exp = &case["expected"];
    let token = &exp["token_state"];
    let error = &exp["oauth_error"];
    let mirror_argv = exp["mirror_argv"]
        .as_array()
        .expect("mirror_argv is an array")
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    let string_or_none = |value: &Value| -> Option<String> { value.as_str().map(str::to_string) };
    AnthropicCredVerdict {
        keychain_attr: exp["keychain_attr"]
            .as_str()
            .expect("keychain_attr string")
            .to_string(),
        mirror_argv,
        mirror_stdin: exp["mirror_stdin"]
            .as_str()
            .expect("mirror_stdin string")
            .to_string(),
        keychain_merge: exp["keychain_merge"].clone(),
        token_state: OAuthTokenState {
            access_token: token["access_token"].clone(),
            refresh_token: token["refresh_token"].clone(),
            expires_at_ms: token["expires_at_ms"].as_i64().expect("expires_at_ms int"),
        },
        oauth_error: OAuthErrorState {
            status: error["status"].as_i64().expect("status int"),
            code: error["code"].as_str().expect("code string").to_string(),
            description: error["description"]
                .as_str()
                .expect("description string")
                .to_string(),
            message: error["message"]
                .as_str()
                .expect("message string")
                .to_string(),
            relogin_required: error["relogin_required"].as_bool().expect("bool"),
            terminal: error["terminal"].as_bool().expect("bool"),
        },
        selected_credential: match exp.get("selected_credential") {
            Some(value) if !value.is_null() => Some(value.clone()),
            _ => None,
        },
        creds_file_merge: exp["creds_file_merge"].clone(),
        preferred_token: string_or_none(&exp["preferred_token"]),
        available_token: string_or_none(&exp["available_token"]),
        fallback_token: exp["fallback_token"]
            .as_str()
            .expect("fallback_token string")
            .to_string(),
        resolved_cc_token: string_or_none(&exp["resolved_cc_token"]),
    }
}

#[test]
fn verdict_parity() {
    let cases = fixture();
    let cases = cases.as_array().expect("fixture is an array");
    assert!((15..=25).contains(&cases.len()));
    for case in cases {
        let facts = AnthropicCredFacts::from_value(&case["facts"]);
        assert_eq!(evaluate(&facts), expected_verdict(case), "case={case}");
    }
}

#[test]
fn each_helper_parity() {
    for case in fixture().as_array().expect("fixture is an array") {
        let facts = AnthropicCredFacts::from_value(&case["facts"]);
        let expected = expected_verdict(case);
        assert_eq!(
            decode_keychain_attr(facts.kc_attr_hex.as_deref(), facts.kc_attr_text.as_deref()),
            expected.keychain_attr,
            "case={case}"
        );
        assert_eq!(
            oauth_token_state(
                &facts.token_result,
                &facts.fallback_refresh_token,
                facts.now_ms
            ),
            expected.token_state,
            "case={case}"
        );
        assert_eq!(
            oauth_http_error(
                facts.error_status,
                &facts.error_body,
                &facts.error_what,
                facts.error_is_oauth
            ),
            expected.oauth_error,
            "case={case}"
        );
        assert_eq!(
            merge_keychain_credential_payload(
                &facts.keychain_existing,
                &facts.access_token,
                &facts.refresh_token,
                facts.expires_at_ms
            ),
            expected.keychain_merge,
            "case={case}"
        );
        assert_eq!(
            select_claude_code_credentials(
                facts.adopt_external_logins,
                facts.kc_creds.as_ref(),
                facts.file_creds.as_ref(),
                facts.kc_valid,
                facts.file_valid
            ),
            expected.selected_credential,
            "case={case}"
        );
        assert_eq!(
            merge_credentials_payload(
                &facts.creds_file_existing,
                &facts.access_token,
                &facts.refresh_token,
                facts.expires_at_ms,
                facts.scopes.as_deref()
            ),
            expected.creds_file_merge,
            "case={case}"
        );
        assert_eq!(
            prefer_refreshable_token(
                &facts.env_token,
                facts.creds_has_refresh,
                facts.cc_resolved_token.as_deref()
            ),
            expected.preferred_token,
            "case={case}"
        );
        assert_eq!(
            available_token(
                facts.pool_token.as_deref(),
                facts.token_model.as_deref(),
                facts.token_blocked
            ),
            expected.available_token,
            "case={case}"
        );
        assert_eq!(
            native_fallback_token(
                facts.native_azure_host,
                facts.native_resolved_token.as_deref()
            ),
            expected.fallback_token,
            "case={case}"
        );
        assert_eq!(
            resolve_claude_code_token_decision(
                facts.cc_spent,
                facts.kc_valid,
                facts.cc_access_token.as_deref(),
                facts.cc_refreshed.as_deref()
            ),
            expected.resolved_cc_token,
            "case={case}"
        );
    }
}

#[test]
fn from_value_defaults_match_python_optional_arguments() {
    let facts = AnthropicCredFacts::from_value(&json!({}));
    assert!(facts.adopt_external_logins);
    assert!(facts.error_is_oauth);
    assert_eq!(facts.now_ms, 0);
    assert!(facts.kc_attr_hex.is_none());
    assert!(facts.scopes.is_none());
    assert_eq!(
        evaluate(&facts),
        AnthropicCredVerdict {
            keychain_attr: String::new(),
            mirror_argv: vec!["security".to_string(), "-i".to_string()],
            mirror_stdin:
                "add-generic-password -U -a \"\" -s \"Claude Code-credentials\" -X 7b7d\n"
                    .to_string(),
            keychain_merge: json!({"claudeAiOauth": {
                "accessToken": "", "refreshToken": "", "expiresAt": 0
            }}),
            token_state: OAuthTokenState {
                access_token: Value::String(String::new()),
                refresh_token: Value::String(String::new()),
                expires_at_ms: 3_600_000,
            },
            oauth_error: OAuthErrorState {
                status: 0,
                code: String::new(),
                description: String::new(),
                message: "Anthropic token  failed: HTTP 0 error".to_string(),
                relogin_required: false,
                terminal: false,
            },
            selected_credential: None,
            creds_file_merge: json!({"claudeAiOauth": {
                "accessToken": "", "refreshToken": "", "expiresAt": 0
            }}),
            preferred_token: None,
            available_token: None,
            fallback_token: String::new(),
            resolved_cc_token: None,
        }
    );

    let facts = AnthropicCredFacts::from_value(&json!({"now_ms": null, "mirror_account": null}));
    assert_eq!(facts.now_ms, 0);
    assert_eq!(facts.mirror_account, "");
}

#[test]
fn verdict_serializes_for_consumers() {
    let data = fixture();
    let case = &data[0];
    let verdict = evaluate(&AnthropicCredFacts::from_value(&case["facts"]));
    let wire = serde_json::to_value(&verdict).expect("verdict is serializable");
    assert_eq!(wire["keychain_attr"], "abcde");
    assert_eq!(wire["mirror_argv"][0], "security");
    assert_eq!(
        wire["token_state"]["expires_at_ms"],
        json!(1_700_003_600_000i64)
    );
}
