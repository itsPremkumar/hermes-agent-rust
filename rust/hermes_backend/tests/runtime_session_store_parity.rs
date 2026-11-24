//! F8 runtime session store — parity for the pure row/call decisions.
//!
//! Replays `migration/fixtures/runtime_session_store.json` (generated from the
//! four real `agent.runtime_session_store` helpers by
//! `gen_runtime_session_store_fixtures.py`). Nothing here reads the process
//! state, an event loop, a thread pool, the environment, a clock, the
//! filesystem, a store or the network: every input is an injected fact.

use std::fs;
use std::path::PathBuf;

use hermes_backend::runtime_session_store::{
    CallFrame, SessionStoreFacts, SessionStoreVerdict, apply_row_annotations, call_off_event_loop,
    caller_summary, is_worker_process,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/runtime_session_store.json");
    let text = fs::read_to_string(&path).expect("runtime_session_store fixture exists");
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

fn i64_of(value: &Value, label: &str) -> i64 {
    value
        .as_i64()
        .unwrap_or_else(|| panic!("{label} is an i64, got {value:?}"))
}

fn array_of<'a>(value: &'a Value, label: &str) -> &'a [Value] {
    value
        .as_array()
        .unwrap_or_else(|| panic!("{label} is an array, got {value:?}"))
}

fn frame_from(raw: &Value) -> CallFrame {
    let module = must(raw, "module");
    CallFrame {
        module: if module.is_null() {
            None
        } else {
            Some(
                module
                    .as_str()
                    .unwrap_or_else(|| panic!("frame module is a string or null"))
                    .to_string(),
            )
        },
        function: must(raw, "function")
            .as_str()
            .unwrap_or_else(|| panic!("frame function is a string"))
            .to_string(),
        line: i64_of(must(raw, "line"), "frame line"),
    }
}

fn facts_from(case: &Value) -> SessionStoreFacts {
    let raw = must(case, "facts");
    SessionStoreFacts {
        worker_process: bool_of(must(raw, "worker_process"), "worker_process"),
        messages: array_of(must(raw, "messages"), "messages").to_vec(),
        annotations: array_of(must(raw, "annotations"), "annotations").to_vec(),
        event_loop_running: bool_of(must(raw, "event_loop_running"), "event_loop_running"),
        caller_frames: array_of(must(raw, "caller_frames"), "caller_frames")
            .iter()
            .map(frame_from)
            .collect(),
        caller_limit: i64_of(must(raw, "caller_limit"), "caller_limit"),
    }
}

fn verdict_from(name: &str) -> SessionStoreVerdict {
    [
        SessionStoreVerdict::CallInline,
        SessionStoreVerdict::HopToThread,
        SessionStoreVerdict::AnnotationsApplied,
        SessionStoreVerdict::AnnotationLengthMismatch,
    ]
    .into_iter()
    .find(|verdict| verdict.as_str() == name)
    .unwrap_or_else(|| panic!("unknown verdict: {name}"))
}

fn assert_verdict(actual: SessionStoreVerdict, expected: &Value, label: &str) {
    let name = expected
        .as_str()
        .unwrap_or_else(|| panic!("{label} verdict is a string"));
    assert_eq!(actual.as_str(), name, "{label}");
    assert_eq!(actual, verdict_from(name), "{label} enum mapping");
}

#[test]
fn replay_all_recorded_cases_byte_exact() {
    let doc = fixture();
    let all = cases(&doc);
    assert_eq!(all.len(), 23);
    assert_eq!(
        doc["schema"].as_str(),
        Some("hermes-runtime-session-store-v1")
    );
    assert!(doc["partial"].as_str().expect("partial").contains("no fs"));
    assert!(
        doc["source"]
            .as_str()
            .expect("source")
            .starts_with("agent.runtime_session_store::")
    );

    let mut seen = std::collections::BTreeSet::new();
    for case in all {
        let id = case["id"].as_str().expect("case id");
        assert!(seen.insert(id), "duplicate case id: {id}");
        let facts = facts_from(case);
        let expected = &case["expected"];
        match case["kind"].as_str().expect("case kind") {
            "is_worker_process" => assert_eq!(
                is_worker_process(&facts),
                bool_of(must(expected, "value"), "worker value"),
                "is_worker_process for {id}"
            ),
            "apply_row_annotations" => {
                let outcome = apply_row_annotations(&facts);
                let verdict = must(expected, "verdict");
                assert_verdict(
                    outcome.verdict,
                    verdict,
                    &format!("annotation verdict for {id}"),
                );
                if outcome.verdict == SessionStoreVerdict::AnnotationsApplied {
                    assert_eq!(
                        outcome.messages,
                        array_of(must(expected, "messages"), "annotated messages").to_vec(),
                        "annotated rows for {id}"
                    );
                } else {
                    assert!(
                        outcome.messages.is_empty(),
                        "a rejected batch must not mutate rows for {id}"
                    );
                }
            }
            "caller_summary" => assert_eq!(
                caller_summary(&facts),
                must(expected, "summary")
                    .as_str()
                    .unwrap_or_else(|| panic!("summary is a string")),
                "caller_summary for {id}"
            ),
            "call_off_event_loop" => assert_verdict(
                call_off_event_loop(&facts),
                must(expected, "verdict"),
                &format!("off-loop verdict for {id}"),
            ),
            other => panic!("unknown case kind: {other}"),
        }
    }
    assert_eq!(seen.len(), 23);
}

