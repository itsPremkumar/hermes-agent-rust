//! F3-Relay — byte-parity replay of the relay managed-stream pure subset against
//! fixtures recorded from the pinned Python source of truth
//! (`migration/gen_relay_codec_fixtures.py`). The `managed_stream` section drives
//! the real `ManagedLlmStream.__next__` chunk-matching state machine on the
//! Python side (fake relay async stream, no relay runtime); this file replays the
//! same sequences through `ManagedStreamLedger`.

use std::fs;
use std::path::PathBuf;

use hermes_providers::relay::{
    AnthropicStreamAccumulator, ChunkResolution, ManagedStreamLedger, RelayChatAccumulator,
    api_mode, flatten_message_text, json_equal, relay_codec_class, relay_metadata,
    relay_operation_name, response_model_name, separate_glued_reasoning_blocks,
};
use serde_json::Value;

fn fixture() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../migration/fixtures/relay_codec.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "fixture missing at {}: {e}; regenerate with gen_relay_codec_fixtures.py",
            path.display()
        )
    });
    serde_json::from_str(&text).expect("fixture is JSON")
}

#[test]
fn routing_matches_python() {
    for case in fixture()["routing"].as_array().expect("array") {
        let metadata = case.get("metadata").filter(|v| !v.is_null());
        let provider = case["provider_name"].as_str().unwrap_or("");
        let expected = &case["expected"];
        assert_eq!(
            api_mode(metadata),
            expected["api_mode"].as_str().unwrap_or(""),
            "case={case}"
        );
        assert_eq!(
            relay_operation_name(provider, metadata),
            expected["operation"].as_str().unwrap_or(""),
            "case={case}"
        );
        assert_eq!(
            relay_codec_class(expected["api_mode"].as_str().unwrap_or("")),
            expected["codec_class"].as_str(),
            "case={case}"
        );
        assert_eq!(
            relay_metadata(provider, metadata),
            expected["relay_metadata"],
            "case={case}"
        );
    }
}

#[test]
fn json_equal_matches_python() {
    for case in fixture()["json_equal"].as_array().expect("array") {
        assert_eq!(
            json_equal(&case["left"], &case["right"]),
            case["expected"].as_bool().unwrap_or(false),
            "case={case}"
        );
    }
}

#[test]
fn response_model_name_matches_python() {
    for case in fixture()["response_model_name"].as_array().expect("array") {
        let raw = &case["response"];
        let response = raw.get("namespace").unwrap_or(&raw["dict"]);
        assert_eq!(
            response_model_name(response).as_deref(),
            case["expected"].as_str(),
            "case={case}"
        );
    }
}

fn assert_step(
    ledger: &ManagedStreamLedger,
    resolution: &ChunkResolution,
    step: &Value,
    name: &str,
) {
    let (kind, delivered) = match resolution {
        ChunkResolution::Raw(v) => ("raw", v),
        ChunkResolution::Transformed(v) => ("transformed", v),
    };
    assert_eq!(
        kind,
        step["kind"].as_str().unwrap_or(""),
        "case={name} step kind"
    );
    assert_eq!(delivered, &step["delivered"], "case={name} step delivered");
    assert_eq!(
        ledger.output_modified(),
        step["output_modified"].as_bool().unwrap_or(false),
        "case={name} output_modified"
    );
    assert_eq!(
        ledger.delivered_unmatched(),
        step["delivered_unmatched"].as_bool().unwrap_or(false),
        "case={name} delivered_unmatched"
    );
}

#[test]
fn managed_stream_ledger_matches_python() {
    for case in fixture()["managed_stream"].as_array().expect("array") {
        let name = case["name"].as_str().unwrap_or("");
        let raw_chunks = case["raw_chunks"].as_array().expect("array");
        let relay_chunks = case["relay_chunks"].as_array().expect("array");
        let steps = case["steps"].as_array().expect("array");
        let mut ledger = ManagedStreamLedger::new();
        for raw in raw_chunks {
            ledger.record(raw.clone());
        }

        let primed = case["prime"].as_bool() == Some(true);
        let mut chunk_idx = 0usize;
        let mut step_idx = 0usize;
        if primed {
            // `_prime_completed_response` buffers the first resolution and
            // delivers it verbatim on the next pull with no flag change.
            let resolution = ledger.resolve(&relay_chunks[0]);
            assert_step(&ledger, &resolution, &steps[0], name);
            chunk_idx = 1;
            step_idx = 1;
        }
        while chunk_idx < relay_chunks.len() {
            let resolution = ledger.resolve(&relay_chunks[chunk_idx]);
            assert_step(&ledger, &resolution, &steps[step_idx], name);
            chunk_idx += 1;
            step_idx += 1;
        }
        let exhausted = &steps[step_idx];
        assert_eq!(
            exhausted["kind"].as_str(),
            Some("exhausted"),
            "case={name} expected exhausted step"
        );
        ledger.finish();
        assert_eq!(
            ledger.output_modified(),
            exhausted["output_modified"].as_bool().unwrap_or(false),
            "case={name} exhausted output_modified"
        );
        assert_eq!(
            ledger.delivered_unmatched(),
            exhausted["delivered_unmatched"].as_bool().unwrap_or(false),
            "case={name} exhausted delivered_unmatched"
        );
        // `_preserve_pending_provider_chunks` runs on a fresh stream in the Python
        // driver: a fresh ledger replays every recorded raw chunk.
        let mut fallback = ManagedStreamLedger::new();
        for raw in raw_chunks {
            fallback.record(raw.clone());
        }
        assert_eq!(
            fallback.pending_raw(),
            case["pending_replay"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
            "case={name} pending replay"
        );
    }
}

#[test]
fn chat_accumulator_matches_python() {
    for case in fixture()["chat_accumulator"].as_array().expect("array") {
        let mut acc = RelayChatAccumulator::new();
        for chunk in case["chunks"].as_array().expect("array") {
            acc.observe(chunk);
        }
        assert_eq!(
            acc.finalize(),
            case["expected"],
            "case={} name={}",
            case,
            case["name"]
        );
    }
}

#[test]
fn anthropic_accumulator_matches_python() {
    for case in fixture()["anthropic_accumulator"]
        .as_array()
        .expect("array")
    {
        let mut acc = AnthropicStreamAccumulator::new();
        for event in case["events"].as_array().expect("array") {
            acc.observe(event);
        }
        assert_eq!(
            acc.finalize(),
            case["expected"]["finalize"],
            "case={} name={}",
            case,
            case["name"]
        );
        let base = case.get("base").filter(|v| !v.is_null());
        assert_eq!(
            acc.response(base),
            case["expected"]["response"],
            "case={} name={}",
            case,
            case["name"]
        );
    }
}

#[test]
fn text_helpers_match_python() {
    for case in fixture()["text_helpers"].as_array().expect("array") {
        match case["kind"].as_str().unwrap_or("") {
            "flatten" => {
                let sep = case["sep"].as_str().unwrap_or("\n");
                assert_eq!(
                    flatten_message_text(&case["content"], sep),
                    case["expected"],
                    "case={case}"
                );
            }
            "glue" => {
                assert_eq!(
                    separate_glued_reasoning_blocks(
                        case["previous"].as_str().unwrap_or(""),
                        &case["delta"]
                    ),
                    case["expected"],
                    "case={case}"
                );
            }
            other => panic!("unknown text-helper kind: {other}"),
        }
    }
}
