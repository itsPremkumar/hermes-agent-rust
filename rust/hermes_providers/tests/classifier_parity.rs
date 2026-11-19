//! Byte-equal replay of recorded Python API-error classification fixtures.

use std::fs;
use std::path::PathBuf;

use hermes_providers::classifier::{CtxFlags, ErrorInputWithCtx, classify_api_error_with_ctx};
use serde_json::Value;

fn fixtures() -> Vec<Value> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/error_classifier.json");
    let text = fs::read_to_string(path)
        .expect("fixture exists; regenerate with gen_error_classifier_fixtures.py");
    serde_json::from_str(&text).expect("JSON array")
}

#[test]
fn classifier_parity() {
    let mut failures = Vec::new();
    for case in fixtures() {
        let id = case["id"].as_str().expect("id");
        let message = case["message"].as_str().expect("message");
        let status = case["status"].as_i64();
        let provider = case["provider"].as_str().expect("provider");
        let model = case["model"].as_str().expect("model");

        let body = &case["body"];
        let error_obj = if body.is_null() {
            &Value::Null
        } else {
            &body["error"]
        };
        let body_message = error_obj["message"].as_str();
        let body_code = error_obj["code"].as_str();
        let body_status = error_obj["status_code"].as_i64().or_else(|| {
            error_obj["status"]
                .as_i64()
                .filter(|v| *v >= 400 && *v < 600)
        });

        let base_url = case["base_url"].as_str().unwrap_or("");
        let error_class = case["error_class"].as_str().unwrap_or("");
        let off_route_host = case["off_route_host"].as_str().unwrap_or("");
        let welcome_route_kind = case["welcome_route_kind"].as_str().unwrap_or("");
        let flags = &case["ctx_flags"];
        let got = classify_api_error_with_ctx(&ErrorInputWithCtx {
            status_code: status,
            message,
            body_message,
            body_code,
            body_status_code: body_status,
            provider,
            model,
            base_url,
            error_class,
            off_route_host,
            welcome_route_kind,
            ctx_flags: CtxFlags {
                anonymous: flags["anonymous"].as_bool().unwrap_or(false),
                welcome_host: flags["welcome_host"].as_bool().unwrap_or(false),
                openrouter_upstream: flags["openrouter_upstream"].as_bool().unwrap_or(false),
            },
        });
        let expected = &case["expected"];
        let fields = [
            (
                "reason",
                got.reason.as_str(),
                expected["reason"].as_str().expect("reason"),
            ),
            (
                "message",
                got.message.as_str(),
                expected["message"].as_str().expect("message"),
            ),
        ];
        for (name, actual, want) in fields {
            if actual != want {
                failures.push(format!("{id}: {name}: got {actual:?}, want {want:?}"));
            }
        }
        let flags = [
            (
                "status_code",
                got.status_code,
                expected["status_code"].as_i64(),
            ),
            (
                "retryable",
                Some(got.retryable as i64),
                expected["retryable"].as_bool().map(|b| b as i64),
            ),
            (
                "compress",
                Some(got.should_compress as i64),
                expected["should_compress"].as_bool().map(|b| b as i64),
            ),
            (
                "rotate",
                Some(got.should_rotate_credential as i64),
                expected["should_rotate_credential"]
                    .as_bool()
                    .map(|b| b as i64),
            ),
            (
                "fallback",
                Some(got.should_fallback as i64),
                expected["should_fallback"].as_bool().map(|b| b as i64),
            ),
        ];
        for (name, actual, want) in flags {
            if actual != want {
                failures.push(format!("{id}: {name}: got {actual:?}, want {want:?}"));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "classifier parity failures:\n{}",
        failures.join("\n")
    );
}
