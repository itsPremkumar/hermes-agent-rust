//! F1 config-route-guard gate: the pure Rust route decisions must replay,
//! byte-for-byte, every case recorded from the pinned Python source in
//! `migration/fixtures/config_route_guard.json`.
//!
//! Every input (new provider/base_url, old and new blocks, and the injected
//! `owns_route` fact) comes from the fixture. The Rust helper mutates nothing and
//! reads no filesystem, process env, clock or network.

use std::fs;
use std::path::PathBuf;

use hermes_config::config_route_guard::{
    RouteGuardFacts, RouteGuardVerdict, normalize_route_base_url, route_guard_verdict, route_of,
    same_base_url_origin, url,
};
use serde_json::{Value, json};

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/config_route_guard.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "fixture missing at {}: {error}; regenerate with gen_config_route_guard_fixtures.py",
            path.display()
        )
    });
    serde_json::from_str(&text).expect("fixture is JSON")
}

#[test]
fn route_guard_decisions_match_python() {
    let data = fixture();
    let cases = data["cases"].as_array().expect("cases array");
    for case in cases {
        let facts: RouteGuardFacts =
            serde_json::from_value(case["facts"].clone()).expect("case facts");
        let expected: RouteGuardVerdict =
            serde_json::from_value(case["expected"].clone()).expect("expected verdict");
        let actual = route_guard_verdict(&facts);
        assert_eq!(actual, expected, "case={}", case["name"]);
    }
}

#[test]
fn fixture_case_counts() {
    let data = fixture();
    assert_eq!(data["cases"].as_array().map_or(0, Vec::len), 24);
    assert_eq!(data["source_function"], "hermes_cli.config_route_guard");
}

#[test]
fn pure_helpers_match_python_semantics() {
    assert_eq!(
        normalize_route_base_url("https://API.OpenAI.com:443/v1/"),
        "https://api.openai.com/v1"
    );
    assert_eq!(
        normalize_route_base_url("http://x.test:80/v1"),
        "http://x.test/v1"
    );
    assert_eq!(
        normalize_route_base_url("https://api.openai.com/v1?"),
        "https://api.openai.com/v1?"
    );
    assert_eq!(
        normalize_route_base_url("https://[::1]:443/v1"),
        "https://[::1]/v1"
    );
    assert_eq!(normalize_route_base_url("x.test/v1"), "x.test/v1");
    assert_eq!(normalize_route_base_url(""), "");

    assert!(same_base_url_origin("https://x:443/v1", "https://x/v2"));
    assert!(!same_base_url_origin("https://x/v1", "http://x/v1"));

    assert_eq!(
        route_of(&json!(" AUTO "), &json!("")),
        ["".to_string(), "".to_string()]
    );
    assert_eq!(
        route_of(&json!("OpenAI"), &json!(" https://API.OpenAI.com/v1/ ")),
        [
            "openai".to_string(),
            "https://api.openai.com/v1".to_string()
        ]
    );
    assert_eq!(
        route_of(&json!(0), &json!(false)),
        ["".to_string(), "".to_string()]
    );

    assert_eq!(url(&json!("  https://x/v1///  ")), "https://x/v1");
    assert_eq!(url(&Value::Null), "");
}
