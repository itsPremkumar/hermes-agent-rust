//! Byte-for-byte replay of the recorded SERVER→CLIENT REQUEST decisions against
//! `migration/fixtures/gateway_server_requests.json`. Pure: no socket, clock, env, config or store.

use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_server_requests::{
    BATCH_OUTCOMES, CANCEL_REASONS, CancelFacts, METHOD_REQUEST_CANCEL, MatchReplyFacts,
    MaySendFacts, NOT_SHOWN_CODE, NOT_SHOWN_MESSAGE, OpenRequestsFacts, ReplayableFacts,
    RequestIdFacts, SRQ_HEX_LEN, SRQ_PREFIX, SettleBatchFacts, TimeoutFacts, cancel, match_reply,
    may_send, open_requests, replayable_verdict, request_id_verdict, settle_batch_verdict,
    timeout_verdict,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_server_requests.json");
    serde_json::from_str(&fs::read_to_string(path).expect("fixture")).expect("json")
}

#[test]
fn schema_is_pinned() {
    let doc = fixture();
    let schema = &doc["schema"];
    assert_eq!(schema["module"], "gateway_server_requests");
    assert_eq!(schema["request_id_prefix"], SRQ_PREFIX);
    assert_eq!(schema["request_id_prefix"], "srq-");
    assert_eq!(schema["request_id_hex_len"], SRQ_HEX_LEN);
    assert_eq!(schema["request_id_hex_len"], 12);
    assert_eq!(schema["method_request_cancel"], METHOD_REQUEST_CANCEL);
    assert_eq!(schema["method_request_cancel"], "request.cancel");
    assert_eq!(schema["not_shown_code"], NOT_SHOWN_CODE);
    assert_eq!(schema["not_shown_code"], 4404);
    assert_eq!(schema["not_shown_message"], NOT_SHOWN_MESSAGE);
    assert_eq!(
        schema["cancel_reasons"],
        serde_json::to_value(CANCEL_REASONS).unwrap()
    );
    assert_eq!(
        schema["cancel_reasons"],
        serde_json::json!([
            "timeout",
            "interrupted",
            "shutdown",
            "resolved",
            "session_closed"
        ])
    );
    assert_eq!(
        schema["statuses"],
        serde_json::json!(["open", "answered", "cancelled", "expired"])
    );
    assert_eq!(
        schema["batch_outcomes"],
        serde_json::to_value(BATCH_OUTCOMES).unwrap()
    );
    assert_eq!(
        schema["batch_outcomes"],
        serde_json::json!(["submitted", "timed_out", "cancelled"])
    );
    assert_eq!(
        schema["server_request_methods"],
        serde_json::json!([
            "approval",
            "clarify",
            "display.install.sudo",
            "preview.act",
            "preview.read",
            "secret",
            "setup_beat",
            "sudo",
            "terminal.read",
            "theme.apply",
            "theme.pick",
            "tour",
            "vault.code",
            "vault.save_login",
            "vault.unlock_prompt",
            "window.read"
        ])
    );
    assert_eq!(
        schema["python_registered_methods"],
        schema["server_request_methods"]
    );
    assert_eq!(
        schema["case_kinds"],
        serde_json::json!([
            "request_id",
            "may_send",
            "replayable",
            "match_reply",
            "settle_batch",
            "cancel",
            "open_requests",
            "timeout"
        ])
    );
}

#[test]
fn every_recorded_decision_is_byte_equal() {
    let doc = fixture();
    let cases = doc["cases"].as_array().expect("cases");
    assert_eq!(cases.len(), 38);
    for case in cases {
        let name = case["name"].as_str().expect("name");
        let kind = case["kind"].as_str().expect("kind");
        let input = &case["input"];
        let verdict = match kind {
            "request_id" => {
                serde_json::to_value(request_id_verdict(&RequestIdFacts::from_value(input)))
            }
            "may_send" => serde_json::to_value(may_send(&MaySendFacts::from_value(input))),
            "replayable" => {
                serde_json::to_value(replayable_verdict(&ReplayableFacts::from_value(input)))
            }
            "match_reply" => serde_json::to_value(match_reply(&MatchReplyFacts::from_value(input))),
            "settle_batch" => {
                serde_json::to_value(settle_batch_verdict(&SettleBatchFacts::from_value(input)))
            }
            "cancel" => serde_json::to_value(cancel(&CancelFacts::from_value(input))),
            "open_requests" => {
                serde_json::to_value(open_requests(&OpenRequestsFacts::from_value(input)))
            }
            "timeout" => serde_json::to_value(timeout_verdict(&TimeoutFacts::from_value(input))),
            other => panic!("unknown case kind {other} in {name}"),
        }
        .expect("serialize");
        assert_eq!(verdict, case["expected"], "{name}");
    }
}
