//! F8 runtime session child — parity for the pure spawn/guard decisions.
//!
//! Replays `migration/fixtures/runtime_session_child.json` (generated from the
//! four real `agent.runtime_session_child` defs by
//! `gen_runtime_session_child_fixtures.py`). Nothing here reads process state,
//! an event loop, a thread, the environment, a clock, the filesystem or the
//! network: every input is an injected fact.

use std::fs;
use std::path::PathBuf;

use hermes_backend::runtime_session_child::{
    ChildSessionFacts, ChildSessionVerdict, REFUSAL_DELEGATION_CAPACITY, REFUSAL_DELEGATION_DEPTH,
    RESERVE_OPERATION, WORKER_CONSTRUCTOR_CONFIG_KEYS, close_action, create_session_call,
    refusal_message, reserve_child, reserved_session_id,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/runtime_session_child.json");
    let text = fs::read_to_string(&path).expect("runtime_session_child fixture exists");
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

fn must<'a>(value: &'a Value, key: &str) -> &'a Value {
    value
        .get(key)
        .unwrap_or_else(|| panic!("fixture key {key} missing"))
}

fn bool_of(value: &Value, label: &str) -> bool {
    value
        .as_bool()
        .unwrap_or_else(|| panic!("{label} is a bool, got {value:?}"))
}

fn str_of<'a>(value: &'a Value, label: &str) -> &'a str {
    value
        .as_str()
        .unwrap_or_else(|| panic!("{label} is a string, got {value:?}"))
}

fn facts_from(case: &Value) -> ChildSessionFacts {
    let raw = must(case, "facts");
    ChildSessionFacts {
        scope: must(raw, "scope").clone(),
        create_session_id: str_of(must(raw, "create_session_id"), "create_session_id").to_string(),
        create_source: str_of(must(raw, "create_source"), "create_source").to_string(),
        create_fields: must(raw, "create_fields").clone(),
        outbox_closed: bool_of(must(raw, "outbox_closed"), "outbox_closed"),
        failure: must(raw, "failure").clone(),
        reserve_result: must(raw, "reserve_result").clone(),
        secret: str_of(must(raw, "secret"), "secret").to_string(),
        parent_scope: must(raw, "parent_scope").clone(),
        outbox_parent: str_of(must(raw, "outbox_parent"), "outbox_parent").to_string(),
    }
}

fn verdict_from(name: &str) -> ChildSessionVerdict {
    [
        ChildSessionVerdict::SessionIdFound,
        ChildSessionVerdict::SessionIdMissing,
        ChildSessionVerdict::SubagentCreate,
        ChildSessionVerdict::FinishThenClose,
        ChildSessionVerdict::CloseOnly,
        ChildSessionVerdict::ChildReserved,
        ChildSessionVerdict::RefusedDelegationCapacity,
        ChildSessionVerdict::RefusedDelegationDepthExceeded,
        ChildSessionVerdict::RefusedUnknown,
        ChildSessionVerdict::ReservationIncomplete,
    ]
    .into_iter()
    .find(|verdict| verdict.as_str() == name)
    .unwrap_or_else(|| panic!("unknown verdict: {name}"))
}

fn assert_outcome<T: serde::Serialize + PartialEq + std::fmt::Debug>(
    actual: &T,
    expected: &T,
    label: &str,
) {
    assert_eq!(actual, expected, "{label}");
    let expected_wire = serde_json::to_value(expected).expect("expected is JSON-serializable");
    let actual_wire = serde_json::to_value(actual).expect("outcome is JSON-serializable");
    assert_eq!(actual_wire, expected_wire, "{label} wire shape");
}

fn expected_session_id(
    expected: &Value,
) -> hermes_backend::runtime_session_child::SessionIdOutcome {
    hermes_backend::runtime_session_child::SessionIdOutcome {
        verdict: verdict_from(str_of(must(expected, "verdict"), "verdict")),
        value: must(expected, "value").clone(),
    }
}

fn expected_create(expected: &Value) -> hermes_backend::runtime_session_child::CreateSessionCall {
    hermes_backend::runtime_session_child::CreateSessionCall {
        verdict: verdict_from(str_of(must(expected, "verdict"), "verdict")),
        session_id: str_of(must(expected, "session_id"), "session_id").to_string(),
        source: str_of(must(expected, "source"), "source").to_string(),
        model: must(expected, "model").clone(),
        model_config: if must(expected, "model_config").is_null() {
            None
        } else {
            Some(must(expected, "model_config").clone())
        },
        system_prompt: must(expected, "system_prompt").clone(),
    }
}

