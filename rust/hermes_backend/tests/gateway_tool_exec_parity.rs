//! Byte-for-byte replay of the SAFE-TOOL-EXECUTION policy decisions against
//! `migration/fixtures/gateway_tool_exec.json`.
//!
//! Pure: no subprocess, socket, filesystem reads, environment reads or clock reads. The
//! fixture's `input` is deserialized into `ToolExecFacts` and the verdict is serialized back
//! and compared with the recorded Python output. This gate never spawns anything itself — a
//! live runner may only act on an `execute` verdict with all prompt requirements satisfied.

use std::fs;
use std::path::PathBuf;

use hermes_backend::gateway_tool_exec::{
    DEFAULT_OUTPUT_BYTE_CAP, DEFAULT_TIMEOUT_S, FOREGROUND_MAX_TIMEOUT_S, HEAD_RATIO,
    REQUEST_TIMEOUT_S, SUDO_TIMEOUT_S, ToolExecFacts, decide,
};
use serde_json::{Value, json};

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/gateway_tool_exec.json");
    serde_json::from_str(&fs::read_to_string(path).expect("fixture exists")).expect("valid JSON")
}

#[test]
fn schema_is_pinned() {
    let doc = fixture();
    let schema = &doc["schema"];
    let defaults = &schema["defaults"];
    assert_eq!(defaults["timeout_s"], DEFAULT_TIMEOUT_S);
    assert_eq!(defaults["foreground_max_s"], FOREGROUND_MAX_TIMEOUT_S);
    assert_eq!(defaults["guard_floor_s"], 30);
    assert_eq!(defaults["output_byte_cap"], DEFAULT_OUTPUT_BYTE_CAP);
    assert_eq!(defaults["head_ratio"].as_f64(), Some(HEAD_RATIO));
    assert_eq!(defaults["sudo_timeout_s"], SUDO_TIMEOUT_S);
    assert_eq!(defaults["request_timeout_s"], REQUEST_TIMEOUT_S);
    assert_eq!(defaults["force_env_prefix"], "_HERMES_FORCE_");
    assert_eq!(
        schema["result_fields"],
        json!([
            "action",
            "deny_reason",
            "reason_detail",
            "tool",
            "cwd",
            "effective_timeout_s",
            "promoted_to_background",
            "output_plan",
            "env_projection",
            "approval",
            "teardown",
            "profile_scope"
        ])
    );
    assert_eq!(
        schema["capability_kinds"],
        json!(["approval", "sudo", "clarify"])
    );
}

#[test]
fn every_recorded_verdict_is_byte_equal() {
    let doc = fixture();
    let cases = doc["cases"].as_array().expect("cases is an array");
    assert_eq!(cases.len(), 34);
    for case in cases {
        let name = case["name"].as_str().expect("case name");
        let facts: ToolExecFacts =
            serde_json::from_value(case["input"].clone()).unwrap_or_else(|e| panic!("{name}: {e}"));
        let verdict = decide(&facts);
        let actual = serde_json::to_value(verdict).expect("verdict serializes");
        assert_eq!(actual, case["expected"], "case={name}");
        // No fake success: a deny always names a reason, an execute never does.
        let is_execute = actual["action"] == "execute";
        assert_eq!(actual["deny_reason"].is_null(), is_execute, "case={name}");
    }
}

#[test]
fn prompt_needs_never_execute_without_a_satisfied_capability() {
    let doc = fixture();
    for case in doc["cases"].as_array().expect("cases") {
        let name = case["name"].as_str().expect("name");
        let facts: ToolExecFacts = serde_json::from_value(case["input"].clone()).expect(name);
        let verdict = decide(&facts);
        if verdict.approval.needed {
            let all_satisfied = verdict.approval.prompts.iter().all(|p| p.satisfied);
            assert!(
                all_satisfied
                    || verdict.action == hermes_backend::gateway_tool_exec::ExecAction::Deny,
                "case={name} executed an unanswered prompt"
            );
        }
    }
}
