//! Byte-equal replay of the recorded credential-auth-recovery fixtures
//! (`migration/fixtures/credential_auth_recovery.json`, written by
//! `gen_credential_auth_recovery_fixtures.py`). Every impure fact is injected:
//! no clock, sleep, logger, HTTP, filesystem (beyond this fixture) or token
//! material is touched. The expected values are the real Python helpers'
//! return values plus the seams the patched fakes observed them calling.

use std::fs;
use std::path::PathBuf;

use hermes_providers::credential_auth_recovery::{
    AuthRecoveryFacts, BackoffDecision, EntitlementFacts, EpisodeState, PoolEntryFacts,
    RefreshOutcome, TRANSIENT_AUTH_BACKOFF_S, advance_episode, backoff_decision, entry_for,
    is_entitlement_403, nous_pool_refreshed_this_turn, recover_auth_failure,
};
use serde_json::Value;

fn fixtures() -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../migration/fixtures/credential_auth_recovery.json");
    let text = fs::read_to_string(path)
        .expect("fixture exists; regenerate with gen_credential_auth_recovery_fixtures.py");
    serde_json::from_str(&text).expect("JSON")
}

fn episode_of(value: &Value) -> Option<EpisodeState> {
    if value.is_null() {
        return None;
    }
    Some(EpisodeState {
        refreshes: value["refreshes"].as_i64().unwrap_or(0),
        waits: value["waits"].as_i64().unwrap_or(0),
        last_s: value["last_s"].as_f64(),
    })
}

fn entries_of(value: &Value) -> Vec<PoolEntryFacts> {
    value
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|row| PoolEntryFacts {
                    id: row["id"].as_str().map(str::to_string),
                    runtime_api_key: row["runtime_api_key"].as_str().map(str::to_string),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn context_of(value: &Value) -> Vec<(&str, &str)> {
    value
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter_map(|pair| Some((pair[0].as_str()?, pair[1].as_str()?)))
                .collect()
        })
        .unwrap_or_default()
}

fn entitlement_of<'a>(facts: &'a Value, context: &'a [(&'a str, &'a str)]) -> EntitlementFacts<'a> {
    EntitlementFacts {
        entitlement_failure: facts["entitlement_failure"].as_bool().unwrap_or(false),
        status_code: facts["status_code"].as_i64(),
        error_context: context,
        provider: facts["provider"].as_str().unwrap_or(""),
        api_mode: facts["api_mode"].as_str().unwrap_or(""),
    }
}

#[test]
fn nous_pool_refreshed_parity() {
    for case in fixtures()["nous_pool_refreshed"].as_array().expect("array") {
        let counts: Vec<(String, String, i64)> = case["facts"]["counts"]
            .as_array()
            .expect("counts")
            .iter()
            .map(|row| {
                (
                    row[0].as_str().unwrap_or("").to_string(),
                    row[1].as_str().unwrap_or("").to_string(),
                    row[2].as_i64().unwrap_or(0),
                )
            })
            .collect();
        assert_eq!(
            nous_pool_refreshed_this_turn(&counts),
            case["expected"]["refreshed"].as_bool().expect("bool"),
            "case={case}"
        );
    }
}

#[test]
fn episode_parity() {
    for case in fixtures()["episode"].as_array().expect("array") {
        let before = episode_of(&case["facts"]["episode"]).unwrap_or_default();
        let now_s = case["facts"]["now_s"].as_f64().expect("now_s");
        assert_eq!(
            advance_episode(&before, now_s),
            episode_of(&case["expected"]["episode"]).expect("expected episode"),
            "case={case}"
        );
    }
}

#[test]
fn entry_for_parity() {
    for case in fixtures()["entry_for"].as_array().expect("array") {
        let entries = entries_of(&case["facts"]["entries"]);
        let got = entry_for(
            &entries,
            case["facts"]["credential_id"].as_str(),
            case["facts"]["api_key_hint"].as_str(),
        );
        let expected = case["expected"]["index"]
            .as_u64()
            .map(|index| index as usize);
        assert_eq!(got, expected, "case={case}");
    }
}

