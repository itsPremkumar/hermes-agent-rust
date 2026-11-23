//! F8 auxiliary structured output — parity for the pure format / strip / verdict decisions.
//!
//! Replays `migration/fixtures/structured_output.json` (generated from the real
//! `agent.auxiliary_structured_output` helpers by `gen_structured_output_fixtures.py`).
//! Nothing here calls an LLM, reads a clock, environment, filesystem or network,
//! or mutates a process-global memo: every input is an injected opaque fact.

use std::fs;
use std::path::PathBuf;

use hermes_backend::structured_output::{
    OutputValidation, StripResult, StructuredFacts, StructuredVerdict, strip_format,
    structure_verdict, validate_output,
};
use serde_json::{Value, json};

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/structured_output.json");
    let text = fs::read_to_string(&path).expect("structured_output fixture exists");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn cases(doc: &Value) -> &[Value] {
    doc["cases"].as_array().expect("cases array")
}

fn find_case<'a>(doc: &'a Value, id: &str) -> &'a Value {
    cases(doc)
        .iter()
        .find(|case| case["id"].as_str() == Some(id))
        .unwrap_or_else(|| panic!("case {id} exists"))
}

fn opt_str(value: &Value) -> Option<String> {
    value.as_str().map(str::to_string)
}

fn str_vec(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|item| item.as_str().unwrap_or_default().to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn facts_from(case: &Value) -> StructuredFacts {
    let raw = &case["facts"];
    StructuredFacts {
        provider: opt_str(&raw["provider"]),
        base_url: opt_str(&raw["base_url"]),
        model: opt_str(&raw["model"]),
        error: raw["error"].as_str().unwrap_or_default().to_string(),
        unsupported_formats: str_vec(&raw["unsupported_formats"]),
        rejected_routes: raw["rejected_routes"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|row| {
                        (
                            row[0].as_str().unwrap_or_default().to_string(),
                            row[1].as_str().unwrap_or_default().to_string(),
                            row[2].as_str().unwrap_or_default().to_string(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default(),
        extra_body_present: raw["extra_body_present"].as_bool().unwrap_or(false),
        extra_body_has_response_format: raw["extra_body_has_response_format"]
            .as_bool()
            .unwrap_or(false),
        extra_body_format_type: opt_str(&raw["extra_body_format_type"]),
        extra_body_keys: str_vec(&raw["extra_body_keys"]),
        top_level_response_format_non_null: raw["top_level_response_format_non_null"]
            .as_bool()
            .unwrap_or(false),
        kwargs_keys: str_vec(&raw["kwargs_keys"]),
    }
}

fn validate_value(validation: &OutputValidation) -> Value {
    json!({
        "route_key": validation.route_key,
        "format_type": validation.format_type,
        "drop_format": validation.drop_format,
    })
}

fn strip_value(result: &StripResult) -> Value {
    json!({
        "changed": result.changed,
        "top_level_removed": result.top_level_removed,
        "extra_body_removed": result.extra_body_removed,
        "extra_body_kept": result.extra_body_kept,
        "remaining_kwargs_keys": result.remaining_kwargs_keys,
        "remaining_extra_body_keys": result.remaining_extra_body_keys,
    })
}

#[test]
fn replay_all_recorded_cases_byte_exact() {
    let doc = fixture();
    let all = cases(&doc);
    assert_eq!(all.len(), 22);
    assert_eq!(
        doc["schema"].as_str(),
        Some("hermes-auxiliary-structured-output-v1")
    );
    let source = doc["source"].as_str().expect("source");
    assert!(source.starts_with("agent.auxiliary_structured_output.py::"));

    for case in all {
        let id = case["id"].as_str().expect("case id");
        let facts = facts_from(case);

        assert_eq!(
            structure_verdict(&facts).as_str(),
            case["expected"]["structure_verdict"]
                .as_str()
                .expect("verdict string"),
            "structure verdict for {id}"
        );
        assert_eq!(
            validate_value(&validate_output(&facts)),
            case["expected"]["validate"],
            "format validation for {id}"
        );
        assert_eq!(
            strip_value(&strip_format(&facts)),
            case["expected"]["strip"],
            "format strip for {id}"
        );
    }
}

#[test]
fn verdict_vocabulary_is_the_real_boolean_outcome() {
    let doc = fixture();

    let capability = facts_from(find_case(&doc, "capability_unavailable"));
    assert_eq!(
        structure_verdict(&capability),
        StructuredVerdict::CapabilityRejection
    );
    assert!(structure_verdict(&capability).memoizable());
    assert_eq!(
        StructuredVerdict::CapabilityRejection.as_str(),
        "capability_rejection"
    );

    let schema = facts_from(find_case(&doc, "schema_validation_400"));
    assert_eq!(
        structure_verdict(&schema),
        StructuredVerdict::SchemaRejection
    );
    assert!(!structure_verdict(&schema).memoizable());
    assert_eq!(
        StructuredVerdict::SchemaRejection.as_str(),
        "schema_rejection"
    );

    // "invalid schema" is checked first, so it beats a capability marker.
    let both = facts_from(find_case(&doc, "invalid_schema_beats_capability_marker"));
    assert_eq!(structure_verdict(&both), StructuredVerdict::SchemaRejection);

    // A blank error is a schema rejection, never a memoizable capability hit.
    let empty = facts_from(find_case(&doc, "empty_error_is_schema"));
    assert_eq!(
        structure_verdict(&empty),
        StructuredVerdict::SchemaRejection
    );
}

#[test]
fn route_key_and_format_decisions_are_byte_exact() {
    let doc = fixture();

    let profile_drop = facts_from(find_case(&doc, "profile_unsupported_drop"));
    let validation = validate_output(&profile_drop);
    assert_eq!(validation.route_key, "api.deepseek.com");
    assert_eq!(validation.format_type.as_deref(), Some("json_schema"));
    assert!(validation.drop_format);

    let memo_hit = validate_output(&facts_from(find_case(&doc, "memo_hit")));
    assert!(memo_hit.drop_format);
    for id in [
        "memo_model_mismatch",
        "memo_route_mismatch",
        "profile_allows_json_object",
    ] {
        assert!(
            !validate_output(&facts_from(find_case(&doc, id))).drop_format,
            "{id}"
        );
    }

    // `_route_key` keeps the port, falls back to the provider without a scheme,
    // and strips/case-folds a named provider.
    let port = validate_output(&facts_from(find_case(&doc, "port_is_part_of_route")));
    assert_eq!(port.route_key, "localhost:8080");
    let no_scheme = validate_output(&facts_from(find_case(&doc, "no_scheme_uses_provider_name")));
    assert_eq!(no_scheme.route_key, "custom");
    let provider = validate_output(&facts_from(find_case(&doc, "provider_whitespace_and_case")));
    assert_eq!(provider.route_key, "openai");

    // A null format type never triggers a drop.
    let null_type = validate_output(&facts_from(find_case(&doc, "null_format_type_keeps_field")));
    assert_eq!(null_type.format_type, None);
    assert!(!null_type.drop_format);
}

#[test]
fn strip_decisions_and_invariants_are_byte_exact() {
    let doc = fixture();

    let both = strip_format(&facts_from(find_case(&doc, "strip_top_and_extra")));
    assert!(both.changed);
    assert!(both.top_level_removed);
    assert!(both.extra_body_removed);
    assert!(both.extra_body_kept);
    assert_eq!(
        both.remaining_kwargs_keys,
        vec!["model".to_string(), "max_tokens".to_string()]
    );
    assert_eq!(
        both.remaining_extra_body_keys,
        vec!["temperature".to_string()]
    );

    // When response_format was the only extra_body key, the whole field is dropped.
    let empty_extra = strip_format(&facts_from(find_case(&doc, "strip_drops_empty_extra_body")));
    assert!(empty_extra.changed);
    assert!(empty_extra.extra_body_removed);
    assert!(!empty_extra.extra_body_kept);
    assert!(empty_extra.remaining_extra_body_keys.is_empty());

    // A top-level-only strip keeps the kwargs untouched.
    let top_only = strip_format(&facts_from(find_case(&doc, "strip_top_only")));
    assert!(top_only.top_level_removed);
    assert_eq!(
        top_only.remaining_kwargs_keys,
        vec!["model".to_string(), "stream".to_string()]
    );

    // No format anywhere means no change (Python's `None` return).
    for id in [
        "clean_no_format",
        "null_top_level_is_noop",
        "extra_body_without_response_format",
    ] {
        let noop = strip_format(&facts_from(find_case(&doc, id)));
        assert!(!noop.changed, "{id}");
        assert!(!noop.top_level_removed, "{id}");
        assert!(!noop.extra_body_removed, "{id}");
    }

    // Stripping is a pure function of the injected facts: repeated calls agree.
    let facts = facts_from(find_case(&doc, "strip_top_and_extra"));
    assert_eq!(strip_format(&facts), strip_format(&facts));
    assert_eq!(validate_output(&facts), validate_output(&facts));
}