fn expected_close(expected: &Value) -> hermes_backend::runtime_session_child::CloseOutcome {
    hermes_backend::runtime_session_child::CloseOutcome {
        verdict: verdict_from(str_of(must(expected, "verdict"), "verdict")),
        finish: bool_of(must(expected, "finish"), "finish"),
        close: bool_of(must(expected, "close"), "close"),
    }
}

fn expected_reserve(expected: &Value) -> hermes_backend::runtime_session_child::ReserveOutcome {
    hermes_backend::runtime_session_child::ReserveOutcome {
        verdict: verdict_from(str_of(must(expected, "verdict"), "verdict")),
        request: must(expected, "request").clone(),
        message: must(expected, "message").as_str().map(str::to_string),
        scope: if must(expected, "scope").is_null() {
            None
        } else {
            Some(must(expected, "scope").clone())
        },
        outbox: must(expected, "outbox").as_str().map(str::to_string),
    }
}

#[test]
fn replay_all_recorded_cases_byte_exact() {
    let doc = fixture();
    let all = cases(&doc);
    assert_eq!(all.len(), 25);
    assert_eq!(
        doc["schema"].as_str(),
        Some("hermes-runtime-session-child-v1")
    );
    assert!(
        doc["partial"]
            .as_str()
            .expect("partial")
            .contains("no process spawn")
    );
    assert!(
        doc["source"]
            .as_str()
            .expect("source")
            .starts_with("agent.runtime_session_child::")
    );

    let mut seen = std::collections::BTreeSet::new();
    for case in all {
        let id = str_of(must(case, "id"), "case id");
        assert!(seen.insert(id), "duplicate case id: {id}");
        let facts = facts_from(case);
        let expected = must(case, "expected");
        match str_of(must(case, "kind"), "case kind") {
            "reserved_session_id" => assert_outcome(
                &reserved_session_id(&facts),
                &expected_session_id(expected),
                &format!("reserved_session_id for {id}"),
            ),
            "create_session" => assert_outcome(
                &create_session_call(&facts),
                &expected_create(expected),
                &format!("create_session for {id}"),
            ),
            "close" => assert_outcome(
                &close_action(&facts),
                &expected_close(expected),
                &format!("close for {id}"),
            ),
            "reserve_child_store" => assert_outcome(
                &reserve_child(&facts),
                &expected_reserve(expected),
                &format!("reserve_child_store for {id}"),
            ),
            other => panic!("unknown case kind: {other}"),
        }
    }
    assert_eq!(seen.len(), 25);
}

#[test]
fn create_session_filters_constructor_config_and_drops_other_fields() {
    let doc = fixture();
    let all = create_session_call(&facts_from(find_case(&doc, "create_all_constructor_keys")));
    assert_eq!(all.verdict, ChildSessionVerdict::SubagentCreate);
    assert_eq!(all.source, "subagent");
    let config = all.model_config.expect("filtered config");
    for key in WORKER_CONSTRUCTOR_CONFIG_KEYS {
        assert!(config.get(key).is_some(), "kept {key}");
    }

    let filtered = create_session_call(&facts_from(find_case(&doc, "create_filters_unknown_keys")));
    let config = filtered.model_config.expect("filtered config");
    assert_eq!(
        config.get("max_iterations").and_then(Value::as_i64),
        Some(12)
    );
    assert!(config.get("temperature").is_none());
    assert!(config.get("api_key").is_none());
    assert_eq!(
        config.get("yolo_mode").and_then(Value::as_bool),
        Some(false)
    );

    for id in [
        "create_no_fields",
        "create_empty_config_is_null",
        "create_none_config",
    ] {
        let call = create_session_call(&facts_from(find_case(&doc, id)));
        assert!(call.model_config.is_none(), "{id} null config");
        assert!(call.model.is_null());
        assert!(call.system_prompt.is_null());
    }
    let extra = create_session_call(&facts_from(find_case(&doc, "create_extra_fields_dropped")));
    assert_eq!(extra.model.as_str(), Some("m1"));
    assert!(extra.model_config.is_some());
}

