//! Byte-equal replay of the recorded bounded-response fixtures
//! (`migration/fixtures/bounded_response.json`, written by
//! `gen_bounded_response_fixtures.py`) plus pure-helper checks.
//!
//! Nothing here opens a socket, reads a clock or touches the filesystem beyond
//! loading the fixture: every chunk and every out-of-band outcome comes from a
//! case in the file, injected into `drain_bounded`.

use std::fs;
use std::path::PathBuf;

use hermes_providers::{
    BoundedFacts, BoundedVerdict, DEFAULT_ERROR_BODY_MAX_BYTES, DEFAULT_ERROR_BODY_TIMEOUT_S,
    classify_verdict, decode_replaced, drain_bounded, remaining_budget,
};
use serde_json::Value;

fn fixtures() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/bounded_response.json");
    let text = fs::read_to_string(path)
        .expect("fixture exists; regenerate with gen_bounded_response_fixtures.py");
    serde_json::from_str(&text).expect("JSON")
}

/// Fixture chunks are hex-encoded so arbitrary bytes (including invalid UTF-8)
/// survive the JSON round-trip.
fn unhex(text: &str) -> Vec<u8> {
    text.as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            let hi = char::from(pair[0]).to_digit(16).expect("hex digit");
            let lo = char::from(pair[1]).to_digit(16).expect("hex digit");
            ((hi << 4) | lo) as u8
        })
        .collect()
}

fn verdict(name: &str) -> BoundedVerdict {
    match name {
        "Complete" => BoundedVerdict::Complete,
        "Truncated" => BoundedVerdict::Truncated,
        "TimedOut" => BoundedVerdict::TimedOut,
        "TransportError" => BoundedVerdict::TransportError,
        other => panic!("unknown verdict: {other}"),
    }
}

#[test]
fn bounded_drain_parity() {
    let root = fixtures();
    for case in root["cases"].as_array().expect("array") {
        let chunks = case["chunks"]
            .as_array()
            .expect("array")
            .iter()
            .map(|item| unhex(item.as_str().expect("hex string")))
            .collect();
        let facts = BoundedFacts {
            max_bytes: case["max_bytes"].as_u64().expect("u64") as usize,
            chunks,
            timed_out: case["timed_out"].as_bool().expect("bool"),
            transport_error: case["transport_error"].as_bool().expect("bool"),
        };

        let result = drain_bounded(&facts);
        let expected = &case["expected"];
        let label = || format!("case={case}");

        assert_eq!(
            result.text,
            expected["text"].as_str().expect("string"),
            "{}",
            label()
        );
        assert_eq!(
            result.byte_count,
            expected["byte_count"].as_u64().expect("u64") as usize,
            "{}",
            label()
        );
        assert_eq!(
            result.truncated,
            expected["truncated"].as_bool().expect("bool"),
            "{}",
            label()
        );
        assert_eq!(
            result.verdict,
            verdict(expected["verdict"].as_str().expect("string")),
            "{}",
            label()
        );
        assert_eq!(result.within_cap(), !result.truncated, "{}", label());
        assert_eq!(
            result.verdict.as_str(),
            expected["verdict"].as_str().expect("string"),
            "{}",
            label()
        );
    }
}

#[test]
fn constants_and_pure_helpers_parity() {
    let meta = &fixtures()["meta"];
    assert_eq!(
        DEFAULT_ERROR_BODY_MAX_BYTES,
        meta["default_error_body_max_bytes"].as_u64().expect("u64") as usize
    );
    assert_eq!(
        DEFAULT_ERROR_BODY_TIMEOUT_S,
        meta["default_error_body_timeout_s"].as_f64().expect("f64")
    );

    assert_eq!(remaining_budget(10, 4), 6);
    assert_eq!(remaining_budget(5, 5), 0);
    assert_eq!(remaining_budget(4, 10), 0);

    assert_eq!(
        classify_verdict(false, false, false),
        BoundedVerdict::Complete
    );
    assert_eq!(
        classify_verdict(true, false, false),
        BoundedVerdict::Truncated
    );
    assert_eq!(
        classify_verdict(true, true, false),
        BoundedVerdict::TimedOut
    );
    assert_eq!(
        classify_verdict(true, true, true),
        BoundedVerdict::TransportError
    );

    assert_eq!(decode_replaced(b"abc"), "abc");
    assert_eq!(decode_replaced(&[0x62, 0xad, 0x62]), "b\u{fffd}b");
}
