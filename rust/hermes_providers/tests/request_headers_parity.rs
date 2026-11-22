//! Byte-equal replay of recorded Python request-header fixtures.
//!
//! Fixture source: `migration/gen_request_headers_fixtures.py` records the
//! pinned Python's results into `migration/fixtures/request_headers.json`.

use std::fs;
use std::path::PathBuf;

use hermes_providers::{
    attribution_headers, bearer_auth_headers, beta_header, is_secret_header_name,
    merge_extra_headers, normalize_extra_headers, redact_header_credentials, set_extra_header,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/request_headers.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "fixture missing at {}: {e}; regenerate with gen_request_headers_fixtures.py",
            path.display()
        )
    });
    serde_json::from_str(&text).expect("fixture is JSON")
}

#[test]
fn construction_parity() {
    for case in fixture()["construction"].as_array().expect("array") {
        let func = case["func"].as_str().expect("func string");
        let input = &case["input"];
        let expected = &case["expected"];
        let got = match func {
            "normalize_extra_headers" => normalize_extra_headers(input),
            "merge_extra_headers" => merge_extra_headers(&input["existing"], &input["additions"]),
            "set_extra_header" => set_extra_header(
                &input["headers"],
                input["key"].as_str().expect("key"),
                input["value"].as_str().expect("value"),
            ),
            "beta_header" => {
                let betas: Vec<String> = input
                    .as_array()
                    .expect("array")
                    .iter()
                    .map(|v| v.as_str().unwrap_or("").to_string())
                    .collect();
                beta_header(&betas)
            }
            "attribution_headers" => attribution_headers(input.as_str().expect("version")),
            "bearer_auth_headers" => {
                let token = input.as_str().expect("token");
                bearer_auth_headers(if token.is_empty() { None } else { Some(token) })
            }
            other => panic!("unknown construction func: {other}"),
        };
        assert_eq!(&got, expected, "case={case}");
    }
}

#[test]
fn redaction_parity() {
    for case in fixture()["redaction"].as_array().expect("array") {
        let input = case["input"].as_str().expect("input string");
        let expected = case["expected"].as_str().expect("expected string");
        assert_eq!(redact_header_credentials(input), expected, "case={case}");
    }
}

#[test]
fn header_name_parity() {
    for case in fixture()["header_names"].as_array().expect("array") {
        let input = case["input"].as_str().expect("input string");
        let expected = case["expected"].as_bool().expect("bool");
        assert_eq!(is_secret_header_name(input), expected, "case={case}");
    }
}
