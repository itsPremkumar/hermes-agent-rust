// Byte-for-byte replay of the pure transcript / message-projection decision core
// against the fixture recorded by
// `migration/gen_gateway_transcript_fixtures.py` from the real Python sources
// (ast-pinned constants + a deterministic mirror).
//
// The test reads only the committed fixture. It never touches the filesystem,
// a database, a socket, the clock, the environment, a credential or a stored
// row body. Every content/context value in a fact is an opaque placeholder.

use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_files::{CursorFacts, CursorVerdict};
use hermes_backend::gateway_transcript::{
    AccessVerdict, GatewayTranscriptFacts, MAX_PAGE_ROWS, MessageRowFact, PAGE_BYTES, PageFacts,
    ParamsVerdict, SnapshotFacts, SnapshotVerdictKind, TOOL_RUN, TranscriptParamsFacts,
    access_decision, decide, page_decision, params_decision, project_handoffs, project_messages,
};
use serde_json::{Value, json};

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_transcript.json");
    let text = fs::read_to_string(&path).expect("gateway_transcript fixture exists");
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

#[test]
fn replay_every_recorded_case_byte_exact() {
    let doc = fixture();
    assert_eq!(doc["schema"].as_str(), Some("hermes-gateway-transcript-v1"));
    assert_eq!(cases(&doc).len(), 59);
    assert!(
        doc["partial"]
            .as_str()
            .unwrap_or("")
            .contains("no fs/db/socket/clock/env/credential reads")
    );
    assert!(
        doc["source"]
            .as_array()
            .expect("source array")
            .iter()
            .any(|src| src.as_str().unwrap_or("").contains("gateway_files"))
    );
    assert_eq!(
        doc["constants"]["max_page_rows"].as_u64(),
        Some(MAX_PAGE_ROWS as u64)
    );
    assert_eq!(doc["constants"]["page_bytes"].as_u64(), Some(PAGE_BYTES));
    assert_eq!(doc["constants"]["tool_run"].as_u64(), Some(TOOL_RUN as u64));

    for case in cases(&doc) {
        let id = case["id"].as_str().expect("case id");
        let facts: GatewayTranscriptFacts = serde_json::from_value(case["facts"].clone())
            .unwrap_or_else(|err| panic!("facts {id}: {err}"));
        let got = serde_json::to_value(decide(&facts)).expect("verdict serializes");
        assert_eq!(got, case["expected"], "verdict for {id}");
    }
}

#[test]
fn invalid_cursor_and_foreign_profile_fail_closed() {
    let doc = fixture();

    let invalid = find_case(&doc, "cursor_invalid_hides_rows")["expected"].clone();
    assert_eq!(invalid["cursor"]["verdict"], "invalid");
    assert_eq!(invalid["rows"], json!([]));
    assert_eq!(invalid["messages"], json!([]));
    assert_eq!(invalid["handoffs"], json!([]));
    assert_eq!(invalid["snapshot"]["verdict"], "denied");
    assert_eq!(invalid["snapshot"]["fields"], json!([]));

    for id in [
        "cursor_foreign_profile_denied",
        "cursor_declared_profile_mismatch",
        "snapshot_unstamped_owner",
    ] {
        let verdict = find_case(&doc, id)["expected"].clone();
        assert_eq!(verdict["access"]["verdict"], "foreign_profile_denied");
        assert_eq!(verdict["access"]["profile"], "");
        assert_eq!(verdict["snapshot"]["verdict"], "denied");
        assert_eq!(verdict["rows"], json!([]));
    }
}

#[test]
fn pagination_windows_and_bounding() {
    let doc = fixture();
    let empty = find_case(&doc, "page_empty")["expected"]["page"].clone();
    assert_eq!(empty["taken"], 0);
    assert_eq!(empty["kept"], 0);
    assert_eq!(empty["bounded"], json!(false));
    assert_eq!(
        find_case(&doc, "page_take_tool_run")["expected"]["page"]["taken"],
        3
    );
    assert_eq!(
        find_case(&doc, "page_take_latest_tool_run")["expected"]["page"]["taken"],
        3
    );
    assert_eq!(
        find_case(&doc, "page_fit_halve")["expected"]["page"]["kept"],
        2
    );
    assert_eq!(
        find_case(&doc, "page_sent_oldest")["expected"]["page"]["sent"],
        3
    );
    assert_eq!(
        find_case(&doc, "page_sent_latest")["expected"]["page"]["sent"],
        1
    );
    let bounded = find_case(&doc, "page_fit_bounded")["expected"]["page"].clone();
    assert_eq!(bounded["bounded"], json!(true));
    assert_eq!(bounded["bounded_chars"], 6);
}