#[test]
fn backoff_parity() {
    for case in fixtures()["backoff"].as_array().expect("array") {
        let waits = case["facts"]["waits"].as_i64().expect("waits");
        let (wait_s, next_waits) = match backoff_decision(waits, TRANSIENT_AUTH_BACKOFF_S) {
            BackoffDecision::Retry { wait_s, next_waits } => (Some(wait_s), next_waits),
            BackoffDecision::GiveUp => (None, waits),
        };
        let expected = &case["expected"];
        let context = format!("case={case}");
        assert_eq!(wait_s, expected["wait_s"].as_f64(), "{context}");
        assert_eq!(
            next_waits,
            expected["next_waits"].as_i64().expect("next_waits"),
            "{context}"
        );
        assert_eq!(
            wait_s.is_some(),
            expected["wait_called"].as_bool().expect("bool"),
            "{context}"
        );
    }
}

#[test]
fn entitlement_parity() {
    for case in fixtures()["entitlement_403"].as_array().expect("array") {
        let facts = &case["facts"];
        let context = context_of(&facts["error_context"]);
        assert_eq!(
            is_entitlement_403(&entitlement_of(facts, &context)),
            case["expected"]["entitlement"].as_bool().expect("bool"),
            "case={case}"
        );
    }
}

#[test]
fn recover_parity() {
    for case in fixtures()["recover"].as_array().expect("array") {
        let facts = &case["facts"];
        let context = context_of(&facts["error_context"]);
        let entitlement = entitlement_of(facts, &context);
        let entries = entries_of(&facts["entries"]);
        let raw_refreshed = &facts["refresh"]["refreshed"];
        let refreshed = if raw_refreshed.is_null() {
            None
        } else {
            Some(PoolEntryFacts {
                id: raw_refreshed["id"].as_str().map(str::to_string),
                runtime_api_key: raw_refreshed["runtime_api_key"]
                    .as_str()
                    .map(str::to_string),
            })
        };
        let input = AuthRecoveryFacts {
            entitlement,
            has_retried_429: facts["has_retried_429"].as_bool().unwrap_or(false),
            api_key_hint: facts["api_key_hint"].as_str(),
            credential_id: facts["credential_id"].as_str(),
            entries: &entries,
            episode: episode_of(&facts["episode"]).unwrap_or_default(),
            now_s: facts["now_s"].as_f64().expect("now_s"),
            refresh: RefreshOutcome {
                refreshed,
                swap_succeeds: facts["refresh"]["swap_succeeds"].as_bool().unwrap_or(false),
            },
            rotate_and_swap_succeeds: facts["rotate_and_swap_succeeds"].as_bool().unwrap_or(false),
            wait_completed: facts["wait_completed"].as_bool().unwrap_or(false),
        };

        let got = recover_auth_failure(&input);
        let expected = &case["expected"];
        let label = format!("case={}", case["name"].as_str().unwrap_or("?"));
        assert_eq!(
            got.retry,
            expected["retry"].as_bool().expect("retry"),
            "{label}"
        );
        assert_eq!(
            got.has_retried_429,
            expected["has_retried_429"]
                .as_bool()
                .expect("has_retried_429"),
            "{label}"
        );
        assert_eq!(
            got.episode,
            episode_of(&expected["episode"]).unwrap_or_default(),
            "{label}"
        );
        assert_eq!(got.wait_s, expected["wait_s"].as_f64(), "{label}");
        assert_eq!(
            got.refresh_attempted,
            expected["refresh_called"].as_bool().expect("bool"),
            "{label}"
        );
        assert_eq!(
            got.rotate_attempted,
            expected["rotate_called"].as_bool().expect("bool"),
            "{label}"
        );
        assert_eq!(
            got.wait_attempted,
            expected["wait_called"].as_bool().expect("bool"),
            "{label}"
        );
        assert_eq!(
            got.swap_attempted,
            expected["swap_called"].as_bool().expect("bool"),
            "{label}"
        );
    }
}
