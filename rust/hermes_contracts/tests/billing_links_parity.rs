//! F3 billing-links gate: the pure Rust helpers must replay, byte-for-byte,
//! every case recorded from the pinned Python sources in
//! `migration/fixtures/billing_links.json`.

use std::fs;
use std::path::PathBuf;

use hermes_contracts::billing_links::{
    LinkFacts, LinkVerdict, base_url_host_matches, build_billing_block, is_nous_inference_route,
    resolve_provider_link,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/billing_links.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "fixture missing at {}: {error}; regenerate with gen_billing_links_fixtures.py",
            path.display()
        )
    });
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn name(case: &Value) -> &str {
    case["name"].as_str().expect("case name")
}

#[test]
fn host_matching_matches_python() {
    for case in fixture()["host_cases"].as_array().expect("cases") {
        let actual = base_url_host_matches(
            case["base_url"].as_str().expect("base_url"),
            case["domain"].as_str().expect("domain"),
        );
        assert_eq!(
            actual,
            case["expected"].as_bool().expect("expected"),
            "case={}",
            name(case)
        );
    }
}

#[test]
fn nous_route_classification_matches_python() {
    for case in fixture()["nous_route_cases"].as_array().expect("cases") {
        let actual = is_nous_inference_route(
            case["provider"].as_str().expect("provider"),
            case["base_url"].as_str().expect("base_url"),
        );
        assert_eq!(
            actual,
            case["expected"].as_bool().expect("expected"),
            "case={}",
            name(case)
        );
    }
}

#[test]
fn provider_link_resolution_matches_python() {
    for case in fixture()["link_cases"].as_array().expect("cases") {
        let (label, url) = resolve_provider_link(
            case["slug"].as_str().expect("slug"),
            case["base_url"].as_str().expect("base_url"),
        );
        assert_eq!(
            label,
            case["expected"]["label"].as_str().expect("label"),
            "case={}",
            name(case)
        );
        let expected_url = case["expected"]["url"].as_str();
        assert_eq!(url.as_deref(), expected_url, "case={}", name(case));
    }
}

#[test]
fn billing_blocks_match_python() {
    for case in fixture()["block_cases"].as_array().expect("cases") {
        let facts: LinkFacts = serde_json::from_value(case["facts"].clone()).expect("facts");
        let verdict = build_billing_block(
            &facts,
            case["provider"].as_str().expect("provider"),
            case["base_url"].as_str().expect("base_url"),
            case["model"].as_str().expect("model"),
            case["message"].as_str().expect("message"),
        );
        let expected: LinkVerdict =
            serde_json::from_value(case["expected"].clone()).expect("expected block");
        assert_eq!(verdict, expected, "case={}", name(case));

        // Asdict field order + compact separators: byte-for-byte wire parity
        // with the gateway `message.complete` billing block projection.
        let wire = serde_json::to_string(&verdict).expect("serializable");
        assert_eq!(
            wire,
            case["wire"].as_str().expect("wire"),
            "case={}",
            name(case)
        );
    }
}

#[test]
fn fixture_case_counts() {
    let data = fixture();
    assert_eq!(data["host_cases"].as_array().map_or(0, Vec::len), 5);
    assert_eq!(data["nous_route_cases"].as_array().map_or(0, Vec::len), 4);
    assert_eq!(data["link_cases"].as_array().map_or(0, Vec::len), 5);
    assert_eq!(data["block_cases"].as_array().map_or(0, Vec::len), 8);
}