#[test]
fn annotation_row_stamps_follow_python_pop_and_set_semantics() {
    let doc = fixture();

    let added = apply_row_annotations(&facts_from(find_case(&doc, "annotations_set_new_key")));
    assert_eq!(added.verdict, SessionStoreVerdict::AnnotationsApplied);
    let row = &added.messages[0];
    assert_eq!(row["content"].as_str(), Some("hello"));
    assert_eq!(row["reasoning"].as_str(), Some("compacted"));
    // Python assigns a new key at the end; an existing key keeps its position.
    let keys: Vec<&str> = row
        .as_object()
        .expect("message is an object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys, ["role", "content", "reasoning"]);

    let replaced =
        apply_row_annotations(&facts_from(find_case(&doc, "annotations_replace_in_place")));
    let row = &replaced.messages[0];
    assert_eq!(row["role"].as_str(), Some("assistant"));
    let keys: Vec<&str> = row
        .as_object()
        .expect("message is an object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys, ["role", "content"]);

    let popped = apply_row_annotations(&facts_from(find_case(&doc, "annotations_null_pops_key")));
    let row = &popped.messages[0];
    assert!(
        row.get("reasoning").is_none(),
        "null annotation pops the key"
    );
    assert_eq!(row["content"].as_str(), Some("x"));

    let noop = apply_row_annotations(&facts_from(find_case(
        &doc,
        "annotations_null_missing_key_is_noop",
    )));
    assert_eq!(noop.messages[0]["role"].as_str(), Some("user"));

    for id in [
        "annotations_mismatch_second_longer",
        "annotations_mismatch_first_longer",
    ] {
        let outcome = apply_row_annotations(&facts_from(find_case(&doc, id)));
        assert_eq!(
            outcome.verdict,
            SessionStoreVerdict::AnnotationLengthMismatch
        );
        assert!(outcome.messages.is_empty());
    }
}

#[test]
fn caller_summary_skips_store_frames_and_counts_only_rendered_frames() {
    let doc = fixture();

    let empty = caller_summary(&facts_from(find_case(&doc, "summary_no_frames")));
    assert_eq!(empty, "");
    let all_store = caller_summary(&facts_from(find_case(&doc, "summary_all_store_frames")));
    assert_eq!(all_store, "");

    let skipped = caller_summary(&facts_from(find_case(&doc, "summary_skips_store_frames")));
    assert_eq!(skipped, "tools.delegate:run:9");

    let limited = caller_summary(&facts_from(find_case(
        &doc,
        "summary_limit_counts_only_rendered_frames",
    )));
    assert_eq!(limited, "one:f:2 <- two:g:4");

    let missing_module = caller_summary(&facts_from(find_case(
        &doc,
        "summary_missing_module_is_question_mark",
    )));
    assert_eq!(missing_module, "?:unknown:42");

    let default_limit = caller_summary(&facts_from(find_case(&doc, "summary_default_limit_eight")));
    assert_eq!(default_limit.split(" <- ").count(), 8);
    let zero = caller_summary(&facts_from(find_case(&doc, "summary_zero_limit")));
    assert_eq!(zero, "");
}

#[test]
fn worker_and_off_loop_branches_are_fact_driven() {
    let doc = fixture();

    let owner = facts_from(find_case(&doc, "worker_owner_process"));
    let worker = facts_from(find_case(&doc, "worker_registered_process"));
    assert!(!is_worker_process(&owner));
    assert!(is_worker_process(&worker));

    let inline = facts_from(find_case(&doc, "off_loop_no_running_loop"));
    let hopped = facts_from(find_case(&doc, "off_loop_running_loop"));
    assert_eq!(
        call_off_event_loop(&inline),
        SessionStoreVerdict::CallInline
    );
    assert_eq!(
        call_off_event_loop(&hopped),
        SessionStoreVerdict::HopToThread
    );

    for verdict in [
        SessionStoreVerdict::CallInline,
        SessionStoreVerdict::HopToThread,
        SessionStoreVerdict::AnnotationsApplied,
        SessionStoreVerdict::AnnotationLengthMismatch,
    ] {
        assert_eq!(verdict_from(verdict.as_str()), verdict);
    }
}