#[test]
fn message_projection_handoffs_and_snapshot_assembly() {
    let doc = fixture();
    let parts = find_case(&doc, "msg_parts_text_image_urls")["expected"]["messages"].clone();
    assert_eq!(parts[0]["text"], "look\ndata:image/png;base64,AAAA");
    let inline = find_case(&doc, "msg_parts_inline_images_false")["expected"]["messages"].clone();
    assert_eq!(inline[0]["text"], "look\n[image]");
    let tool = find_case(&doc, "msg_tool_call_rendering")["expected"]["messages"].clone();
    assert_eq!(tool[0]["name"], "write_file");
    assert_eq!(tool[0]["args"]["path"], "a.txt");
    let hidden_call =
        find_case(&doc, "msg_hidden_call_still_labels_tool")["expected"]["messages"].clone();
    assert_eq!(hidden_call[0]["name"], "patch");

    let rows = find_case(&doc, "handoff_entries_placement")["expected"]["rows"].clone();
    assert_eq!(rows[0]["row_kind"], "message");
    assert_eq!(rows[1]["row_kind"], "compaction");
    assert_eq!(rows[2]["row_kind"], "message");

    let snapshot = find_case(&doc, "snapshot_allowed_all_fields")["expected"]["snapshot"].clone();
    assert_eq!(snapshot["fields"].as_array().map(Vec::len), Some(19));
    assert_eq!(
        find_case(&doc, "snapshot_open_requests_filter")["expected"]["snapshot"]["open_requests"]
            [0]["id"],
        "srq-1"
    );
    let locked = find_case(&doc, "snapshot_open_requests_locked_answers")["expected"]["snapshot"]
        ["open_requests"][0]["params"]["answers"]
        .clone();
    assert_eq!(locked, json!({"q1": "yes"}));
}

#[test]
fn identity_and_refresh_are_replayed() {
    let doc = fixture();
    assert_eq!(
        find_case(&doc, "identity_derived_title")["expected"]["identity"]["derived_title"],
        "Fix the"
    );
    assert_eq!(
        find_case(&doc, "identity_session_id_invalid")["expected"]["identity"]["session_id_valid"],
        json!(false)
    );
    assert_eq!(
        find_case(&doc, "refresh_request_session_key")["expected"]["refresh"]["request"]["key"],
        "prompt_refresh.epoch:s-9"
    );
    let rebuild =
        find_case(&doc, "refresh_invalidate_rebuild")["expected"]["refresh"]["invalidate"].clone();
    assert_eq!(rebuild["rebuild"], json!(true));
    assert_eq!(rebuild["rewrite_sessions"], json!(["a", "b"]));
    assert_eq!(
        rebuild["rewrite_columns"],
        json!([
            "system_prompt",
            "system_prompt_hash",
            "model_config.prompt_refresh_epoch"
        ])
    );
}

#[test]
fn direct_pure_rule_checks() {
    // A foreign owner is refused before any row/snapshot is assembled.
    let denied = access_decision(&SnapshotFacts {
        owner_profile: "default".to_string(),
        served_profile: "alpha".to_string(),
        ..SnapshotFacts::default()
    });
    assert_eq!(denied.verdict, AccessVerdict::ForeignProfileDenied);
    assert_eq!(denied.profile, "");

    // Params fail closed and hand a zero page budget to the window decision.
    let bad = params_decision(&TranscriptParamsFacts {
        keys: vec!["session_id".to_string(), "password".to_string()],
        session_id: "s-1".to_string(),
        limit: 100,
        cursor_type: "none".to_string(),
        order: "oldest".to_string(),
        ..TranscriptParamsFacts::default()
    });
    assert_eq!(bad.verdict, ParamsVerdict::InvalidParams);
    assert_eq!(bad.effective_limit, 0);
    let page = page_decision(&PageFacts::default(), bad.effective_limit);
    assert_eq!(page.taken, 0);
    assert_eq!(page.kept, 0);

    // A decoded cursor from a foreign session is refused by the reused core.
    let cursor = decide(&GatewayTranscriptFacts {
        cursor: CursorFacts {
            payload: Some(vec![
                json!("t4"),
                json!("foreign"),
                Value::Null,
                json!("oldest"),
                json!([3, 41]),
                json!("seg"),
                json!(1),
                json!([1, 2, 3]),
                json!(true),
            ]),
            ..CursorFacts::default()
        },
        ..GatewayTranscriptFacts::default()
    });
    assert_eq!(cursor.cursor.verdict, CursorVerdict::Invalid);
    assert_eq!(cursor.snapshot.verdict, SnapshotVerdictKind::Denied);

    // Tool rows are labelled from the indexed call even when the assistant row
    // that made it was display-hidden.
    let projected = project_messages(
        &[
            MessageRowFact {
                role: "assistant".to_string(),
                display_kind: Some("hidden".to_string()),
                tool_calls: vec![hermes_backend::gateway_transcript::ToolCallFact {
                    id: "c1".to_string(),
                    name: "patch".to_string(),
                    args: json!({"f": "x"}),
                }],
                ..MessageRowFact::default()
            },
            MessageRowFact {
                role: "tool".to_string(),
                tool_call_id: Some("c1".to_string()),
                ..MessageRowFact::default()
            },
        ],
        false,
    );
    assert_eq!(projected.len(), 1);
    assert_eq!(projected[0]["name"], "patch");

    let handoffs = project_handoffs(&[hermes_backend::gateway_transcript::HandoffFact {
        summary: Some("reader summary".to_string()),
        compacted_messages: Some(7),
        row_id: 41,
        timestamp: None,
    }]);
    assert_eq!(handoffs[0]["row_kind"], "compaction");
    assert_eq!(handoffs[0]["compacted_messages"], json!(7));
}
