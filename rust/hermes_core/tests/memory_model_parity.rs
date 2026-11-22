//! Byte-for-byte replay of the pure memory model against results recorded from
//! the pinned Python helpers (`migration/fixtures/memory_model.json`, generated
//! by `migration/gen_memory_model_fixtures.py`).
//!
//! Every case injects literal section texts / op lists / config values; the
//! test never reads the filesystem or user state beyond the fixture itself.

use std::fs;
use std::path::PathBuf;

use hermes_core::memory_model::{
    FlushDecision, MemoryEntry, MemoryOp, MergeError, MergeOutcome, classify_flush,
    format_injection, merge_entries, parse_sections_in,
};
use serde_json::Value;

fn fixture() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/memory_model.json");
    let text = fs::read_to_string(&path).expect("memory_model fixture exists");
    serde_json::from_str(&text).expect("fixture is JSON")
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .expect("array of strings")
        .iter()
        .map(|v| v.as_str().expect("string").to_string())
        .collect()
}

fn tagged_entries(value: &Value, section: &str) -> Vec<MemoryEntry> {
    strings(value)
        .into_iter()
        .map(|text| MemoryEntry {
            section: section.to_string(),
            text,
            target: section.to_string(),
        })
        .collect()
}

#[test]
fn parse_and_injection_match_python() {
    let data = fixture();
    let cases = data["parse"].as_array().expect("parse cases");
    assert!((4..=8).contains(&cases.len()), "parse case count");

    for case in cases {
        let name = case["name"].as_str().unwrap_or("case");
        let section = case["section"].as_str().expect("section");
        let raw = case["raw"].as_str().expect("raw");
        let budget = case["char_budget"].as_u64().expect("char_budget") as usize;

        let entries = parse_sections_in(raw, section);
        let expected_entries: Vec<MemoryEntry> =
            serde_json::from_value(case["expected_entries"].clone()).expect("expected entries");
        assert_eq!(
            entries.len(),
            expected_entries.len(),
            "case={name} entry count"
        );
        for (got, want) in entries.iter().zip(expected_entries.iter()) {
            assert_eq!(got, want, "case={name} entry");
        }
        assert_eq!(
            format_injection(&entries, budget),
            case["expected_injection"]
                .as_str()
                .expect("expected injection"),
            "case={name} injection"
        );
    }
}

#[test]
fn flush_decisions_match_python() {
    let data = fixture();
    let cases = data["flush"].as_array().expect("flush cases");
    assert!((4..=8).contains(&cases.len()), "flush case count");

    for case in cases {
        let name = case["name"].as_str().unwrap_or("case");
        let config = &case["config"];
        let candidates = tagged_entries(&case["candidates"], "memory");
        let existing = tagged_entries(&case["existing"], "memory");
        let expected: Vec<FlushDecision> =
            serde_json::from_value(case["expected"].clone()).expect("expected decisions");

        let got = classify_flush(&candidates, &existing, config);
        assert_eq!(got, expected, "case={name}");
    }
}

#[test]
fn merge_outcomes_match_python() {
    let data = fixture();
    let cases = data["merge"].as_array().expect("merge cases");
    assert!((4..=10).contains(&cases.len()), "merge case count");

    for case in cases {
        let name = case["name"].as_str().unwrap_or("case");
        let config = &case["config"];
        let existing = tagged_entries(&case["existing"], "memory");
        let ops: Vec<MemoryOp> = serde_json::from_value(case["ops"].clone()).expect("ops");
        let expected = &case["expected"];

        let got = merge_entries(&existing, &ops, config);
        if let Some(ok) = expected.get("ok") {
            let want: MergeOutcome = serde_json::from_value(ok.clone()).expect("expected outcome");
            assert_eq!(got.expect("expected success"), want, "case={name}");
        } else {
            let want: MergeError =
                serde_json::from_value(expected["error"].clone()).expect("expected error");
            assert_eq!(got.expect_err("expected failure"), want, "case={name}");
        }
    }
}
