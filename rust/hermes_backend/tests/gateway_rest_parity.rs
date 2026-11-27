//! Byte-for-byte replay of the REST GET boot-endpoint decisions against the outcomes
//! recorded from the pinned Python in `migration/fixtures/gateway_rest.json` (generated
//! by `migration/gen_gateway_rest_fixtures.py`).
//!
//! Every case feeds injected facts + a parsed request into the pure core and compares
//! the HTTP status and JSON body with the recorded body. Nothing here opens a socket,
//! reads a clock, env var, config file or `state.db`, or binds a profile scope.

use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_rest::{
    DESKTOP_DEFAULT_SECTIONS, PATH_CONFIG, PATH_CONFIG_DEFAULTS, PATH_HEALTH, PATH_PROFILES,
    PATH_SESSIONS, PATH_STATUS, RestFacts, RestRequest, dispatch, rest_paths,
};
use hermes_backend::gateway_state::DENIED_SOURCES;
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_rest.json");
    let text = fs::read_to_string(&path).expect("gateway_rest fixture exists");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn must<'a>(value: &'a Value, key: &str) -> &'a Value {
    value
        .get(key)
        .unwrap_or_else(|| panic!("fixture key {key} missing"))
}

fn str_of(value: &Value) -> &str {
    value
        .as_str()
        .unwrap_or_else(|| panic!("expected string, got {value:?}"))
}

fn strings_of(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .unwrap_or_else(|| panic!("expected array, got {value:?}"))
        .iter()
        .map(str_of)
        .collect()
}

fn sorted_keys(value: &Value) -> Vec<String> {
    let mut keys = value
        .as_object()
        .unwrap_or_else(|| panic!("expected object, got {value:?}"))
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    keys.sort();
    keys
}

#[test]
fn fixture_case_counts_match_python() {
    let doc = fixture();
    let cases = must(&doc, "cases")
        .as_array()
        .expect("fixture has a cases array");
    assert_eq!(cases.len(), 29);
    let count = |kind: &str| {
        cases
            .iter()
            .filter(|case| str_of(must(case, "kind")) == kind)
            .count()
    };
    assert_eq!(count(PATH_CONFIG), 7);
    assert_eq!(count(PATH_CONFIG_DEFAULTS), 3);
    assert_eq!(count(PATH_SESSIONS), 8);
    assert_eq!(count(PATH_PROFILES), 3);
    assert_eq!(count(PATH_HEALTH), 2);
    assert_eq!(count("bad_request"), 2);
    assert_eq!(count("not_found"), 2);
    let names = cases
        .iter()
        .map(|case| str_of(must(case, "name")))
        .collect::<Vec<_>>();
    let mut unique = names.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(names.len(), unique.len());
}

#[test]
fn recorded_schema_matches_the_real_source_field_lists() {
    let doc = fixture();
    let schema = must(&doc, "schema");
    assert_eq!(
        strings_of(must(schema, "paths")),
        vec![
            PATH_CONFIG,
            PATH_CONFIG_DEFAULTS,
            PATH_SESSIONS,
            PATH_PROFILES,
            PATH_HEALTH,
            PATH_STATUS
        ]
    );
    assert_eq!(rest_paths(), strings_of(must(schema, "paths")));
    assert_eq!(
        strings_of(must(schema, "fact_keys")),
        vec![
            "config", "defaults", "sessions", "profiles", "health", "status"
        ]
    );
    assert_eq!(
        strings_of(must(schema, "profile_row_fields")),
        vec![
            "name",
            "path",
            "is_default",
            "model",
            "provider",
            "has_env",
            "skill_count",
            "gateway_running",
            "description",
            "description_auto",
            "display_name",
            "bot_title",
            "ui_meta",
            "distribution_name",
            "distribution_version",
            "distribution_source",
            "has_alias",
        ]
    );
    assert_eq!(
        strings_of(must(schema, "session_row_fields")),
        vec![
            "id",
            "resolved_id",
            "title",
            "preview",
            "started_at",
            "message_count",
            "source",
            "_lineage_root_id",
            "live_message_count",
        ]
    );
    assert_eq!(
        strings_of(must(schema, "health_fields")),
        vec!["ok", "version", "displayVersion", "commit", "auth_required"]
    );
    assert_eq!(
        strings_of(must(schema, "status_fields")),
        vec![
            "version",
            "release_date",
            "config_version",
            "latest_config_version",
            "can_update_hermes",
            "gateway_running",
            "gateway_state",
            "active_sessions",
            "active_agents",
            "gateway_busy",
            "gateway_drainable",
            "import_keep_host",
            "auth_required",
            "nous_session_valid",
        ]
    );
    assert_eq!(
        strings_of(must(schema, "default_sections")),
        DESKTOP_DEFAULT_SECTIONS.to_vec()
    );
    assert_eq!(
        strings_of(must(schema, "normalize_keys")),
        vec![
            "model",
            "context_length",
            "default",
            "name",
            "model_context_length"
        ]
    );
    assert_eq!(str_of(must(schema, "internal_key_prefix")), "_");
    assert_eq!(
        strings_of(must(schema, "denied_sources")),
        DENIED_SOURCES.to_vec()
    );
    assert_eq!(
        strings_of(must(schema, "error_kinds")),
        vec!["not_found", "bad_request"]
    );
    assert_eq!(strings_of(must(schema, "error_body_keys")), vec!["detail"]);

    let mask = must(schema, "mask");
    assert_eq!(must(mask, "head").as_u64(), Some(4));
    assert_eq!(must(mask, "tail").as_u64(), Some(4));
    assert_eq!(must(mask, "floor").as_u64(), Some(12));
    assert_eq!(str_of(must(mask, "placeholder")), "***");
    assert_eq!(must(mask, "depth_cap").as_u64(), Some(20));

    let verdict_keys = must(schema, "verdict_keys");
    assert_eq!(
        strings_of(must(verdict_keys, PATH_CONFIG_DEFAULTS)),
        DESKTOP_DEFAULT_SECTIONS
    );
    assert_eq!(
        strings_of(must(verdict_keys, PATH_SESSIONS)),
        vec!["sessions"]
    );
    assert_eq!(
        strings_of(must(verdict_keys, PATH_PROFILES)),
        vec!["profiles"]
    );
    assert_eq!(
        strings_of(must(verdict_keys, PATH_HEALTH)),
        strings_of(must(schema, "health_fields"))
    );
    assert_eq!(
        strings_of(must(verdict_keys, PATH_STATUS)),
        strings_of(must(schema, "status_fields"))
    );
    // The config body's allowlist is the union of keys the pinned cases actually emit.
    let mut emitted = std::collections::BTreeSet::new();
    for case in must(&doc, "cases").as_array().expect("cases") {
        if str_of(must(case, "kind")) == PATH_CONFIG {
            for key in must(must(case, "expected"), "body")
                .as_object()
                .expect("config body is an object")
                .keys()
            {
                emitted.insert(key.as_str());
            }
        }
    }
    let recorded = strings_of(must(verdict_keys, PATH_CONFIG));
    assert_eq!(recorded, emitted.into_iter().collect::<Vec<_>>());
}

