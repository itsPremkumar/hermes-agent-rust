//! Byte-equal replay of the recorded media-handling fixtures
//! (`migration/fixtures/media_handling.json`, written by
//! `gen_media_handling_fixtures.py`) plus fail-closed transport checks.
//!
//! Nothing in this file opens a socket or writes to a real `~/.hermes`: every
//! fact (cache dir, response body, private/blocked host answers) comes from the
//! fixture or an injected sink.

use std::fs;
use std::path::PathBuf;

use hermes_providers::media::{
    MAX_SAVE_URL_REDIRECTS, MediaFetchRequest, MediaFetchResponse, MediaTransport,
    NoMediaTransport, REDIRECT_STATUS_CODES, RedirectDecision, RedirectPolicy, SinkMediaTransport,
    cache_path, classify_redirect, content_type_extension, is_redirect_status, size_limit_check,
};
use serde_json::Value;

fn fixtures() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/media_handling.json");
    let text = fs::read_to_string(path)
        .expect("fixture exists; regenerate with gen_media_handling_fixtures.py");
    serde_json::from_str(&text).expect("JSON")
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .expect("array")
        .iter()
        .map(|item| item.as_str().expect("string").to_string())
        .collect()
}

fn decision(name: &str) -> RedirectDecision {
    match name {
        "Allow" => RedirectDecision::Allow,
        "AllowUpgrade" => RedirectDecision::AllowUpgrade,
        "DenyCrossHost" => RedirectDecision::DenyCrossHost,
        "DenyPrivateIp" => RedirectDecision::DenyPrivateIp,
        "DenyAlwaysBlocked" => RedirectDecision::DenyAlwaysBlocked,
        "DenyUnsupportedScheme" => RedirectDecision::DenyUnsupportedScheme,
        other => panic!("unknown decision: {other}"),
    }
}

#[test]
fn cache_path_parity() {
    for case in fixtures()["cache_path"].as_array().expect("array") {
        assert_eq!(
            cache_path(
                case["url"].as_str().expect("string"),
                case["cache_dir"].as_str().expect("string"),
            ),
            case["expected"].as_str().expect("string"),
            "case={case}"
        );
    }
}

#[test]
fn content_type_extension_parity() {
    for case in fixtures()["content_type_extension"]
        .as_array()
        .expect("array")
    {
        assert_eq!(
            content_type_extension(case["mime"].as_str().expect("string")),
            case["expected"].as_str().expect("string"),
            "case={case}"
        );
    }
}

#[test]
fn size_limit_check_parity() {
    for case in fixtures()["size_limit_check"].as_array().expect("array") {
        let byte_len = case["byte_len"].as_u64().expect("u64");
        let limit = case["limit"].as_u64().expect("u64");
        let verdict = size_limit_check(byte_len, limit);
        assert_eq!(
            verdict.is_ok(),
            case["allowed"].as_bool().expect("bool"),
            "case={case}"
        );
        if let Err(error) = verdict {
            assert_eq!(
                error.message(
                    case["label"].as_str().expect("string"),
                    case["url"].as_str().expect("string"),
                ),
                case["error"].as_str().expect("string"),
                "case={case}"
            );
        }
    }
}

#[test]
fn classify_redirect_parity() {
    for case in fixtures()["classify_redirect"].as_array().expect("array") {
        let policy = RedirectPolicy {
            current_scheme: case["current_scheme"].as_str().expect("string").to_string(),
            current_host: case["current_host"].as_str().expect("string").to_string(),
            private_hosts: strings(&case["private_hosts"]),
            blocked_hosts: strings(&case["blocked_hosts"]),
        };
        let expected = decision(case["expected"].as_str().expect("string"));
        let actual = classify_redirect(case["target"].as_str().expect("string"), &policy);
        assert_eq!(actual, expected, "case={case}");
        // The verdict's allowed() agrees with the decision's own variants.
        assert_eq!(actual.allowed(), expected.allowed(), "case={case}");
    }
}

#[test]
fn redirect_constants_parity() {
    let meta = &fixtures()["meta"];
    let codes: Vec<u16> = meta["redirect_status_codes"]
        .as_array()
        .expect("array")
        .iter()
        .map(|item| item.as_u64().expect("u64") as u16)
        .collect();
    assert_eq!(REDIRECT_STATUS_CODES.to_vec(), codes);
    assert_eq!(
        meta["max_save_url_redirects"].as_u64().expect("u64") as u32,
        MAX_SAVE_URL_REDIRECTS
    );
    for code in REDIRECT_STATUS_CODES {
        assert!(is_redirect_status(code));
    }
    assert!(!is_redirect_status(200));
    assert!(!is_redirect_status(304));
}

#[test]
fn fail_closed_media_transport() {
    // The default transport answers nothing and writes nothing.
    let request = MediaFetchRequest {
        url: "https://cdn.example.test/gen/img-1.png".to_string(),
        label: "Image".to_string(),
        max_bytes: 25 * 1024 * 1024,
    };
    let empty = NoMediaTransport.fetch(&request);
    assert_eq!(
        empty,
        MediaFetchResponse {
            status: 0,
            content_type: String::new(),
            location: None,
            body: Vec::new(),
        }
    );
    assert_eq!(NoMediaTransport.save("/tmp/cache/images/x.png", b"png"), 0);

    // A sink replays its queue, records saves, then fails closed when exhausted.
    let response = MediaFetchResponse {
        status: 200,
        content_type: "image/png".to_string(),
        location: None,
        body: b"png".to_vec(),
    };
    let sink = SinkMediaTransport::once(response.clone());
    assert_eq!(sink.fetch(&request), response);
    assert_eq!(sink.fetch(&request).status, 0);
    assert_eq!(sink.fetch(&request).body, Vec::<u8>::new());

    let written = sink.save("/tmp/cache/images/x.png", b"png");
    assert_eq!(written, 3);
    assert_eq!(sink.saves().len(), 1);
    assert_eq!(sink.saves()[0].path, "/tmp/cache/images/x.png");
    assert_eq!(sink.saves()[0].bytes, b"png".to_vec());

    // An empty queue fails closed on the very first fetch.
    let empty_sink = SinkMediaTransport::new(vec![]);
    assert_eq!(empty_sink.fetch(&request).status, 0);
    assert!(empty_sink.saves().is_empty());
}
