//! F3 parity gate: the Rust SSE parser and streamed-error classifier must
//! reproduce the Python original (`agent/chat_completion_helpers.py`) on
//! recorded fixtures — no live keys, no network.

use hermes_providers::{
    SseEvent, json_object_from_text, parse_provider_sse_events, payload_has_error_shape,
    provider_error_body, provider_stream_error_from_text, provider_stream_text_may_be_sse,
    status_code_from_value,
};
use serde_json::Value;

const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../migration/fixtures/sse_parity.json"
);

fn fixture_cases() -> Vec<Value> {
    serde_json::from_str(&std::fs::read_to_string(FIXTURES).expect("fixture file"))
        .expect("fixture JSON")
}

fn event_to_value(event: &SseEvent) -> Value {
    serde_json::json!({
        "event": event.event,
        "data": event.data,
        "comments": event.comments,
        "fields": event.fields,
        "status_code": event.status_code,
    })
}

#[test]
fn sse_parse_parity() {
    for case in fixture_cases() {
        if case["kind"] == "sse" {
            let text = case["text"].as_str().expect("text");
            let expected = &case["events"];
            let actual: Vec<Value> = parse_provider_sse_events(text)
                .iter()
                .map(event_to_value)
                .collect();
            assert_eq!(
                serde_json::to_value(&actual).expect("serializable"),
                *expected,
                "SSE parse mismatch for {text:?}"
            );
        }
    }
}

#[test]
fn error_text_parity() {
    for case in fixture_cases() {
        if case["kind"] == "error_text" {
            let text = case["text"].as_str().expect("text");
            let finish = case["finish"].as_str();
            let expected = case.get("result").cloned().unwrap_or(Value::Null);
            let actual = provider_stream_error_from_text(text, finish).map(|e| {
                serde_json::json!({
                    "status_code": e.status_code,
                    "body": e.body,
                    "raw_text": e.raw_text,
                })
            });
            assert_eq!(
                actual.unwrap_or(Value::Null),
                expected,
                "error-text mismatch for {text:?} (finish={finish:?})"
            );
        }
    }
}

#[test]
fn status_code_scan_edge_cases() {
    // The `(?:HTTP_STATUS/)?\b([1-5]\d\d)\b` scan.
    assert_eq!(status_code_from_value(&serde_json::json!(429)), Some(429));
    assert_eq!(status_code_from_value(&serde_json::json!(99)), None);
    assert_eq!(status_code_from_value(&serde_json::json!(600)), None);
    assert_eq!(
        status_code_from_value(&serde_json::json!("HTTP_STATUS/503")),
        Some(503)
    );
    assert_eq!(
        status_code_from_value(&serde_json::json!("wrapped 402 code")),
        Some(402)
    );
    assert_eq!(
        status_code_from_value(&serde_json::json!("id 1234 stays whole")),
        None,
        "word boundary must not match inside 1234"
    );
    assert_eq!(
        status_code_from_value(&serde_json::json!("ab402")),
        None,
        "word boundary must not match after letters"
    );
    assert_eq!(status_code_from_value(&serde_json::json!("_402")), None);
    assert_eq!(status_code_from_value(&serde_json::json!("402")), Some(402));
}

#[test]
fn may_be_sse_and_error_shape_edges() {
    assert!(provider_stream_text_may_be_sse("data: {\"x\":"));
    assert!(provider_stream_text_may_be_sse(": comment only"));
    assert!(provider_stream_text_may_be_sse("data: done\n\n"));
    assert!(!provider_stream_text_may_be_sse("plain text"));
    assert!(!provider_stream_text_may_be_sse(""));
    assert!(payload_has_error_shape(&serde_json::json!({"error": "x"})));
    assert!(payload_has_error_shape(
        &serde_json::json!({"message": "m", "code": 5})
    ));
    assert!(!payload_has_error_shape(
        &serde_json::json!({"message": "m"})
    ));
    assert!(!payload_has_error_shape(&serde_json::json!({"other": 1})));
}

#[test]
fn error_body_normalization() {
    // Dict error passes through.
    let passthrough = serde_json::json!({"error": {"message": "m"}});
    assert_eq!(provider_error_body(&passthrough, None), passthrough);
    // Bare message + status becomes OpenAI-style with HTTP_<code>.
    let body = provider_error_body(&serde_json::json!({"message": "boom"}), Some(503));
    assert_eq!(body["error"]["message"], "boom");
    assert_eq!(body["error"]["code"], "HTTP_503");
    // `type` and `request_id` carry over.
    let body = provider_error_body(
        &serde_json::json!({"message": "m", "type": "quota", "request_id": "r1"}),
        None,
    );
    assert_eq!(body["error"]["type"], "quota");
    assert_eq!(body["error"]["request_id"], "r1");
    // Non-object payload → generic body.
    let body = provider_error_body(&serde_json::json!("not an object"), None);
    assert_eq!(body["error"]["code"], "provider_stream_error");
}

#[test]
fn json_object_and_message_format() {
    assert!(json_object_from_text("{\"a\": 1}").is_some());
    assert!(json_object_from_text("[1]").is_none());
    assert!(json_object_from_text("not json").is_none());
    // `ProviderStreamError.format_message`.
    let error = provider_stream_error_from_text(
        "event: error\ndata: {\"message\": \"boom\", \"code\": \"E429\"}\n\n",
        Some("error"),
    )
    .expect("error");
    assert_eq!(error.status_code, None);
    assert_eq!(error.body["error"]["code"], "E429");
    let message = error.format_message();
    assert_eq!(
        message,
        "Provider stream returned an error event - E429: boom"
    );
}
