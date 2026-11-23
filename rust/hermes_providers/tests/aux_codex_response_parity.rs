//! Byte-equal replay of the recorded auxiliary Codex-response fixtures
//! (`migration/fixtures/aux_codex_response.json`, written by
//! `gen_aux_codex_response_fixtures.py`). Every fact is injected: the inner
//! normalizer's result (`content` / `tool_calls` / `finish_reason`) is read
//! from the fixture, so no network, clock, env, filesystem, config or registry
//! is touched.

use std::fs;
use std::path::PathBuf;

use hermes_providers::aux_codex_response::{
    AuxCodexFacts, AuxCodexVerdict, AuxNormalized, finish_reason_for_aux, lower_or_none,
    parse_codex_final_response, prepare_output, text_parts, usage_for_aux,
};
use serde_json::Value;

fn fixtures() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/aux_codex_response.json");
    let text = fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "fixture missing at {}: {error}; regenerate with gen_aux_codex_response_fixtures.py",
            path.display()
        )
    });
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn cases() -> Vec<Value> {
    fixtures().as_array().expect("array of cases").clone()
}

fn result_of(case: &Value) -> hermes_providers::aux_codex_response::AuxCodexOutcome {
    let facts = &case["facts"];
    let normalized = &facts["normalized"];
    let facts = AuxCodexFacts {
        output: &facts["output"],
        status: facts["status"].as_str(),
        normalized: AuxNormalized {
            content: normalized["content"].as_str().expect("content string"),
            tool_calls: &normalized["tool_calls"],
            finish_reason: normalized["finish_reason"]
                .as_str()
                .expect("finish reason string"),
        },
        usage: if facts["usage"].is_null() {
            None
        } else {
            Some(&facts["usage"])
        },
        usage_is_dict: facts["usage_is_dict"].as_bool().expect("bool"),
    };
    parse_codex_final_response(&facts)
}

fn as_str_array(value: &Value) -> Vec<String> {
    value
        .as_array()
        .expect("array")
        .iter()
        .map(|item| item.as_str().expect("string").to_string())
        .collect()
}

#[test]
fn parse_codex_final_response_parity() {
    for case in cases() {
        let expected = &case["expected"];
        let got = result_of(&case);
        let context = format!("case={}", case["name"]);

        assert_eq!(
            Value::Array(got.prepared_output.clone()),
            expected["prepared_output"],
            "{context}"
        );
        assert_eq!(
            got.text_parts,
            as_str_array(&expected["text_parts"]),
            "{context}"
        );
        assert_eq!(got.tool_calls, expected["tool_calls"], "{context}");
        assert_eq!(got.finish_reason, expected["finish_reason"], "{context}");

        match &expected["usage"] {
            Value::Null => assert!(got.usage.is_none(), "{context}"),
            Value::Object(_) => {
                let usage = got.usage.as_ref().expect("usage");
                assert_eq!(
                    usage.prompt_tokens,
                    expected["usage"]["prompt_tokens"].as_i64().expect("int"),
                    "{context}"
                );
                assert_eq!(
                    usage.completion_tokens,
                    expected["usage"]["completion_tokens"]
                        .as_i64()
                        .expect("int"),
                    "{context}"
                );
                assert_eq!(
                    usage.total_tokens,
                    expected["usage"]["total_tokens"].as_i64().expect("int"),
                    "{context}"
                );
            }
            _ => panic!("unexpected usage shape: {context}"),
        }
    }
}

#[test]
fn prepared_output_parity() {
    for case in cases() {
        let got = prepare_output(&case["facts"]["output"]);
        assert_eq!(
            Value::Array(got),
            case["expected"]["prepared_output"],
            "case={}",
            case["name"]
        );
    }
    assert_eq!(
        prepare_output(&Value::Null),
        vec![serde_json::json!({"type": "message", "content": []})]
    );
}

#[test]
fn finish_reason_remap_parity() {
    for case in cases() {
        let facts = &case["facts"];
        let got = finish_reason_for_aux(
            facts["normalized"]["finish_reason"].as_str().expect("str"),
            facts["status"].as_str(),
        );
        let expected = case["expected"]["finish_reason"].as_str().expect("str");
        let context = format!("case={}", case["name"]);
        assert_eq!(got, expected, "{context}");
        assert_eq!(
            AuxCodexVerdict::from_finish_reason(&got).map(|verdict| verdict.as_str()),
            Some(expected),
            "{context}"
        );
    }
    // A completed tool call is never downgraded, even under an incomplete status.
    assert_eq!(
        finish_reason_for_aux("tool_calls", Some("incomplete")),
        "tool_calls"
    );
    assert_eq!(finish_reason_for_aux("incomplete", None), "length");
    assert_eq!(
        finish_reason_for_aux("stop", Some(" INCOMPLETE ")),
        "length"
    );
}

#[test]
fn text_parts_parity() {
    for case in cases() {
        let content = case["facts"]["normalized"]["content"]
            .as_str()
            .expect("content string");
        assert_eq!(
            text_parts(content),
            as_str_array(&case["expected"]["text_parts"]),
            "case={}",
            case["name"]
        );
    }
}

#[test]
fn usage_extraction_parity() {
    for case in cases() {
        let facts = &case["facts"];
        let usage = if facts["usage"].is_null() {
            None
        } else {
            Some(&facts["usage"])
        };
        let got = usage_for_aux(usage, facts["usage_is_dict"].as_bool().expect("bool"));
        let context = format!("case={}", case["name"]);
        if case["expected"]["usage"].is_null() {
            assert!(got.is_none(), "{context}");
        } else {
            let got = got.expect("usage");
            let expected = &case["expected"]["usage"];
            assert_eq!(
                got.prompt_tokens,
                expected["prompt_tokens"].as_i64().expect("int"),
                "{context}"
            );
            assert_eq!(
                got.completion_tokens,
                expected["completion_tokens"].as_i64().expect("int"),
                "{context}"
            );
            assert_eq!(
                got.total_tokens,
                expected["total_tokens"].as_i64().expect("int"),
                "{context}"
            );
        }
    }
}

#[test]
fn lower_or_none_parity() {
    for case in cases() {
        let status = case["facts"]["status"].as_str();
        let normalized = lower_or_none(status);
        if let Some(status) = status {
            assert_eq!(
                normalized.as_deref(),
                Some(status.trim().to_ascii_lowercase().as_str()),
                "case={}",
                case["name"]
            );
        } else {
            assert_eq!(normalized, None, "case={}", case["name"]);
        }
    }
    assert_eq!(
        lower_or_none(Some(" InComplete ")).as_deref(),
        Some("incomplete")
    );
    assert_eq!(lower_or_none(None), None);
}

#[test]
fn content_filter_is_never_an_aux_outcome() {
    // `_normalize_codex_response` only emits `content_filter` when the status is
    // `incomplete`; the aux remap then turns it into `length`. The real aux
    // vocabulary is exactly stop / length / tool_calls.
    for case in cases() {
        let finish_reason = case["expected"]["finish_reason"].as_str().expect("str");
        assert_ne!(finish_reason, "content_filter", "case={}", case["name"]);
        assert_ne!(finish_reason, "incomplete", "case={}", case["name"]);
    }
}
