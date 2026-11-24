//! F8 runtime session compression — parity for the pure gating decisions.
//!
//! Replays `migration/fixtures/runtime_session_compression.json`, generated
//! from the real `agent.runtime_session_compression` helpers. Every input is an
//! injected fact: nothing here reads env, clock, filesystem, network or a
//! session store.
//!
//! Float cases mirror Python's exact-zero `or None` branch, so equality checks
//! here are intentional rather than approximate comparisons.
#![allow(clippy::float_cmp)]

use std::fs;
use std::path::PathBuf;

use hermes_backend::runtime_session_compression::{
    RawValue, ReceiptOutcome, SessionCompressionFacts, SessionCompressionVerdict, carried_rows,
    cas_rows, clamp_nonnegative_int, clamp_recovery_deadline, dict_rows_or_none, handoff_rows,
    receipt_journal, session_access,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/runtime_session_compression.json");
    let text = fs::read_to_string(&path).expect("runtime_session_compression fixture exists");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn cases(doc: &Value) -> &[Value] {
    doc["cases"].as_array().expect("cases array")
}

fn find_case<'a>(doc: &'a Value, name: &str) -> &'a Value {
    cases(doc)
        .iter()
        .find(|case| case["name"].as_str() == Some(name))
        .unwrap_or_else(|| panic!("case {name} exists"))
}

fn strings(raw: &Value) -> Vec<String> {
    // Missing / null arrays are an empty fact set (receipt cases carry no
    // readable ids); the one required array is checked by its own assertion.
    match raw.as_array() {
        Some(items) => items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_string))
            .collect(),
        None => Vec::new(),
    }
}

fn values(raw: &Value) -> Vec<Value> {
    raw.as_array().expect("value array").clone()
}

fn optional_values(raw: &Value) -> Option<Vec<Value>> {
    if raw.is_null() {
        None
    } else {
        Some(values(raw))
    }
}

fn raw_from(spec: &Value) -> RawValue {
    match spec["kind"].as_str().expect("raw kind") {
        "int" => RawValue::Int(spec["value"].as_i64().expect("int value")),
        "float" => RawValue::Float(spec["value"].as_f64().expect("float value")),
        "bool" => RawValue::Bool(spec["value"].as_bool().expect("bool value")),
        "str" => RawValue::Text(spec["value"].as_str().expect("str value").to_string()),
        "null" => RawValue::Null,
        other => panic!("unknown raw kind: {other}"),
    }
}

fn opt_string(raw: &Value) -> Option<String> {
    raw.as_str().map(str::to_string)
}

fn facts_from(case: &Value) -> SessionCompressionFacts {
    let raw = &case["facts"];
    SessionCompressionFacts {
        own_session_id: raw["own_session_id"]
            .as_str()
            .unwrap_or("sess-1")
            .to_string(),
        requested_session_id: raw["requested_session_id"]
            .as_str()
            .unwrap_or("sess-1")
            .to_string(),
        readable_ids: strings(&raw["readable_ids"]),
        candidate_scope_session_id: raw["candidate_scope_session_id"]
            .as_str()
            .unwrap_or("cand-1")
            .to_string(),
        assignment_parent: opt_string(&raw["assignment_parent"]),
        assignment_session_id: opt_string(&raw["assignment_session_id"]),
    }
}

fn verdict_from(name: &str) -> SessionCompressionVerdict {
    [
        SessionCompressionVerdict::Allowed,
        SessionCompressionVerdict::PermissionDenied,
        SessionCompressionVerdict::PassThrough,
        SessionCompressionVerdict::Redirected,
        SessionCompressionVerdict::OutboxScopeMismatch,
    ]
    .into_iter()
    .find(|verdict| verdict.as_str() == name)
    .unwrap_or_else(|| panic!("unknown verdict: {name}"))
}

fn assert_verdict(actual: SessionCompressionVerdict, expected: &Value, label: &str) {
    let name = expected.as_str().expect("verdict string");
    assert_eq!(actual.as_str(), name, "{label}");
    assert_eq!(actual, verdict_from(name), "{label} enum mapping");
    // Serialization is part of the wire contract: the snake_case name must
    // match the Python verdict string, not the Rust variant identifier.
    assert_eq!(
        serde_json::to_value(actual)
            .expect("verdict serializes")
            .as_str(),
        expected.as_str(),
        "{label} serde"
    );
}