#[test]
fn close_guard_finishes_only_for_open_outbox_without_failure() {
    let doc = fixture();
    let open = close_action(&facts_from(find_case(&doc, "close_open_no_failure")));
    assert_eq!(open.verdict, ChildSessionVerdict::FinishThenClose);
    assert!(open.finish && open.close);

    for id in [
        "close_closed_no_failure",
        "close_open_with_failure",
        "close_closed_with_failure",
        "close_open_empty_failure",
    ] {
        let outcome = close_action(&facts_from(find_case(&doc, id)));
        if id == "close_open_empty_failure" {
            assert_eq!(outcome.verdict, ChildSessionVerdict::FinishThenClose);
            assert!(outcome.finish);
        } else {
            assert_eq!(outcome.verdict, ChildSessionVerdict::CloseOnly, "{id}");
            assert!(!outcome.finish);
        }
        assert!(outcome.close, "super().close() always runs: {id}");
    }
}

#[test]
fn reserve_refusals_merge_and_outbox_are_fact_driven() {
    let doc = fixture();
    let basic = reserve_child(&facts_from(find_case(&doc, "reserve_success_basic")));
    assert_eq!(basic.verdict, ChildSessionVerdict::ChildReserved);
    let injected_secret = "opaque-child-secret-fact";
    assert_eq!(
        basic.request,
        serde_json::json!({"secret": injected_secret})
    );
    let scope = basic.scope.expect("merged scope");
    assert_eq!(scope["session_id"].as_str(), Some("child-session-1"));
    assert_eq!(scope["secret"].as_str(), Some(injected_secret));
    assert_eq!(
        basic.outbox.as_deref(),
        Some("/hermes/sessions/agent-main/child-suffix-a")
    );

    let override_case = reserve_child(&facts_from(find_case(
        &doc,
        "reserve_success_scope_override",
    )));
    let scope = override_case.scope.expect("merged scope");
    assert_eq!(scope["session_id"].as_str(), Some("new-child-session"));
    assert_eq!(scope["profile_id"].as_str(), Some("satellite"));
    assert_eq!(scope["secret"].as_str(), Some(injected_secret));
    assert_eq!(
        override_case.outbox.as_deref(),
        Some("/hermes/sessions/agent-main/child-suffix-b")
    );

    let multi = reserve_child(&facts_from(find_case(&doc, "reserve_multi_colon_suffix")));
    assert_eq!(
        multi.outbox.as_deref(),
        Some("/hermes/sessions/agent-main/child-tail")
    );

    let capacity = reserve_child(&facts_from(find_case(&doc, "reserve_refusal_capacity")));
    assert_eq!(
        capacity.verdict,
        ChildSessionVerdict::RefusedDelegationCapacity
    );
    assert!(capacity.scope.is_none() && capacity.outbox.is_none());
    assert_eq!(
        capacity.message.as_deref(),
        refusal_message(REFUSAL_DELEGATION_CAPACITY).as_deref()
    );
    let depth = reserve_child(&facts_from(find_case(&doc, "reserve_refusal_depth")));
    assert_eq!(
        depth.verdict,
        ChildSessionVerdict::RefusedDelegationDepthExceeded
    );
    assert_eq!(
        depth.message.as_deref(),
        refusal_message(REFUSAL_DELEGATION_DEPTH).as_deref()
    );
    let unknown = reserve_child(&facts_from(find_case(&doc, "reserve_refusal_unknown")));
    assert_eq!(unknown.verdict, ChildSessionVerdict::RefusedUnknown);
    assert_eq!(
        unknown.message.as_deref(),
        Some("the gateway owner refused a subagent: maintenance_draining")
    );
    let empty = reserve_child(&facts_from(find_case(&doc, "reserve_refusal_empty_reason")));
    assert_eq!(
        empty.message.as_deref(),
        Some("the gateway owner refused a subagent: ")
    );

    for id in ["reserve_execution_id_no_colon", "reserve_missing_child"] {
        let outcome = reserve_child(&facts_from(find_case(&doc, id)));
        assert_eq!(
            outcome.verdict,
            ChildSessionVerdict::ReservationIncomplete,
            "{id}"
        );
        assert!(outcome.scope.is_none() && outcome.outbox.is_none());
    }
    for verdict in [
        ChildSessionVerdict::SessionIdFound,
        ChildSessionVerdict::SessionIdMissing,
        ChildSessionVerdict::SubagentCreate,
        ChildSessionVerdict::FinishThenClose,
        ChildSessionVerdict::CloseOnly,
        ChildSessionVerdict::ChildReserved,
        ChildSessionVerdict::RefusedDelegationCapacity,
        ChildSessionVerdict::RefusedDelegationDepthExceeded,
        ChildSessionVerdict::RefusedUnknown,
        ChildSessionVerdict::ReservationIncomplete,
    ] {
        assert_eq!(verdict_from(verdict.as_str()), verdict);
    }
    assert_eq!(RESERVE_OPERATION, "child.reserve");
}