#[test]
fn every_case_carries_the_exact_fact_and_verdict_shapes() {
    let doc = fixture();
    let schema = must(&doc, "schema");
    let verdict_keys = must(schema, "verdict_keys");
    let fact_keys = strings_of(must(schema, "fact_keys"));
    for case in must(&doc, "cases").as_array().expect("cases") {
        let name = str_of(must(case, "name"));
        let mut input_keys = sorted_keys(must(case, "input"));
        input_keys.sort();
        let mut expected_facts = fact_keys.clone();
        expected_facts.sort_unstable();
        assert_eq!(input_keys, expected_facts, "{name}");

        let request = must(case, "request");
        let kind = str_of(must(case, "kind"));
        let method = str_of(must(request, "method"));
        if kind == "not_found" || kind == "bad_request" {
            assert!(matches!(method, "GET" | "POST"), "{name}");
        } else {
            assert_eq!(method, "GET", "{name}");
        }
        let body = must(must(case, "expected"), "body");
        let allow = if matches!(str_of(must(case, "kind")), "not_found" | "bad_request") {
            strings_of(must(schema, "error_body_keys"))
        } else {
            strings_of(must(verdict_keys, str_of(must(request, "path"))))
        };
        let mut body_keys = sorted_keys(body);
        body_keys.sort();
        let mut allowed = allow.clone();
        allowed.sort_unstable();
        assert!(
            body_keys.iter().all(|key| allowed.contains(&key.as_str())),
            "{name}"
        );

        let status = must(case, "expected").get("status").and_then(Value::as_u64);
        assert!(
            status == Some(200) || status == Some(400) || status == Some(404),
            "{name}"
        );
    }
}

#[test]
fn every_recorded_rest_body_replays_byte_for_byte() {
    let doc = fixture();
    for case in must(&doc, "cases").as_array().expect("cases") {
        let name = str_of(must(case, "name"));
        let facts = RestFacts::from_value(must(case, "input"));
        let request = RestRequest::from_value(must(case, "request"));
        let response = dispatch(&facts, &request);
        let expected = must(case, "expected");
        assert_eq!(
            response.status,
            expected
                .get("status")
                .and_then(Value::as_u64)
                .expect("status") as u16,
            "{name}: status"
        );
        assert_eq!(&response.body, must(expected, "body"), "{name}: body");
    }
}

#[test]
fn error_bodies_use_the_fastapi_detail_shape() {
    let doc = fixture();
    for case in must(&doc, "cases").as_array().expect("cases") {
        let kind = str_of(must(case, "kind"));
        if kind != "not_found" && kind != "bad_request" {
            continue;
        }
        let body = must(must(case, "expected"), "body");
        assert_eq!(sorted_keys(body), vec!["detail"]);
        assert!(!str_of(must(body, "detail")).is_empty());
        let facts = RestFacts::from_value(must(case, "input"));
        let request = RestRequest::from_value(must(case, "request"));
        let response = dispatch(&facts, &request);
        assert_eq!(&response.body, body);
    }
}