#[test]
fn replay_all_recorded_cases_byte_exact() {
    let doc = fixture();
    let all = cases(&doc);
    assert_eq!(all.len(), 25);
    assert_eq!(
        doc["schema"].as_str(),
        Some("hermes-runtime-session-compression-v1")
    );
    assert!(doc["partial"].as_str().expect("partial").contains("no fs"));
    assert!(
        doc["source"]
            .as_str()
            .expect("source")
            .starts_with("agent.runtime_session_compression::")
    );
    let handoff_fields = strings(&doc["handoff_fields"]);
    assert_eq!(handoff_fields.len(), 38);

    for case in all {
        let name = case["name"].as_str().expect("case name");
        let kind = case["kind"].as_str().expect("case kind");
        let raw = &case["facts"];
        let expected = &case["expected"];

        match kind {
            "handoff_rows" => {
                let actual = handoff_rows(&values(&raw["messages"]), &handoff_fields);
                assert_eq!(actual, values(&expected["rows"]), "handoff_rows for {name}");
            }
            "session_access" => {
                assert_verdict(
                    session_access(&facts_from(case)),
                    expected,
                    &format!("session_access for {name}"),
                );
            }
            "receipt_journal" => {
                let actual: ReceiptOutcome = receipt_journal(&facts_from(case));
                assert_verdict(
                    actual.verdict,
                    &expected["verdict"],
                    &format!("receipt_journal verdict for {name}"),
                );
                assert_eq!(
                    actual.scope_session_id,
                    expected["scope_session_id"].as_str().expect("scope id"),
                    "receipt_journal scope for {name}"
                );
            }
            "fallback_streak" | "ineffective_count" => {
                let actual = clamp_nonnegative_int(&raw_from(&raw["raw"]));
                match expected.as_i64() {
                    Some(n) => assert_eq!(actual, Some(n), "{kind} for {name}"),
                    None => assert!(expected.is_null() && actual.is_none(), "{kind} for {name}"),
                }
            }
            "recovery_deadline" => {
                let actual = clamp_recovery_deadline(&raw_from(&raw["raw"]));
                match expected.as_f64() {
                    Some(n) => assert_eq!(actual, Some(n), "recovery_deadline for {name}"),
                    None => assert!(
                        expected.is_null() && actual.is_none(),
                        "recovery_deadline for {name}"
                    ),
                }
            }
            "archive_projection" => {
                let projected = handoff_rows(&values(&raw["compacted"]), &handoff_fields);
                assert_eq!(
                    projected,
                    values(&expected["handoff_rows"]),
                    "compact rows for {name}"
                );
                let unresolved = optional_values(&raw["unresolved"]);
                assert_eq!(
                    dict_rows_or_none(unresolved.as_deref()),
                    optional_values(&expected["unresolved_rows"]),
                    "unresolved rows for {name}"
                );
                // Python's carried projection normalizes a missing/None input
                // to an empty list (unlike unresolved/cas, which stay None).
                let carried = optional_values(&raw["carried"]).unwrap_or_default();
                assert_eq!(
                    carried_rows(&carried),
                    optional_values(&expected["carried_rows"]).unwrap_or_default(),
                    "carried rows for {name}"
                );
                let cas = optional_values(&raw["cas"]);
                assert_eq!(
                    cas_rows(cas.as_deref(), &handoff_fields),
                    optional_values(&expected["cas_rows"]),
                    "cas rows for {name}"
                );
            }
            other => panic!("unknown case kind: {other}"),
        }
    }
}

#[test]
fn handoff_projection_drops_worker_local_keys_and_keeps_non_dicts() {
    let doc = fixture();
    let mixed = find_case(&doc, "hr_mixed");
    let fields = strings(&doc["handoff_fields"]);
    let projected = handoff_rows(&values(&mixed["facts"]["messages"]), &fields);
    let first = projected[0].as_object().expect("projected dict");
    assert_eq!(first["role"].as_str(), Some("user"));
    assert_eq!(first["content"].as_str(), Some("hi"));
    assert!(first.get("_db_persisted").is_none());
    assert!(first.get("_micro_compact_marker").is_none());
    assert!(first.get("mystery").is_none());

    let non_dict = find_case(&doc, "hr_non_dict_passthrough");
    let projected = handoff_rows(&values(&non_dict["facts"]["messages"]), &fields);
    assert_eq!(projected[0].as_str(), Some("opaque"));
    assert_eq!(projected[1].as_i64(), Some(42));
    assert!(projected[2].is_null());
    assert_eq!(
        projected[3]["_compressed_summary_has_user_turn"].as_bool(),
        Some(true)
    );
}

#[test]
fn receipt_refuses_foreign_parent_without_rewriting_scope() {
    let doc = fixture();
    let mismatch = facts_from(find_case(&doc, "rj_parent_mismatch"));
    let refused = receipt_journal(&mismatch);
    assert_eq!(
        refused.verdict,
        SessionCompressionVerdict::OutboxScopeMismatch
    );
    assert_eq!(
        refused.scope_session_id,
        mismatch.candidate_scope_session_id
    );

    let matched = facts_from(find_case(&doc, "rj_parent_matches"));
    let redirected = receipt_journal(&matched);
    assert_eq!(redirected.verdict, SessionCompressionVerdict::Redirected);
    assert_eq!(redirected.scope_session_id, "child-1");

    let unassigned = facts_from(find_case(&doc, "rj_no_assignment"));
    assert_eq!(
        receipt_journal(&unassigned).verdict,
        SessionCompressionVerdict::PassThrough
    );
}

#[test]
fn cas_keeps_only_the_persistence_marker_and_handoff_fields() {
    let doc = fixture();
    let fields = strings(&doc["handoff_fields"]);
    let case = find_case(&doc, "ap_full");
    let cas = optional_values(&case["facts"]["cas"]);
    let rows = cas_rows(cas.as_deref(), &fields).expect("cas is injected");
    assert_eq!(rows.len(), 1, "non-dict rows are dropped");
    let row = rows[0].as_object().expect("cas dict");
    assert_eq!(row["_db_persisted"].as_bool(), Some(true));
    assert_eq!(row["content"].as_str(), Some("v"));
    assert!(row.get("junk").is_none());
}

#[test]
fn verdict_vocabulary_serializes_to_python_names() {
    let ordered = [
        SessionCompressionVerdict::Allowed,
        SessionCompressionVerdict::PermissionDenied,
        SessionCompressionVerdict::PassThrough,
        SessionCompressionVerdict::Redirected,
        SessionCompressionVerdict::OutboxScopeMismatch,
    ];
    for verdict in ordered {
        assert_eq!(
            serde_json::to_value(verdict).expect("serializes"),
            Value::String(verdict.as_str().to_string())
        );
        assert_eq!(verdict_from(verdict.as_str()), verdict);
    }
}
