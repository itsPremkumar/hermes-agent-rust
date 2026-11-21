//! Byte-equal replay of recorded Python credential-rotation fixtures (F3-Rotation).

use std::fs;
use std::path::PathBuf;

use hermes_providers::{
    CredentialSink, Failure, NoCredentialSink, PoolEntry, ReplayCredentialSink, Strategy, commit,
    mark_exhausted, plan_seeding, reclaim, rotate_state, select_credential,
};
use serde_json::Value;

fn fixtures() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../migration/fixtures/rotation.json");
    let text =
        fs::read_to_string(path).expect("fixture exists; regenerate with gen_rotation_fixtures.py");
    serde_json::from_str(&text).expect("JSON")
}

fn entry_rows(values: &[Value]) -> Vec<PoolEntry> {
    values.iter().map(PoolEntry::from_facts).collect()
}

fn strings(values: &[Value]) -> Vec<String> {
    values
        .iter()
        .map(|v| v.as_str().unwrap_or("").to_string())
        .collect()
}

fn i64s(values: &[Value]) -> Vec<i64> {
    values.iter().map(|v| v.as_i64().unwrap_or(0)).collect()
}

fn u64s(values: &[Value]) -> Vec<u64> {
    values.iter().map(|v| v.as_u64().unwrap_or(0)).collect()
}

fn bools(values: &[Value]) -> Vec<bool> {
    values
        .iter()
        .map(|v| v.as_bool().unwrap_or(false))
        .collect()
}

#[test]
fn select_parity() {
    for case in fixtures()["select"].as_array().expect("array") {
        let name = case["strategy"].as_str().expect("string");
        let strategy = if name == "random" {
            match case["seed"].as_u64() {
                Some(seed) => Strategy::random_with_seed(seed),
                None => Strategy::parse(Some(name)),
            }
        } else {
            Strategy::parse(Some(name))
        };
        let entries = entry_rows(case["entries"].as_array().expect("array"));
        let provider = entries.first().map_or("openai", |e| e.provider.as_str());
        let now_ms = case["now_ms"].as_i64().expect("int");
        let expected = case["expected_index"].as_u64().map(|index| index as usize);
        assert_eq!(
            select_credential(&entries, provider, &strategy, now_ms),
            expected,
            "case={case}"
        );

        if let Some(chosen) = expected {
            let rotated = rotate_state(&entries, chosen, &strategy, true);
            let priorities: Vec<i64> = rotated.iter().map(|e| e.priority).collect();
            let counts: Vec<u64> = rotated.iter().map(|e| e.request_count).collect();
            assert_eq!(
                priorities,
                i64s(case["post_priorities"].as_array().expect("array")),
                "case={case}"
            );
            assert_eq!(
                counts,
                u64s(case["post_counts"].as_array().expect("array")),
                "case={case}"
            );
        }
    }
}

#[test]
fn mark_exhausted_parity() {
    for case in fixtures()["mark_exhausted"].as_array().expect("array") {
        let entry = PoolEntry::from_facts(&case["entry"]);
        let failure = Failure {
            error_code: case["failure"]["error_code"].as_i64(),
            reason: case["failure"]["reason"].as_str().map(str::to_string),
            failure_reason: case["failure"]["failure_reason"]
                .as_str()
                .map(str::to_string),
            reset_at_ms: case["failure"]["reset_at_ms"].as_i64(),
        };
        let now_ms = case["now_ms"].as_i64().expect("int");
        let sole = case["sole"].as_bool().expect("bool");
        let expected = PoolEntry::from_facts(&case["expected"]);
        assert_eq!(
            mark_exhausted(&entry, &failure, now_ms, sole),
            expected,
            "case={case}"
        );
    }
}

#[test]
fn reclaim_parity() {
    for case in fixtures()["reclaim"].as_array().expect("array") {
        let entries = entry_rows(case["entries"].as_array().expect("array"));
        let expected = entry_rows(case["expected"].as_array().expect("array"));
        let now_ms = case["now_ms"].as_i64().expect("int");
        assert_eq!(reclaim(&entries, now_ms), expected, "case={case}");
    }
}

#[test]
fn seeding_parity() {
    for case in fixtures()["seeding"].as_array().expect("array") {
        let env = entry_rows(case["env_entries"].as_array().expect("array"));
        let auth_json = entry_rows(case["auth_json_entries"].as_array().expect("array"));
        let plan = plan_seeding(&env, &auth_json);
        assert_eq!(
            plan.entries,
            entry_rows(case["expected_entries"].as_array().expect("array")),
            "case={case}"
        );
        assert_eq!(plan.changed, case["changed"].as_bool().expect("bool"));
        assert_eq!(
            plan.active_sources,
            strings(case["active_sources"].as_array().expect("array"))
        );
        assert_eq!(
            plan.per_upsert_changed,
            bools(case["per_upsert_changed"].as_array().expect("array"))
        );
    }
}

#[test]
fn sink_parity() {
    for case in fixtures()["sink"].as_array().expect("array") {
        let intents = case["intents"].as_array().expect("array").clone();
        let expected_ok = case["expected_ok"].as_bool().expect("bool");
        if case["fail_closed"].as_bool().expect("bool") {
            let sink = NoCredentialSink;
            for intent in &intents {
                assert_eq!(sink.persist(intent), expected_ok, "case={case}");
            }
            assert!(
                case["expected_recorded"]
                    .as_array()
                    .expect("array")
                    .is_empty()
            );
            let entries = Vec::new();
            assert!(commit(&entries, &intents[0], &sink).is_none());
        } else {
            let sink = ReplayCredentialSink::new();
            for intent in &intents {
                assert_eq!(sink.persist(intent), expected_ok, "case={case}");
            }
            assert_eq!(
                sink.recorded(),
                case["expected_recorded"].as_array().expect("array").clone()
            );
        }
    }
}
